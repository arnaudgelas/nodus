# nodus — Plan v4: an embedded hypergraph engine on SuiteSparse:GraphBLAS

> **Task status (audited 2026-10-05):** task lines carry an inline `[DONE|PARTIAL|NOT STARTED|SUPERSEDED|EXTERNAL]` tag. Each status was established from code, tests and commands and independently re-verified; evidence, unmet criteria and plan-text drift are in [`PLAN-STATUS.md`](PLAN-STATUS.md). The plan text itself is unchanged.

Status: **draft v4 (2026-09-20)**. Supersedes v1–v3 (`docs/PLAN.v{1,2,3}.md`, kept for
the audit trail). v4 is a **consolidation**: three review rounds had layered response
tables onto the plan; this version folds every accepted change into the design itself,
records the review log once (§R), and — answering the "motte-and-bailey" charge
structurally — splits the document into **Part I: v0, funded, detailed** and **Part II:
v1, designed, not funded**.

Principle: **GraphBLAS is the topology storage format and the set-algebra/analytics
engine. Rust owns identity, bindings, joins, properties, mutation, durability.**

---

## R. Review log (three rounds)

### R3 — verdicts on review 3

| # | Claim | Verdict | Effect |
|---|---|---|---|
| R3.1 | `GxB_NEVER_HYPER` (v3 D-32) costs O(capacity) per matrix; "257 GB". | **ACCEPT the mechanism, not the number.** Capacity is the next power of two above \|V\| (D-10), not 2³¹; at 10 M vertices the row-pointer array is 64–128 MB **per matrix**, and with dozens of relation/role matrices that is still gigabytes of zeros — the v3 fix was wrong. | **D-32'' reverts to hypersparse** and removes the lazy hyper-hash hazard through the documented knobs instead: the hyper-hash is either built before publication or disabled (`GxB_HYPER_HASH` threshold → never build; row lookup becomes O(log nvec) on `Ah`, which is Algorithm 1000's own design). Which of the two is chosen — and whether `GrB_wait(MATERIALIZE)` already builds it — is verified in source in T-015. |
| R3.2 | Per-relation `RwLock` fallback breaks snapshot isolation; long analytics stall folds; no reader-reader protection. | **PARTIAL.** Global analytics run on a live-induced *copy* (T-072), not on `Base`, so they hold no lock; folds are deferred, not on the commit path; and `Base` is never mutated while referenced (folds into a copy — D-16, already in v3). The lock was only ever for the reader-reader question, and if the User Guide's guarantee for materialised inputs were false, *no* lock-free design exists. | Fallback restated honestly (D-17): if T-015 disproves the documented guarantee, readers of one relation are **serialised by a per-relation mutex** (the reviewer's Option A, scoped per relation, not per database), and the memory model is re-measured. |
| R3.3 | `GrB_extract A(I,:)` per 1 024-row morsel is 100× slower than slicing `row_ptrs[u]..row_ptrs[u+1]`; eject GraphBLAS from the pipeline. | **ACCEPT the observation, REJECT the conclusion.** The snapshot's matrices *are* CSR arrays. Immutable snapshots make a **zero-copy CSR view** (`Ap/Ah/Ai/Ax` reached through the public `GxB_Iterator` struct or a C shim of its inline accessors) sound for the snapshot's lifetime. Row slicing is then a Rust pointer slice with no FFI per row. `GrB_extract` is kept only for large batched `I` where OpenMP pays (crossover measured). | D-28: `ExpandRows` reads the CSR view; T-029 rewritten. Nothing to eject — GraphBLAS is the storage format. |
| R3.4 | 2.5-week WAL is hubris (sector torn writes, macOS `F_FULLFSYNC`, segment rollover); `NeedsReopen` is a zombie with an infinite replay loop. | **PARTIAL.** Torn writes are what per-record CRC + commit framing handle, on any sector size. `F_FULLFSYNC` on macOS: correct, missing, added. Segment rollover was in v1 and dropped from v3's wording: restored. Effort raised to 3–4 weeks with an explicit requirement list. `NeedsReopen`: the writer applies to *its own copies*; the published snapshot is never partially mutated, so "FFI has no rollback" does not apply. The **replay loop on an apply-time OOM is real** and now handled: constraints are validated *before* logging (logical failures never reach the log), and recovery runs with a memory check and a read-only recovery mode. | Part II D-23/D-26 updated. |
| R3.6 (companions) | Epoch retirement + a 15-minute reader ratchets slot growth into permanent capacity doubling; doubling at 10⁸ edges is a 10–25 s stop-the-world with 3× memory. | **ACCEPT the mechanism; the fix removes it entirely.** With hypersparse storage the dimension costs nothing, so D-10 now prefers a **fixed dimension of 2³¹−1 and never resizes**; the "ratchet" then has no memory consequence, and long analytics release their snapshot after building the live view (T-072). | D-10 rewritten; S-02 measures (A) vs (B). |
| R3.7 (companions) | Multi-edge tag bit in the gather loop is a branch-misprediction/B-tree cliff that "destroys vectorisation". | **REJECT.** A rarely-taken branch is perfectly predicted; index gathers are not SIMD-vectorised in any engine. S-05 may remove the side tables regardless, for representational reasons, not this one. | None. |
| R3.8 (companions) | Two-tier property storage (hot row-interleaved store) and incremental/mmap checkpoints are "mandatory". | **PARTIAL.** Incremental checkpointing via per-object dirty flags is cheap and adopted (D-24). A hot row store is a legitimate optimisation *if* T-026/T-085 show gather-bound workloads matter to v0 users; it is recorded as a v1 option, not adopted on assertion. `mmap`-backed matrices are not possible without owning GraphBLAS's allocator for every array (memory arenas in 10.4 make it *conceivable*; noted, not planned). | D-24; Part II option list. |
| R3.5 | "Library" v0 vs "4.5-year RDBMS" plan is a shell game; PyPI wheels with OpenMP collide with PyTorch/NumPy; LadybugDB exists. | **ACCEPT the structural criticism** — hence Part I / Part II. Wheels: `python-suitesparse-graphblas` has shipped OpenMP-enabled wheels for years alongside NumPy/SciPy/PyTorch; runtime collisions are a known, managed packaging problem (bundle `libgomp`/`libomp` via auditwheel/delocate, document `multiprocessing` start method `spawn`), not a fatality; S-01 and T-017 cover it. LadybugDB: answered in R2 — different product. | Part I is the funded scope; Part II is kept so v0 decisions do not foreclose v1, and is explicitly unfunded. |

