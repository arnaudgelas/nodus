# 02 — Data model

## 1. Identity (D-05) — Decided

```
VertexId = gen:u24 << 40 | slot:u40        EdgeId likewise
```

- `slot → gen` is a plain `Vec<u32>`; `id → slot` is a shift plus a generation check.
  **No hash maps** on the identity path. Reviewers who called this the "v1 tax" had it
  backwards: it is cheaper than `HashMap<Id, Node>`.
- A stale id (generation mismatch) is rejected, never silently remapped.
- v0 (single mutating thread) **reuses a slot immediately** after deletion; the
  representation is already epoch-retirement-ready for v1 (slots retired with the
  commit epoch; reused only when the oldest live snapshot is newer).
- Ids are stable for the life of a database file. Compaction is an explicit, offline
  rebuild that renumbers.
- `alive` is a `GrB_Vector<BOOL>` over slots (D-09); it doubles as the default mask.

One `EdgeId` space covers binary edges and hyperedges (D-12).

## 2. Dimension policy (D-10') — Decided: (B), doubling capacity

All matrices share the vertex dimension; `H_{T,r}` additionally has the edge dimension.

**S-02 (Phase P) disconfirmed the plan's original default at every scale reached** (5k–2M
vertices, a 40× range): candidate B won traversal (1.2–24×) and memory (~30–35% less) at
every point, with a structural reason more scale can't fix it — candidate A's fixed
dimension forces `hypersparse` classification regardless of realized `|V|`, so the
crossover its rationale expects needs `|V|` itself near the billions, unreachable by
testing. **T-020/T-021 implement candidate B.** This reverses the original preference on
the "wins on current traversal/memory" claim; the "never resizes" claim for (A) is not
disputed, just judged not worth its measured cost. Reversible if real production-scale
(10⁸+) data says otherwise, or if the owner overrides — see `docs/design/decision-log.md`
D-10'.

| Candidate | Mechanism | Trade |
|---|---|---|
| **(B) — implemented** capacity = next power of two ≥ \|V\|, doubled on growth | Wins traversal and memory at every scale S-02 tested. Bitmap/full fast paths available. | Doubling at 10⁸ edges is a 10–25 s stop-the-world with 3× memory — **not yet measured at this scale**; S-02 only reached 2M vertices before real swapping began on the test machine. This is the main open risk of the decision. |
| (A) fixed dimension 2³¹−1, hypersparse — kept as a documented alternative, not implemented | Memory is O(nvec), never O(dimension). **No resize, ever.** | Row lookup is an `Ah` binary search (or hyper-hash); loses bitmap/full fast paths; disconfirmed on traversal/memory at every scale actually tested. |

Both *intend* 32-bit indices (dims and nvals < 2³¹). **Correction found by T-085
(`docs/memory-model.md`, 2026-09-23): the implementation does not do this.**
`graphblas::container::CsrArena::from_csr` — the only path by which a commit creates a level
— loads `Ap` and `Ai` as `GrB_UINT64` unconditionally, so every published level pays 8 bytes
per stored entry and 8 bytes per row pointer, not 4. The measured cost is 9.05 B per edge for
a `Structural` relation at 10⁶ and 10⁸ edges alike; **32-bit indices would roughly halve the
topology of every relation kind, every level's `Ap`, and every cached transpose.** This is
the largest single unrealised memory saving T-085 found; it is an implementation gap, not a
reversal of the decision above.

Slot-adjacent Rust structures (`slot → gen`, column chunks) are sized by the highest slot in
use and allocated lazily, so neither candidate has an O(dimension) cost outside GraphBLAS.
Measured (T-085): `slot → gen` is 4 B per slot exactly; a column allocates a whole
2¹⁶-slot chunk at a time — 532 480 B for `I64` (8.125 B/slot when full), 73 728 B for `Bool`
(1.125 B/slot). "Label vectors" are **not** a separate structure in v0 — see §5.

## 3. Relations: binary edges (D-06) — Decided: keep both kinds; multi-edge scheme corrected

S-05 found **no clean winner** between the two kinds below (`Identified` 4–9× faster on
traversal in 3 of 4 datasets, incidence 1.3–2× faster on gather with flatter memory) — both
are kept, not one replacing the other (see `docs/design/decision-log.md` D-06).

