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

Both keep 32-bit indices (dims and nvals < 2³¹). Slot-adjacent Rust structures
(`slot → gen`, label vectors, column chunks) are sized by the highest slot in use and
allocated lazily, so neither candidate has an O(dimension) cost outside GraphBLAS.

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
  measures eager/lazy/none for both adjacency and incidence.
- The catalog caps `types × roles` (default 1 024) and reports counts. Per-matrix
  overhead is KB and memory is O(nnz), so this is a sanity limit, not a scaling fix.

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

## 6. Properties (D-19 – D-22) — Decided (v0 subset)

- **Column store**, slot-aligned, chunked at 2¹⁶ slots, one validity bitmap per chunk.
  Vertex and edge properties are both columns indexed by slot.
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

## 7. Invariants (`Database::check()`, T-082)

- Every nonzero in every `A_R`/`H_{T,r}` refers to a live slot with the recorded
  generation.
- Side tables (if `Identified` survives S-05) ↔ tag-bit entries are one-to-one.
- Column validity bitmaps never mark a dead slot valid.
- No published matrix has pending work (`GxB_WILL_WAIT == false`) and every published
  matrix reports `GxB_IS_READONLY`.
- Catalog counts match the matrices that exist.