Answers to review 3's three questions: (1) neither A nor B — hypersparse with the hash
pre-built or disabled (documented knobs); (2) no — the pipeline slices the snapshot's
own CSR arrays zero-copy; `GrB_extract` only for large batches; (3) **v0 is funded**:
in-memory hypergraph engine, Rust core, Python bindings, save/load. v1 is a design,
not a commitment. "Eject SuiteSparse and build on Arrow/DuckDB" is a different project
from the one the owner asked for.

### R2 — accepted from review 2 (details in `PLAN.v3.md` §B)
Row-block algebra corrected (reduction, not concatenation); binding-preserving pattern
matching moved to a Rust relational pipeline; redb replaced by a single append-only log
with checkpoint-only columns/matrices; streaming checkpoints from container views;
traversal/gather reported separately; Python bindings pulled into v0; Kùzu archived
(2025-10-10), forks exist.

---

## 0. Facts

| Fact | Consequence |
|---|---|
| SuiteSparse:GraphBLAS 10.5.1 (2026-09-12), Apache-2.0. | Pin ≥ 10.5.1. |
| Published Rust bindings are CC BY-NC 4.0. | Own `-sys` crate. |
| User Guide: after `GrB_wait(…, GrB_MATERIALIZE)` a matrix may be used as input by multiple user threads simultaneously; multiple iterators may run in parallel; `GxB_WILL_WAIT` is queryable. | Snapshot immutability is built on a documented guarantee. |
| Hypersparse matrices carry an optional hyper-hash (`A->Y`) built lazily "when needed" (only if nvec > 1024 by default); `GxB_HYPER_HASH` (global int64 / per-matrix) controls it; `GxB_pack/unpack_HyperHash` exist. Whether `wait` builds it is undocumented. | D-32'': pre-build or disable; verify in source (T-015). |
| `GxB_Iterator` accessors are `static inline` in `GraphBLAS.h` over a public struct; bindgen does not emit inline functions. | CSR view via a C shim (official) or struct reads (measured later). |
| `GxB_Context`: per-user-thread `NTHREADS`/`CHUNK`. | T-016. |
| 32-bit indices only when dims/nvals < 2³¹. | D-10. |
| `GrB_extract A(I,J)` with large `I` optimised in 10.3.0. | Large-batch expansion only. |
| `GrB_wait` merge cost (O(nnz) vs O(touched vectors)) is undocumented. | Part II S-04 measures first. |
| macOS `fsync` does not flush the drive cache; `F_FULLFSYNC` does. | Part II D-23. |
| Kùzu archived 2025-10-10; MIT forks (LadybugDB, Vela, Bighorn). `python-suitesparse-graphblas` ships OpenMP wheels. | Positioning (§C); packaging precedent. |
| ISO GQL path modes: WALK (default), TRAIL, SIMPLE, ACYCLIC. | Reachability semantics in v0/v1. |

