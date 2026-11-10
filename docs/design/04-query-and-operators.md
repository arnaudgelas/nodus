# 04 — Query surface and operators

## 1. v0 surface (D-27) — Decided

A **typed Rust builder** over a small logical IR; Python mirrors it one-to-one.
The
original v0 scope had no text language. The later `nodus-gql` crate implements a
GQL-flavoured subset with a hyperedge pattern extension and no compatibility
claim.

| Operator | Kind | Implementation |
|---|---|---|
| label scan | source | label vector (D-09) |
| index lookup | source | equality index if built (D-22), else predicate mask |
| mask filter | set | `eWiseMult` with a predicate mask (D-21) |
| set expand | set | `vxm` / `mxv` over a relation, structural semiring |
| reachability `*min..max` | set | D-29'' below |
| hyper-expand | set | `mxv(H_{T,to}, vxm(v, H_{T,from}))` |
| co-membership | set / matrix | D-13'' below |
| `ExpandRows` | binding | Rust row slicing on `TopologyRead` (`CsrView`, §6 — built) |
| gather | terminal | ids → batched column gathers → typed row batches (T-026, §7 — built) |
| project · limit · count | terminal | Rust |

The original v0 exclusions were joins, aggregation beyond count, path
enumeration, and text language. Joins and a substantial text-language/path
surface now exist; current
composition limits are recorded in `gql-conformance.md` and EP-29–EP-35.

## 2. Set semantics and the type rule

A variable is **set-valued** (a sparse `GrB_Vector<BOOL>` over slots) until it is
gathered, per-row filtered, or (v1) joined. Set operators compose by masked algebra:
`filter-before-expand` is mandatory, and a mask on the output is preferred to a
post-filter.

Type rule (from D-06): relation matrices are read only through **structural /
positional semirings** (`ANY_PAIR`, `LOR_LAND`, `MIN_FIRSTI`, …). A value semiring
requires an explicit typed weight matrix `W_{R,prop}`; the builder refuses to combine an
`A_R` payload with an arithmetic semiring.

## 3. Reachability (D-29'') — Decided

```
Reach(S, R, min, max) = { v : ∃ walk s ⇝ v of length ℓ ∈ [min, max], s ∈ S, edges ∈ R }
```

- `R` is a set of relations; the frontier moves over their **structural union**.
- Bounded `max`: `max` iterations of masked-OR `vxm`; each iteration's frontier is
  bounded by |V| entries. Endpoints are accumulated for every ℓ ≥ min.
- Unbounded `max`: compute exactly `min` WALK steps without masking earlier visits,
  then take the **visited-mask closure** of that frontier. Every qualifying walk has
  such a prefix; masking only its suffix gives exact endpoints and terminates in
  ≤ `min + |V|` iterations.