| Kind | Matrix | Edge identity | Multi-edges |
|---|---|---|---|
| `Structural` | `A_R : BOOL`, iso | none | collapsed |
| `Identified` | `A_R : UINT64` = `EdgeId` | yes | side tables keyed `(R,s,t)` and `(R,t,s)`; see correction below |
| 2-role incidence `H_{R,src}`, `H_{R,dst}` (kept alongside, not a replacement) | | yes (column = edge) | native |

**Correction found building T-021 (2026-09-20): the "tag bit 63" multi-edge scheme this
section originally specified does not work and was never implementable as written.** D-05's
`EdgeId` packing already spends bit 63 as the top bit of the 24-bit generation field
(`gen:u24 << 40`, occupying bits 40–63 inclusive) — any real `EdgeId` whose generation is
`≥ 2^23` has bit 63 set *as part of its own identity*. Reserving that bit as a multi-edge
flag on the stored value would silently corrupt such ids; the two schemes collide by
construction, not by an edge case. **Actual scheme, as implemented:** the matrix cell stores
a plain, untagged `EdgeId::to_raw()` (one representative parallel edge); multiplicity is
tracked entirely in the side tables' entry count per key, not in the matrix value at all.
Functionally equivalent for every read path defined so far (the matrix is only ever
consulted for "does an edge exist, give me *an* `EdgeId` for it"), but anything built later
that assumes a literal tag bit in the stored value is building on a scheme that was never
actually implementable — this replaces that scheme, it doesn't sit alongside it.

Rules that hold for either outcome:

- `A_R` is exposed **only** through structural/positional semirings. Value semirings
  require a typed weight matrix `W_{R,prop}` materialised from an edge column; the
  `EdgeId` payload is never mistaken for a weight (the "type rule" in T-024).
- Transposes (D-08): lazy, cached per database state, invalidated by writes; S-03
  measures eager/lazy/none for both adjacency and incidence. **Measured cost (T-085)**: for
  the square kinds a populated transpose doubles the level exactly; for a hyper-backed
  relation it does not, because its `Ap` is sized to the hyperedge dimension — at 10⁷ binary
  edges a 2-role incidence relation's transposes are **2.42×** the levels they cache.
- The catalog caps `types × roles` (default 1 024) and reports counts. Per-matrix
  overhead is KB and memory is O(nnz), so this is a sanity limit, not a scaling fix.
  **Refinement (T-085)**: memory is O(nnz) *plus* `8 × cap(|V|)` bytes of `Ap` **per level**,
  which is not O(nnz) and is paid whether or not rows are occupied. At 10⁵ vertices that is
  1.05 MB per level, so a relation held at 6 levels costs 58 % more than the same data
  compacted to 1. See `docs/memory-model.md` §5.

**Measured per-kind constants (T-085, `docs/memory-model.md` §4; release, 10⁶ and 10⁷
entries, Apple Silicon)**: topology is 8 B per stored entry for `Structural` and each hyper
role, 16 B for `Identified` (`Ai` + the `UINT64` representative), plus 8 B per `cap(|V|)`
slot per level. Totals including the Rust heap: `Structural` **9.2–9.7 B/edge**, 2-role
incidence **11.0–11.3 B per membership** (22 B per binary edge), `HyperRelation`
**10.0–10.3 B per membership**, `Identified` **225–227 B/edge** — of which **204–206 B/edge
is the side tables**, i.e. 23× the topology of the equivalent `Structural` relation. S-05's
"no clean winner" stands on traversal/gather, but on memory the gap is not close.

## 4. Role-typed hypergraph (D-11) — Decided

A hyperedge type `T` declares roles `r₁..r_k`. Storage is **one incidence matrix per
(type, role)**:

```
H_{T,r} : V × E_T      BOOL iso  (or UINT32 membership ordinal — Q-04)
```

A hyperedge `e` of type `T` is a column index shared across all `H_{T,·}`; the vertices
playing role `r` in `e` are the nonzeros of column `e` in `H_{T,r}`. This is what lets
"Alice as *buyer* ∧ Bob as *seller*" be a set intersection with no join:

```
eWiseMult( vxm(alice, H_{Sale,buyer}),  vxm(bob, H_{Sale,seller}) )
```