---

## C. What is funded, and what is not

**Funded: v0 — an in-memory hypergraph engine.** Property graph + role-typed hypergraph;
single-threaded mutation API; whole-database save/load; semiring-parametrised traversal
and reachability; analytics (LAGraph-backed on live views + hypergraph-native); Rust
crate + Python package with SciPy/NumPy/HIF interop. No transactions, no log, no
concurrent readers, no query language. **It is a library.** Its job is to find out
whether the hypergraph-plus-algebra combination has users, and what they mutate.

**Not funded: v1 — a durable database** (Part II). Designed now only so that v0's data
structures (generation ids, epoch-retirable slots, immutable snapshot objects,
checkpoint format) do not have to be rewritten if v1 is built. Built only on v0 evidence
(Q-02 answered by usage, not assumption).

**Not this project:** Cypher-first LPG engines. If that is the goal: fork LadybugDB.

---

# Part I — v0 (funded)

## I.1 Decisions

### Licensing and build
- **D-01** Dependencies: Apache-2.0 / MIT / BSD / Zlib / ISC / MPL-2.0 / OpenLDAP / Unlicense only; `cargo-deny` gate.
- **D-02** nodus licence deferred (Q-01); all choices keep proprietary / Apache-2.0 / dual open. DCO before external contributions.
- **D-03** OpenMP runtime linked dynamically in library builds (`libomp` clang/macOS, `libgomp` gcc/Linux); wheels bundle the runtime the way `python-suitesparse-graphblas` does; static `libomp` only in the CLI binary. Never two runtimes.
- **D-04** GraphBLAS vendored as a pinned submodule (v10.5.1), CMake from `build.rs`, `GRAPHBLAS_USE_JIT=OFF`, `GRAPHBLAS_COMPACT=OFF`; OpenMP absent → build error with instructions; `no-openmp` feature for CI only; `system` feature for distros.