- Path mode is **WALK** (ISO GQL's default): cycles are legal and change nothing about
  termination. Endpoint sets can differ from TRAIL/SIMPLE even with unbounded `max`
  when `min > 0`, because cycles can satisfy the minimum walk length.
- Results are **deduplicated per endpoint**; paths are not enumerated (v2). Shortest
  paths use positional-semiring parent vectors.

## 4. Co-membership (D-13'') — Decided

Two vertices co-occur in a hyperedge of type `T` when one plays `r₁` and the other `r₂`.

| Form | Expression | Cost | When |
|---|---|---|---|
| **frontier (default)** | `co_members(v,T,r₁,r₂) = mxv(H_{T,r₂}, vxm(v, H_{T,r₁}))` | O(Σ\|e\|) over touched hyperedges; result is a vector | always allowed |
| matrix | `H_{T,r₁} · H_{T,r₂}ᵀ` (masked `mxm`) | dense blocks per hyperedge, Σ_e \|e\|² | only with a mask **or** a passing cardinality guard |

Cardinality guard: refuse the matrix form if `Σ_e |e|² > budget` (default 10⁸ entries)
and return the estimate so the caller can add a mask or switch to frontier form. This
answers the OOM objection (review 4, C-9) without forbidding the operator; line graphs
`Hᵀ H` and s-components (T-071) go through the same guard.

## 5. Role intersection without joins

The canonical example that motivates roles (golden query, T-086''):

```
hyperedges of type Sale with Alice as buyer AND Bob as seller
  = eWiseMult( vxm(alice, H_{Sale,buyer}), vxm(bob, H_{Sale,seller}) )
```

Each `vxm` yields the set of hyperedge columns where the vertex plays the role; the
intersection is a set operation over edge slots. Any number of role constraints
compose this way. Generalising: a conjunction of role constraints on one hyperedge type
is a chain of `eWiseMult`; a disjunction is `eWiseAdd`.

## 6. `ExpandRows` and the small-frontier path (T-027, T-029) — built, and the crossovers measured

For binding-preserving 1–2-hop patterns (`(a)-[R]->(b)` where both `a` and `b` are
returned), the set algebra loses the pairing. `ExpandRows` unrolls `(row, nbr)` pairs
directly from `TopologyRead::rows(slot)` — a Rust slice per morsel, no FFI per row.
Above a **measured crossover** in |I| it switches to `GrB_extract A(I,:)` so OpenMP
pays. Small frontiers (a handful of slots) skip vector construction entirely and read
the arrays (T-027).

**As built** (`nodus-algo`: `topology.rs`, `expand_rows.rs`; §37 of
`V0-SCAFFOLD-STATUS.md`). `TopologyRead` is `CsrView` — a borrowed, allocation-free,
newest-wins view over a published level list, decoding `Ap`/`Ah`/`Ai` to `&[u64]` once per
view rather than once per row. `CsrView::row_slice(r)` is T-027 taken to its limit: for a
single tombstone-free level (the `EveryCommit` steady state) a row read is a **sub-slice
borrow of the level's own `Ai`**, no copy at all. `CsrView::expand_rows(&rows, &mut out)`
is the morsel unroll.

**Both crossovers were swept and both came out "never switch."** 14-core arm64, `--release`,
vendored SuiteSparse:GraphBLAS with OpenMP ON, Erdős–Rényi, `|I| ∈ {1 … 65 536}`:

| what | Rust arm | GraphBLAS arm | crossover |
|---|---|---|---|
| `ExpandRows`, 10⁶ edges, `\|I\| = 1` | 33 ns | 3.07 µs | — |
| `ExpandRows`, 10⁶ edges, `\|I\| = 4 096` | 23.1 µs | 186 µs | — |
| `ExpandRows`, 10⁶ edges, `\|I\| = 65 536` | 620 µs | 1.96 ms | **none found** |
| small-frontier expand, 10⁵ edges, `\|I\| = 1 024` | 69.3 µs | 78.1 µs | |
| small-frontier expand, 10⁵ edges, `\|I\| = 1 536` | 98.6 µs | 81.6 µs | **≈ 1 536 (15 % of \|V\|)** |
| small-frontier expand, 10⁶ edges, `\|I\| = 65 536` | 2.40 ms | 4.73 ms | **none found (65 % of \|V\|)** |

So `ROW_EXTRACT_CROSSOVER` is **none**: `GrB_extract A(I,:)` lost at every swept `|I|` at
both scales, by 3–9×, and its margin *grows* with `|I|` — creating, materialising and
`extractTuples`-ing the output matrix costs more than the CSR slicing it replaces, and
OpenMP does not close that gap. And `VXM_FRONTIER_THRESHOLD` is **none**, for a different
reason worth stating: a `vxm` crossover does exist at 10⁵ edges (≈ 15 % of the vertex space)
but has vanished by 10⁶ edges, where the Rust arm still wins at 65 % of the vertex space. A
threshold that reverses direction between two scales of the same graph family is not a
threshold, and adopting the 10⁵ number would make the larger case slower.

Both GraphBLAS arms are kept, tested (`nodus-algo/tests/read_path_oracle.rs` checks each
against its Rust twin over 25 seeds × 6 shapes) and swept by `nodus-bench readpath`, so a
machine or build where OpenMP does pay needs only the two constants changed. Note that both
arms are correct **only for a single level**: `GrB_extract`/`vxm` see one matrix and know
nothing about newest-wins tombstone shadowing across levels, which is precisely why D-33'''s
Rust merge exists.

## 7. Gather (T-026) — built

```
result pattern ──(slot list, sorted as u64)──► ids (shift+gen, one pass)
      ──(batched column gathers, one pass per projected property)──► typed row batch
```

As built (`nodus-algo/src/gather.rs`): the result stays a **slot list** and is sorted as
`u64` (the old path sorted `VertexId`s by re-resolving each through the allocator *inside the
comparator*); slots become ids in one `shift+gen` pass; each column is then gathered in its
own pass over the whole slot list, so a column's chunk stays hot and its name `String` is
cloned once per **column** instead of once per row per column. `RowBatch` is the column-major
result; `into_rows()` transposes it to the row-major `Row` shape the public API returns.
Multi-edge expansion for `Identified` relations still goes through the side tables.

Measured (14-core arm64, `--release`, 10⁵ vertices / 10⁶ edges, one level):

| gather | rows/s before | rows/s after | matrix half (1-hop expand) |
|---|---:|---:|---:|
| 1 column (`I64`) | 29.3 M | **230.9 M** | 1.90 µs |
| 3 columns (`I64`, `Bool`, interned `String`) | 11.6 M | **39.1 M** | 1.79 µs |

Gather time is reported separately from matrix time in every benchmark
(`nodus-bench readpath`); the engine's value is k-hop, reachability, co-membership and
analytics, and the plan does not pretend otherwise for gather-bound point queries.

**The remaining floor is `Column::get`.** It is the only read `nodus-core`'s column store
exposes, it builds an `Option<Value>` per entry, and for an interned `String` column it
**clones the string**. That is why the 3-column figure is 5.9× below the 1-column figure and
why T-031's compiled predicate gains nothing at all on a `String` column (§8a). Removing it
needs a typed, slot-ranged column read inside `nodus-core`, which this pass did not own.

## 7a. Frontier representation (T-085 §7's headline finding) — fixed

`nodus_core::traversal`'s `k_hop`/`reach` carry the frontier, the visited set and the result
as `HashSet<VertexId>`. T-085 §7 measured a 3-hop BFS spending **90 %** of its time outside
the topology read at one level and **74 %** at five, and identified the cause as hashing ids
the engine minted itself — not property materialisation.

`nodus-algo/src/frontier.rs` is the fix: the frontier is a compact `Vec<u64>` of slot indices
plus a slot-indexed bitset for visited/dedup membership; topology comes from `CsrView`, so a
hop over the `EveryCommit` steady state allocates nothing per row; `VertexId`s exist **only
at the API boundary**. D-29'' semantics are preserved exactly — WALK for bounded `max`
(frontiers are not masked against earlier iterations, endpoints deduplicated per endpoint via
an epoch-stamp array), exactly `min` WALK steps followed by visited-mask closure for
`Unbounded`, seeds excluded from `k_hop`, `min == 0` contributing the sources.

Measured (14-core arm64, `--release`, Erdős–Rényi, one level unless stated):

| | 10⁵ edges / 10⁴ vertices | 10⁶ edges / 10⁵ vertices | 10⁶ edges, 5 levels |
|---|---:|---:|---:|
| 1-hop (via `k_hop`, not `neighbours_out`) | 923 ns → 200 ns (**4.6×**) | 953 ns → 531 ns (**1.8×**) | 1.16 µs → 734 ns (**1.6×**) -- **but see the note below: superseded-by a regression at ≥ 8·10⁵ vertices** |
| 3-hop | 99.3 µs → 5.47 µs (**18.1×**) | 88.6 µs → 4.94 µs (**18.0×**) | 113 µs → 20.1 µs (**5.6×**) |
| unbounded reach | 7.25 ms → 527 µs (**13.8×**) | 40.5 ms → 5.02 ms (**8.1×**) | 134 ms → 55.0 ms (**2.4×**) |

## 8a. Predicate → mask (T-031) — built, and it barely pays

`mask filter` and `label scan` compile their `Predicate` **once** into a `CompiledPredicate`
(the variant matched, the comparison target unpacked to a primitive) so the row loop is one
typed comparison rather than a `Predicate::matches` dispatch per row. Measured at 10⁵ live
rows (10⁶-edge configuration, 14-core arm64, `--release`):

| column | before | after | speed-up |
|---|---:|---:|---:|
| `I64`, `Eq` | 300 µs | 225 µs | 1.33× |
| `Bool`, `Eq` | 325 µs | 225 µs | 1.44× |
| interned `String`, `Eq` | 1.79 ms | 1.80 ms | **0.99× (no gain)** |
| null-heavy `I64` (1 in 32 written), `IsNotNull` | 250 µs | 173 µs | 1.44× |

The honest reading: the predicate dispatch was never the expensive part. `Column::get`'s
per-row `Value` construction is, and for a `String` column its per-row `String` clone swamps
everything — the interned representation is *inside* the column and never escapes it, so a
query-side "vectorised" comparison has nothing to vectorise over. A genuinely vectorised
predicate mask needs `nodus-core` to expose a typed, slot-ranged column read (ideally
comparing interned ids, not materialised strings). Until then, 1.3–1.4× on primitives and
nothing on strings is what is on the table, and the simpler code was kept where it did not
pay.

## 8. Analytics (T-070 – T-072) — built on `v0-engine`, `crates/nodus-algo`

Status as built (`docs/V0-SCAFFOLD-STATUS.md` §30); the original plan text is kept in the
last bullet for the record.

- **Live-induced view (T-072, `live_view.rs`): built.** `LiveView::{structural, identified,
  hyper}(&Snapshot, ..)` merges the relation's levels in Rust (`level::levels_entries`,
  newest-wins, no FFI), re-indexes the **live** vertex slots densely (`Vec<u64>` maps both
  ways; a hyper view's columns are the hyperedges with a live member in the listed roles),
  and fills one owned BOOL `Matrix` with a single `GrB_Matrix_build` under the database-wide
  guard's shared lock (`Snapshot::guard()`, new accessor). The constructor takes
  `&Snapshot` and the struct holds no `Arc<Snapshot>`, level or published matrix — the
  "extract, **drop the snapshot**, run on the private copy, remap" lifecycle of
  [06 §5](06-concurrency-v1.md) is enforced by type, and tested (`Arc::strong_count`
  unchanged). Views are BOOL only; there is no valued view because no weight matrix exists.
- **LAGraph is not vendored** (only SuiteSparse:GraphBLAS is, under `vendor/`), so the
  kernels are **native GraphBLAS implementations of the LAGraph formulations**, and the
  "ε-equal to LAGraph" target is met against naive Rust oracles instead (≥ 30 seeds × sizes,
  incl. deletes across several levels under `SizeTiered`). The "within 2× of LAGraph" target
  is therefore **unmeasured**; absolute timings are in §30.
- **Native (T-070, `analytics.rs`):** BFS levels + parents (push `vxm`, complement mask,
  `MIN_SECONDI` parents), connected components (min-label propagation with one
  pointer-jumping step per iteration — FastSV's core, not the full FastSV), PageRank
  (d = 0.85, tolerance, max iterations, dangling mass redistributed — LAGraph
  `LAGr_PageRank`'s formulation, ε = 1e-6 L1 against the oracle), triangle count
  (`C<L> = L·L`, PLUS_PAIR — the "Sandia LL" variant), degree stats (out/in, min/max/mean,
  log₂ histogram). Results are remapped to original slot ids.
- **Deferred: weighted SSSP.** No weight matrix `W_{R,prop}` exists (D-06's value semirings
  need one; the identified relation's UINT64 cells are edge *ids*). Build it when a weight
  matrix is materialised from a property column; nothing here pretends otherwise.
- **Hypergraph-native (T-071, `hyper_analytics.rs`): built.** Hyperdegree per vertex and per
  hyperedge (row/column counts of `H`); s-components on either side (`H·Hᵀ` for vertices,
  `Hᵀ·H` for hyperedges, PLUS_PAIR counts then `select(VALUEGE, s)` then the CC kernel)
  behind the D-13'' cardinality guard (`Σ_e|e|²` / `Σ_v d(v)²` ≤ budget, default 10⁸, refused
  with the estimate); a **2-section clustering coefficient** (`cc(v) = closed pairs in the
  clique-expansion neighbourhood / C(|N(v)|, 2)`), guarded twice (`H·Hᵀ`, then `G·G`).
- **Guard, stated plainly:** on this OpenMP-less vendored build a kernel's GraphBLAS work
  must not overlap a commit's container load (§20), so every kernel takes the shared guard
  per iteration/`mxm` (`LiveView::with_guard`). Nothing is pinned, but a concurrent commit
  waits for at most one such stretch. With an OpenMP build and a per-`GxB_Context` thread
  budget (D-18) that exclusion could be dropped; `with_guard` is the one place to do it.
  *(Plan text: "Analytics may use the full OpenMP budget of their `GxB_Context`" — not yet,
  the build is OpenMP-less.)*

- **Public through the facade and Python (section 34).** `nodus::analytics` wraps
  `LiveView` in facade types: `Snapshot::live_view(relation)` /
  `Snapshot::hyper_live_view(hyper, roles)` build one view, and `LiveView::{bfs,
  connected_components, pagerank, triangle_count, degree_stats, hyperdegree, s_components,
  hyper_clustering}` run on it, so several kernels share one build. Results are in
  `VertexId`/`EdgeId`, never slots (the wrapper records the id behind each dense row and
  column at construction; the view still holds no snapshot and pins no epoch). One-shot forms
  (`Snapshot::pagerank(relation, opts)` and friends) build a view, run and drop it. The two
  analytics errors Lane C had flattened into `Error::Internal` now have real facade variants:
  `Error::NotInView { slot }` and `Error::ViewNotSquare`. Python mirrors all of it
  (`nodus.LiveView`, `Snapshot.pagerank(...)`, ...) with results as dicts of NumPy arrays --
  **copies**, unlike `CsrMatrix`, because the kernels return owned Rust vectors and there is no
  engine buffer to alias.

## 8b. Bulk load (T-025) -- built

`WriteTxn::add_edges_batch(relation, &[(src, dst)])` and
`WriteTxn::add_hyperedges_batch(hyper, &[&[(role, members)]])` are the import path. The batch
form resolves both endpoints of every pair, sorts and deduplicates the COO batch, grows the
level's dimension once, and records the pairs into the transaction's write-set in ascending
order -- against `add_edge`'s per-edge id resolution, per-edge capacity check and second
existence probe.

It is **not** a different storage path, and the [06 section 2](06-concurrency-v1.md)
guardrails hold unchanged: the write-set is the same one `add_edge` fills, consumed once by
`WorkingLevels::publish` to build **one new peer level**. Nothing is accumulated into an
existing matrix, nothing is resized in place, nothing is cleared, and no threshold or delta
appears.

Measured (release, macOS arm64, `cargo run --release --example batch_build_bench`): **1.53x**
at 10^5 edges over 10^4 vertices and **2.28x** at 10^6 edges over 10^5 vertices, on the
write-set fill; end-to-end (fill + commit) 1.52x and 2.25x. That is a modest win and the
reason is stated plainly in section 34: the write-set is a `BTreeMap` + `BTreeSet` in
`nodus-core`'s `level.rs`, so the remaining per-edge cost is two tree insertions that only a
change to that module could remove -- and `level.rs` was off limits to this pass.

## 9. Golden queries (T-086'')

Twenty builder queries over LDBC SNB SF0.1–1 and the DBLP co-authorship hypergraph
(HIF), each with a reference answer from the naive oracle graph (T-080). v5 adds the
role-intersection query (§5) and a co-membership guard test (a hyperedge large enough to
trip the budget must be refused with an estimate). Every golden query also records its
`mxm`/masked/LAGraph vs `vxm` time split — the same measurement that drives Phase P exit
criterion 4.

## 10. v1: two executors, one plan (D-28) — v1 design

```
             logical plan (bound/unbound variable analysis)
                 │                             │
     Rust relational pipeline           GraphBLAS algebraic sub-plans
     morsel-driven, vectorised          set expand · Reach · hyper-expand
     ExpandRows · hash joins · gather   co-membership · masked mxm · analytics
                 │                             │
                 └──── Collect / Bind bridges ──┘
```

- `Collect`: rows → set (a bound variable's column becomes a mask/frontier).
- `Bind`: set → rows (a frontier is unrolled into a binding column).
- Variables stay set-valued as long as possible; the planner inserts bridges only where
  a per-row filter, join, or return forces it.
- The planner needs statistics (degree distributions, label cardinalities) and a
  golden-semantics suite; both are WS6 items in Part II.

### 8b. Real-dataset check of the read-path crossovers (lane `real-datasets`, engine `f20a980`)

Superseded-by note for the 1-hop row of §7's table (the original measurements above stand as
measured at V = 10⁴-10⁵ on Erdős–Rényi). On real graphs and on ER at the same V, the 1-hop
fast path is **slower** than the old path at large V: after/before = **0.36x** web-Google
(651 -> 1 815 ns, V = 875 713), **0.17x** roadNet-CA (460 -> 2 717 ns, V = 1.97 M), **0.11x**
soc-LiveJournal1 (1.07 -> 9.8 us, V = 4.85 M); ER at the same V gives 0.31x. It scales with V
(per-call O(V) work), not with skew. **Regression open at the time of this measurement; FIXED in lane `one-hop-regression`, integrated in lane `final` (`V0-SCAFFOLD-STATUS.md` §47): root cause was an O(V) bitmap zero-fill per call; the new `Visited` set makes the call O(slots touched), and the slot path is now 4.0x-6.8x faster than the old path at every V measured (0.09-0.16 us at V = 10^5..5x10^6). The 3-hop
and unbounded rows still win on real graphs (unbounded reach 8.4-9x on Google/road/LJ; 3-hop
BFS 6.2-183x except road-like bounded-degree graphs, 1.0x). The `ExpandRows` and
small-frontier crossover sweeps (§6) were run on real graphs but not analysed
(`docs/measurements/real-datasets/readpath-*`). Source: `docs/lane-notes/real-datasets.md` §4.