Hyperedges are **not** encoded as surrogate vertices; the algebraic structure of the
incidence matrix is the product.

Vertex deletion cascades across relations and incidences under a per-type policy
(T-022): drop the hyperedge, or drop the membership and keep the hyperedge.

## 5. Labels (D-09) — Decided

One `GrB_Vector<BOOL>` per label over the vertex dimension, plus `alive`. Label scan is
the vector; label ∧ predicate is `eWiseMult`; labels feed masks directly into every set
operator.

**Not what v0 built (found by T-085, 2026-09-23).** `nodus-core` has no label vector and no
`alive` vector; the facade stores a label as a `Bool` **property column** named
`@label:<name>` (`docs/V0-SCAFFOLD-STATUS.md` §31). So the memory question "what does a label
cost" is answered by §6's column store, not by this section: **1.125 B per vertex slot per
label**, allocated one 65 536-slot chunk (73 728 B) at a time
(`docs/memory-model.md` §6). The `GrB_Vector<BOOL>` form above would cost differently
(sparse: 8 B per set bit plus `Ap`); it was not measured, because it does not exist.

## 6. Properties (D-19 – D-22) — Decided (v0 subset)

- **Column store**, slot-aligned, chunked at 2¹⁶ slots, one validity bitmap per chunk.
  Vertex and edge properties are both columns indexed by slot. **Measured (T-085)**: a chunk
  is allocated whole on the first write into it — 532 480 B for `I64` (8.125 B/slot when
  full), 73 728 B for `Bool` (1.125 B/slot) — so a single written slot in an otherwise empty
  chunk costs the whole chunk.
- **Values**: `Null, Bool, I64, F64, String (interned), Bytes, Timestamp` (D-20).
- **Types** are inferred on first write with numeric widening; widening rewrites the
  column once (O(n) per column lifetime); `Any` is available for dirty data. Bulk import
  is **staged** (validate the whole batch, then apply) so no mid-import type surprise
  can leave a half-written column (D-19, T-033).
- **Predicates** compile to `GrB_Vector<BOOL>` masks over slots (D-21). For small
  frontiers the predicate is evaluated directly against the Rust arrays instead of
  building a mask.
- **Indexes** (D-22): equality hash index per (label, property), ordered index optional;
  rebuilt on load. Deferred out of v0 (T-032) unless Phase P users need them.
- The **catalog** holds labels, relation and hyperedge types with their roles, columns
  with inferred types, and the caps above.

**Gather** (T-026) is the bridge from set results to rows: result pattern → ids by
shift → batched column gathers → typed row batches. It is a first-class operator and
its time is **reported separately** from matrix time; simple queries are expected to
be gather-bound and the plan says so rather than hiding it.

**Measured, at 10⁶ edges / 10⁵ vertices, release (T-085, `docs/memory-model.md` §7).** The
expectation is half right, and the half that is right is not the half this section names:

| query class | gather share, 1 level | gather share, 5 levels | gather-bound? |
|---|---:|---:|---|
| BFS-style 3-hop traversal | 90 % | 74 % | **yes, decisively** |
| property gather (1-hop + `I64`) | 61 % | 25 % | yes when compacted |
| 1-hop neighbours | 24 % | 12 % | no |
| reverse neighbours (D-08) | 9 % | 3 % | no |
| co-membership (2-role incidence) | 20 % | 15 % | no |

The dominant gather cost is **not** property materialisation: it is
`traversal::k_hop`'s `HashSet<VertexId>` frontier and visited-set bookkeeping, ten times the
cost of the same expansion done over raw slots with a `Vec<bool>` mask. Property gather is
gather-bound only while the relation is compacted to one level (which the default
`CompactionPolicy::EveryCommit` guarantees); at five levels read amplification makes the
topology half dominate instead.

## 7. Invariants (`Database::check()`, T-082)

- Every nonzero in every `A_R`/`H_{T,r}` refers to a live slot with the recorded
  generation.
- Side tables (if `Identified` survives S-05) ↔ tag-bit entries are one-to-one.
- Column validity bitmaps never mark a dead slot valid.
- No published matrix has pending work (`GxB_WILL_WAIT == false`) and every published
  matrix reports `GxB_IS_READONLY`.
- Catalog counts match the matrices that exist.