### Identity and topology
- **D-05** `VertexId = gen:u24 << 40 | slot:u40`; `EdgeId` likewise. `slot → gen` is a `Vec<u32>`; `id → slot` is a shift + generation check; no hash maps. v0 (single-threaded) reuses slots immediately after deletion; the *representation* is epoch-retirement-ready for v1. Ids are stable for the life of a database file; compaction is an explicit offline rebuild that renumbers.
- **D-06** Relation kinds: `Structural` (`A_R : BOOL`, iso) and `Identified` (`A_R : UINT64` = `EdgeId`, tag bit 63 → multi-edge side tables keyed `(R,s,t)` and `(R,t,s)`). `A_R` is exposed only through structural/positional semirings; value semirings require a typed weight matrix `W_{R,prop}` materialised from an edge column. S-05 evaluates "all binary edges as 2-role incidence" and may replace `Identified`.
- **D-08** Transposes (adjacency and incidence): lazy, cached per database state, invalidated by writes; S-03 measures eager/lazy/none.
- **D-09** One `GrB_Vector<BOOL>` per label; `alive` vector.
- **D-10** Dimension policy, two candidates measured in S-02, both keeping 32-bit indices:
  - **(A, preferred) fixed dimension 2³¹−1, hypersparse.** Memory is O(nvec), never O(dimension); there is *no resize, ever*, so no stop-the-world growth and no capacity "ratchet" under churn (both raised by the storage critique for the doubling scheme). Frontier vectors stay sparse; global analytics run on compacted live views (T-072), so dense O(dimension) vectors never exist. Cost: `Ah` binary search (or the hyper-hash, D-32'') for row lookup; some kernels lose the bitmap/full fast paths because nothing is ever "dense" relative to 2³¹.
  - **(B) capacity = next power of two ≥ \|V\|, doubled on growth** — kept only if (A) measurably loses on traversal.
  Slot-adjacent Rust structures (`slot → gen`, label vectors, column chunks) are sized by the highest slot in use and allocated lazily, so neither candidate has an O(dimension) cost outside GraphBLAS.
- **D-32''** Matrices use SuiteSparse's automatic sparse/hypersparse selection. The hyper-hash is never built lazily on a *published* object: either pre-built before publication (if `wait(MATERIALIZE)` or `GxB_unpack/pack_HyperHash` provably builds it — T-015 reads the source) or globally disabled via `GxB_HYPER_HASH` (O(log nvec) row lookup on `Ah`). Decision recorded after T-015. In v0 this matters only for the CSR view invariant; in v1 it is the reader-safety invariant.
- **D-33 (new)** **Zero-copy CSR view**: for an immutable matrix, Rust holds a `CsrView { ap, ah?, ai, ax?, nvec, ... }` obtained through a C shim over the official `GxB_Iterator` inline accessors (v0) — later possibly by reading the public iterator struct directly if measured worthwhile. Row slicing is a pointer slice; no FFI per row. Views are invalidated by any mutation (v0: `&mut` borrow rules enforce it; v1: snapshot lifetime).

### Hypergraph model
- **D-11** Hyperedge type `T` declares roles `r₁..r_k`; one incidence matrix `H_{T,r} : V × E_T` per (type, role); `BOOL` iso or `UINT32` ordinal (Q-04).
- **D-12** One `EdgeId` space for binary and hyperedges.
- **D-13** Operators: `incident(v,T,r) = vxm(v, H_{T,r})`; `members(e,T,r) = mxv(H_{T,r}, e)`; `hyper_expand = mxv(H_{T,to}, vxm(v, H_{T,from}))`; co-membership `H Hᵀ`, line graph `Hᵀ H` (masked `mxm`).

### Threads
- **D-18** Every thread calling GraphBLAS engages a `GxB_Context`; v0 has one mutating thread but analytics may use the full budget. Async callers use their blocking pool (documented).

### Properties (v0 subset)
- **D-19** Column store, slot-aligned, chunked (2¹⁶), validity bitmaps; types inferred on first write with numeric widening; `Any` column type; staged (validate-then-apply) bulk import.
- **D-20** Values: `Null, Bool, I64, F64, String (interned), Bytes, Timestamp`.
- **D-21** Set predicates → `GrB_Vector<BOOL>` masks; small frontiers use the CSR view directly.
- **D-22** Equality hash index per (label, property); ordered index optional. v0 rebuilds indexes on load.

### Persistence (v0 = save/load only)
- **D-24** Checkpoint directory `snap/`: per-matrix files streamed from `GxB_Container` views (index/value arrays, zstd-framed), column chunk files, generation vectors, catalog; `MANIFEST` written by atomic rename. Format versioned and documented (`docs/format.md`). No GraphBLAS serialized blobs. **Incremental by construction:** each matrix and column chunk carries a "dirty since checkpoint N" flag; an unchanged object is referenced from the previous checkpoint, not rewritten. v1 runs the writer off a read snapshot in a background thread so checkpoint I/O never sits on the commit path.

