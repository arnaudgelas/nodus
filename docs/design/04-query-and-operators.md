# 04 — Query surface and operators

## 1. v0 surface (D-27) — Decided

A **typed Rust builder** over a small logical IR; Python mirrors it one-to-one. No text
language in v0 (the v2 language is a documented GQL-flavoured subset with a hyperedge
pattern extension, D-31, and makes no compatibility claim).

| Operator | Kind | Implementation |
|---|---|---|
| label scan | source | label vector (D-09) |
| index lookup | source | equality index if built (D-22), else predicate mask |
| mask filter | set | `eWiseMult` with a predicate mask (D-21) |
| set expand | set | `vxm` / `mxv` over a relation, structural semiring |
| reachability `*min..max` | set | D-29'' below |
| hyper-expand | set | `mxv(H_{T,to}, vxm(v, H_{T,from}))` |
| co-membership | set / matrix | D-13'' below |
| `ExpandRows` | binding | Rust row slicing on `TopologyRead` |
| gather | terminal | ids → column gathers → typed rows (T-026) |
| project · limit · count | terminal | Rust |

Excluded from v0: joins, aggregation beyond count, path enumeration, text language.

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
- Unbounded `max`: the **visited-mask closure** — the frontier is masked by ¬visited, so
  it terminates in ≤ |V| iterations.
- Path mode is **WALK** (ISO GQL's default): cycles are legal and change nothing about
  termination. For bounded lengths the endpoint set differs from TRAIL/SIMPLE; for
  unbounded lengths they coincide. Both facts are stated to users.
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

## 6. `ExpandRows` and the small-frontier path (T-027, T-029)

For binding-preserving 1–2-hop patterns (`(a)-[R]->(b)` where both `a` and `b` are
returned), the set algebra loses the pairing. `ExpandRows` unrolls `(row, nbr)` pairs
directly from `TopologyRead::rows(slot)` — a Rust slice per morsel, no FFI per row.
Above a **measured crossover** in |I| it switches to `GrB_extract A(I,:)` so OpenMP
pays. Small frontiers (a handful of slots) skip vector construction entirely and read
the arrays (T-027).

## 7. Gather (T-026)

```
result vector ──(container view: indices)──► slots ──(shift+gen)──► ids
      ──(batched column gathers, one per projected property)──► typed row batch
```

Multi-edge expansion (if `Identified` survives S-05) happens here via the side tables.
Gather time is reported separately from matrix time in every benchmark; the engine's
value is k-hop, reachability, co-membership and analytics, and the plan does not
pretend otherwise for gather-bound point queries.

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