### Query surface (v0)
- **D-27** Typed Rust builder over a small logical IR; Python mirrors it. Operators: label scan, index lookup, mask filter, set expand (`vxm`/`mxv`), reachability (`*min..max`, WALK/endpoint semantics), hyper-expand, co-membership, `ExpandRows` on the CSR view for binding-preserving 1–2-hop patterns, gather, project, limit, count. No joins, no aggregation beyond count, no text language.
- **D-29** Variable-length = reachability (GQL WALK, rows deduplicated per endpoint, bounded). Shortest paths via positional-semiring parents.

## I.2 Tasks (v0)

Effort = focused weeks (range), one experienced systems engineer; ×1.3–1.5 for review/integration.

### WS0 — Repository and policy (7–9)
- **T-001** `[DONE]` Workspace (`graphblas-sys, graphblas, nodus-core, nodus-store, nodus-algo, nodus, nodus-py`) · 0.5.
- **T-002** `[EXTERNAL]` `cargo-deny`/`cargo-about` gate · 0.5 · T-001 · NC crate on a test branch fails CI.
- **T-003** `[EXTERNAL]` CI: Linux gcc/clang x86-64, Linux aarch64, macOS arm64; ASan/UBSan for the C build; Miri for pure-Rust crates · 2 · T-010.
- **T-005** `[PARTIAL]` Benchmark harness + dataset fetcher (SNAP, LDBC Graphalytics, MatrixMarket, HIF) · 2 · T-025.

### WS1 — GraphBLAS FFI (16–20)
- **T-010** `[PARTIAL]` `graphblas-sys`: submodule @ v10.5.1, CMake in `build.rs`, bindgen allow-list, `system` feature · 2 · T-001.
- **T-011** `[DONE]` Committed bindings + regeneration diff check · 0.5 · T-010.
- **T-012** `[PARTIAL]` Safe core: `Context`, type markers, `Matrix<T>`/`Vector<T>`/`Scalar<T>`, `Drop`, `Send` · 2 · T-010 · leak-free under ASan/valgrind.
- **T-013** `[PARTIAL]` Ops surface (descriptors; built-in ops/monoids/semirings incl. positional; `mxm/mxv/vxm`; eWise; apply; select; reduce; assign/extract; transpose; element ops; build; extractTuples; resize; wait; dup; clear; sparsity controls) · 3–5 · T-012 · per-op tests.
- **T-014** `[PARTIAL]` Bulk I/O: `GxB_Container` load/unload (32/64-bit), iterators · 1.5 · T-012 · round-trip proptest.
- **T-015** `[DONE]` Immutability/shared-read audit: (a) read `GB_wait.c`, `GB_hyper_hash_build.c`, and the entry paths of every op we use; determine whether MATERIALIZE builds the hyper-hash and which knob to use (D-32''); (b) TSan/ASan test: N threads × all ops + iterators on one materialised sparse *and* hypersparse matrix; (c) decision record · 1.5 · T-013 · **gate for D-33 in v0 and D-14 in v1**.
- **T-016** `[PARTIAL]` `GxB_Context` wrapper + thread budget · 1 · T-012.
- **T-017** `[PARTIAL]` Packaging: OpenMP detection with actionable errors; dynamic runtime; macOS `libomp`; wheel bundling test with NumPy+PyTorch loaded in the same process; `multiprocessing` guidance · 2 · T-010.
- **T-018** `[PARTIAL]` JIT-off audit: allow-listed semirings/ops JIT-off vs JIT-on; > 2× gaps get PreJIT or are dropped · 1 · T-013, T-005.
- **T-019 `[SUPERSEDED]` (new)** CSR view: C shim over `GxB_Iterator` inline accessors (row seek, entry access, Ah lookup), Rust `CsrView` with lifetime tied to the immutable matrix borrow; benchmark row slicing vs iterator FFI vs `GrB_extract` at \|I\| ∈ {1, 10², 10⁴, 10⁶} · 1.5 · T-014.
- **S-01** `[PARTIAL]` Fork/exec, multi-process, `GxB_atfork_*`, Python `multiprocessing` (fork vs spawn) · 0.5 · T-012.

### WS2 — Kernel (19–25)
- **T-020** `[DONE]` Generation ids, slot allocator (immediate reuse in v0; retirement-queue-ready) · 1 · T-001.
- **S-02** `[DONE]` Dimension policy (D-10): fixed 2³¹−1 hypersparse vs doubling capacity — traversal (`vxm` on sparse frontiers, `mxm` chains), insert throughput, memory, 32-bit index retention, kernel format choices (`GxB_SPARSITY_STATUS` observed) · 1.5 · T-013, T-005 · decision record.
- **S-03** `[DONE]` Transposes (adjacency + incidence): eager/lazy/none · 1–2 · S-02.
- **S-05** `[DONE]` Binary edges as 2-role incidence vs `Identified` adjacency + side tables: memory, traversal, gather · 2 · T-023, T-026.
- **T-021** `[DONE]` `Relation` (`Structural`, `Identified`), side tables, neighbours/degree/edge lookup · 3 · T-020, S-02, S-03 · oracle differential tests, 50 seeds.
- **T-022** `[PARTIAL]` Vertex delete across relations/incidences; hyperedge cascade policy · 1 · T-021, T-023.
- **T-023** `[DONE]` `HyperRelation` (roles), CRUD, membership queries · 3 · T-020, S-02 · oracle tests.
- **T-024** `[PARTIAL]` Traversal primitives (set frontier `vxm/mxv`, masked BFS, k-hop, reachability, `mxm` chains, type rule of D-06) · 2 · T-021, T-023 · equals oracle; BFS = LAGraph.
- **T-025** `[DONE]` Batch build (COO → build / container) for import and load · 1 · T-021, T-023, T-014.
- **T-026** `[PARTIAL]` Gather operator: result pattern via container view → ids by shift → batched column gathers (vertex/edge properties, multi-edge expansion) → typed row batches · 3 · T-021, T-030 · rows/s benchmark, reported separately from matrix time.
- **T-027** `[DONE]` Small-frontier fast path on the CSR view · 0.5 · T-019, T-024.
- **T-029** `[DONE]` `ExpandRows`: CSR-view slicing for morsels; `GrB_extract A(I,:)` above the measured crossover; unroll to (row, nbr) pairs · 1 · T-019, T-021.

### WS3 — Properties, v0 subset (4–5)
- **T-030** `[PARTIAL]` `Value`, interner, chunked typed columns with validity bitmaps · 2 · T-020.
- **T-031** `[PARTIAL]` Predicate → mask, vectorised · 1.5 · T-030, T-013.
- **T-033** `[PARTIAL]` Catalog + schema rules (widening, `Any`, staged import) · 1 · T-030. (Indexes T-032 deferred to v1 unless v0 users need them.)

### WS5 — Save/load (5–6)
- **T-051** `[PARTIAL]` Streaming checkpoint writer from container views + columns + generations + catalog; `MANIFEST`; peak-memory test · 2.5 · T-014, T-030.
- **T-052** `[PARTIAL]` Load: container load + column chunks + index rebuild + invariant check; timed at 10⁷ and 10⁸ edges · 1.5 · T-051, T-025.
- **T-054** `[PARTIAL]` `docs/format.md` · 1 · T-051.

### WS7 — Analytics (6–8)
- **T-070** `[PARTIAL]` BFS, SSSP (on weight matrices), CC, PageRank, TC, degree stats: LAGraph on live-induced views, native where LAGraph's interface does not fit · 3–4 · T-024, T-072 · ε-equal to LAGraph; within 2× on the same view.
- **T-071** `[DONE]` Hypergraph analytics: hyperdegree, s-components via `H Hᵀ`, clustering coefficient · 2 · T-023.
- **T-072** `[PARTIAL]` Live-induced view: `GrB_extract` on live slots, structural `BOOL` copy, cached until next mutation, result remap. (v1: a long-running analytics job builds its view and then **releases its snapshot**, so it never pins epochs or matrices for its whole runtime — the "long reader" objection to epoch retirement is answered by never holding a snapshot longer than the extract.) · 1 · T-021.

### WS8 — Verification, v0 subset (7–9)
- **T-080** `[DONE]` Oracle differential framework (naive reference graph; shared proptest op sequences) · 2 · T-021.
- **T-082** `[DONE]` `Database::check()` invariants (matrix ↔ id maps ↔ side tables ↔ columns; no pending work; generations) · 1.5 · T-021, T-023, T-030.
- **T-083** `[DONE]` Fuzz the checkpoint loader (mutated files must error, never crash) · 1 · T-051.
- **T-085** `[PARTIAL]` Benchmarks + **published memory model** (B/vertex, B/edge per relation kind, with/without transposes, at 10⁶–10⁸) + traversal/gather split per query class · 2 · T-070, T-026.
- **T-086** `[PARTIAL]` Validation: LDBC SNB SF0.1–1; DBLP co-authorship hypergraph (HIF); 20 golden queries via the builder · 2 · T-025, T-024.
- **T-087** `[PARTIAL]` `unsafe` audit (FFI, CSR view), ASan/Miri, `cargo geiger` · 1 · T-019.

### WS9 — API, Python, docs (7–9)
- **T-090** `[DONE]` `nodus` facade (no GraphBLAS types in the public API; compile-time check) · 2 · T-024, T-030, T-070.
- **T-091** `[PARTIAL]` Import/export: CSV, Parquet, MatrixMarket, HIF; staged validation · 1.5 · T-025, T-090.
- **T-093** `[DONE]` Docs: architecture, data model, memory model, format, API guide, threading/fork guidance · 1.5 · T-090.
- **T-094** `[PARTIAL]` Python package (PyO3/maturin): open/save/load, CRUD, builder, analytics, zero-copy SciPy CSR export of relation/incidence matrices, HIF/HyperNetX import; wheels for the T-003 targets · 3–4 · T-090, T-017.

### v0 totals and gates
- **Effort: ≈ 71–91 focused weeks** (≈ 1.4–1.8 years solo; ≈ 7–9 months for three engineers, before overhead).
- **Gates:** T-015 (immutability audit) and S-05 (representation) are the decisions most likely to change code; both are early.
- **Exit:** load real graph and hypergraph datasets from Python and Rust; mutate; save/load; traversal, reachability, co-membership, analytics; SciPy interop; published memory model; oracle tests green on 50 seeds.
- **Critical path:** T-010 → T-012 → T-013 → T-015 → T-019 → T-021 → T-026/T-029 → S-05 → T-051/T-052 → T-094.

---

# Part II — v1 design (not funded)

Kept so v0 does not foreclose it. Coarse tasks; effort is indicative only.

### II.1 Decisions
- **D-14** Single writer, many readers on `Arc<Snapshot>`; commit = pointer swap; snapshot objects immutable and materialised.
- **D-15** Per relation: immutable `Base` + writer-side `Δ⁺/Δ⁻`.
- **D-16** Fold policy — *measure first* (`GrB_wait` cost vs `k`, `nnz`); fold **in place when unreferenced**, else into a copy; Δ⁺ composes for idempotent ⊕; Δ⁻ via column-restricted recheck or eager fold; non-idempotent semirings on folded `Base`; blocked relations (column blocks: `vxm` concatenates, `mxv` reduces) only if folds prove O(nnz).
- **D-17** Snapshot objects: `wait(MATERIALIZE)`, hyper-hash pre-built or disabled (D-32''), `GxB_WILL_WAIT == false` asserted. Fallback if T-015 disproves shared reads: per-relation reader mutex (readers of one relation serialised); long analytics pin a live-induced copy anyway.
- **D-05 (v1)** Slots retired with the commit epoch; reused only when the oldest live snapshot is newer.
- **D-23** One append-only log: length-prefixed records, CRC32C, `Begin/Commit` framing, **segment files with rollover**, fsync / group commit, **`F_FULLFSYNC` on macOS**, torn-tail truncation at the last valid commit. Columns and matrices are checkpoint-only (D-24 format). Constraints validated *before* logging so no logically invalid record is ever durable.
- **D-26** Recovery: `MANIFEST` → checkpoint → replay (batched `setElement` + one `wait` per matrix, or container append + rebuild — measured) → indexes → invariants. Apply-time failure after a durable commit ⇒ `NeedsReopen` (reads continue on the last snapshot, writes refused); reopen replays with a memory check and offers a read-only recovery mode so an apply-time OOM cannot loop. Log bounded to ≤ 10 % of checkpoint size.
- **D-28** Two executors, one plan: a Rust relational pipeline (morsel-driven, vectorised; `ExpandRows` on the CSR view; hash joins; gather) and GraphBLAS algebraic sub-plans (set expand, reachability, hyper-expand, co-membership, masked `mxm`, masks, analytics) with `Collect`/`Bind` bridges; variables stay set-valued until returned, per-row filtered, or joined; filter-before-expand mandatory.
- **D-31** v2 language: documented GQL-flavoured subset + hyperedge pattern extension; no compatibility claim.
- **Options recorded, not adopted** (decide on v0 measurements): hot row-interleaved store for the 2–4 most-projected properties per label (if gather dominates real workloads); mmap/arena-backed matrices (requires owning every GraphBLAS allocation via 10.4 memory arenas); blocked relations (only if `GrB_wait` proves O(nnz)).

### II.2 Coarse tasks (indicative effort)
- **S-04** `[SUPERSEDED]` Fold-policy measurement (wait curves, in-place fold rate, Δ⁺ reads, Δ⁻ recheck; blocked prototype only if needed) · 3.
- **WS4** Snapshots, `WriteTxn`, commit pipeline, COW column chunks, epoch retirement, TSan/loom · 13–17.
- **WS5** Log (3–4), recovery + replay measurement (2), checkpoint policy/truncation (0.5), crash-injection at every fsync/rename (2–3), fuzzing (1.5) · 9–11.
- **WS6** Relational pipeline (6–8), planner with bound/unbound analysis (4), algebraic operators + bridges (2), reachability operators (2), statistics (2), golden semantics suite (1.5) · 18–20.
- **WS8/WS9** Extended verification, indexes (T-032), CLI, full docs · 8–10.
- **Indicative total v0 → v1: ≈ 51–61 focused weeks**, i.e. v1 ≈ 122–152 from zero. Funded only on v0 evidence.

---

## Q. Open decisions (owner)
- **Q-01** Licence. *Assumed:* keep options open.
- **Q-02** Workload — answered by v0 usage; until then, batched writes are the supported pattern.
- **Q-04** Membership ordinals/weights. *Assumed:* optional `UINT32`.
- **Q-05** Declared vs inferred schema. *Assumed:* inferred + widening + optional declaration.
- **Q-06** v2 language surface.
- **Q-07** Platforms: Linux x86-64/aarch64, macOS arm64; Windows deferred.
- **Q-08** Audience. *Assumed:* analytics users first (Python in v0). Overrule → T-094 leaves v0.

## Risks (v0)
1. **T-015 finds undocumented input mutation** even after MATERIALIZE with the hyper-hash handled → v0 unaffected (single mutator) but the CSR view must copy; v1 gets the per-relation reader mutex. Cost bounded; decision early.
2. **Memory**: hypersparse restored, so per-relation overhead is O(nvec), not O(capacity); the published memory model (T-085) is the deliverable, not a claim.
3. **Packaging** (T-017, S-01): the most likely source of user-facing failures; precedent exists.
4. **Gather dominates simple queries**: expected and reported; the engine's value is k-hop, reachability, co-membership, analytics.
5. **No users for v0**: then v1 is not built; the loss is bounded to v0.
6. **scope creep** (a language before v0 ships).
