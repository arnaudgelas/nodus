# nodus — Plan: an embedded graph/hypergraph database on SuiteSparse:GraphBLAS

> **Superseded plan version.** Task lines carry `[superseded definition; in force: <ID> <status>]`: the status shown is that of the definition currently in force (see `PLAN.md` and `PLAN.v4.md`), audited 2026-10-05. Evidence is in [`PLAN-STATUS.md`](PLAN-STATUS.md). The plan text itself is unchanged.

Status: **draft v2 (2026-09-19)**. v1 is kept at `docs/PLAN.v1.md`. v2 incorporates a
hostile external review; §A records what was accepted, what was rejected, and why.
Input: `guidelines.md` (advisory; corrected in §1).

Principle kept: **Rust is the database; GraphBLAS is the graph-compute ISA.** The
review called this a "category error". It is not — but v1 under-specified where the
boundary runs, and that is fixed here: GraphBLAS executes *set-valued* frontier
algebra over immutable, materialised matrices; Rust owns identity, bindings,
properties, mutation, durability, and every per-row operation.

---

## A. Response to the external review (what changed and what did not)

Legend: **ACCEPT** (design changed), **PARTIAL** (valid concern, different fix),
**REJECT** (claim is wrong or a strawman; evidence given).

| # | Review claim | Verdict | Effect on plan |
|---|---|---|---|
| 1.1 | `GrB_wait(MATERIALIZE)` does not make a matrix safe for concurrent readers (format switches, iterators, error state). | **PARTIAL** | SuiteSparse's own guidance is that objects with no pending work may be read by several user threads; inputs are `const` and format conversion of *inputs* is not something the API promises never to do. We keep T-015 (empirical TSan/ASan test of shared reads), add a `GxB_Context` per reader (D-18'), and add a fallback (per-snapshot `dup` of touched matrices) if T-015 fails. `GxB_Iterator` is a separate object with its own cursor; `GrB_error` is per-object and written on the *output* object. |
| 1.2 | No `GxB_Context`; concurrent readers × `GxB_GLOBAL_NTHREADS` oversubscribes OpenMP. | **ACCEPT** | New T-016: one `GxB_Context` per executing thread with a thread budget from a global semaphore (readers get 1–2 threads by default; analytics can request more). |
| 1.3 | Tokio starvation; fork deadlocks; macOS lacks OpenMP; dual OpenMP runtimes on Linux. | **PARTIAL** | Tokio: documented rule (call from `spawn_blocking`). Fork: that is exactly what S-01 tests — libomp has its own atfork handling and GraphBLAS 10.4 added `GxB_atfork_*`; the spike decides, not the reviewer. macOS: Apple clang needs `libomp` — a build-time requirement we document and detect (T-017); we **reject** "single-threaded by default" because it removes the reason to use GraphBLAS. Dual runtimes: real and known (PyTorch/NumPy history); T-017 defaults to *dynamic* linking against the platform runtime and forbids static libomp in library builds. |
| 1.4 | Tagged edge-ids in `A_R : UINT64` corrupt SSSP/PageRank/BFS-parent; 8× bandwidth; O(table) vertex deletion. | **PARTIAL** | Semiring "corruption" is a usage error the type system prevents: `A_R` is only ever used with structural/positional semirings (PAIR/ANY/FIRSTI/SECONDI — SuiteSparse does not read `Ax` for PAIR multipliers, so the "8× bandwidth" claim is wrong for traversal); weights live in separate typed matrices. BFS parents use *positional* semirings, which are built-in and need no JIT. The **memory** cost (8 B/entry for values) is real: new `RelationKind::Structural` (iso `BOOL`, ~4 B/entry with 32-bit indices) for relations without edge identity, and S-05 measures the alternative of holding *all* binary edges in incidence matrices. Vertex deletion: side table keyed both ways (D-06'). |
| 1.5 | JIT-off falls back to the generic engine for most built-in combinations; PreJIT needs "thousands of TUs". | **REJECT** | With `GRAPHBLAS_COMPACT=OFF`, the library precompiles factory kernels for all built-in types × built-in ops/semirings (that is why `libgraphblas` is large). The generic path is for user-defined types/ops and a few positional/index-op combinations. PreJIT compiles only kernels actually dumped from a JIT cache. Kept: T-018 benchmarks the allow-listed semirings JIT-off vs JIT-on to catch any real cliff. |
| 1.6 | Dimension 2⁴⁰ forfeits 32-bit indices; hypersparse lookup costs; in-place resize races readers. | **ACCEPT** | The 32-bit point is decisive: dimensions must stay < 2³¹ to keep 32-bit indices. D-10' = capacity growth by doubling, applied on the *writer's* copy (matrices are never resized in place while a snapshot references them). S-02 is reduced to measuring growth-step size. |
| 2.1 | Delta-aware reads are "algebraically impossible"; per-commit fold is O(nnz). | **PARTIAL** | The "proof" attacks a subtraction nobody proposed. Facts: insertions compose under every semiring we use (`v×(A∪Δ⁺) = (v×A) ∪ (v×Δ⁺)` for idempotent ⊕); **deletions do not compose** — that part is correct and v1 hand-waved it. D-16' spells out the deletion strategy (column-restricted recheck for idempotent semirings, eager fold otherwise) and adds row-chunked matrices as the option that bounds fold cost by chunk size rather than nnz. Per-commit O(nnz) fold on a large matrix is indeed DOA for OLTP; the plan now says so and no longer lists it as the "simplest" option. |
| 2.2 | Slot reuse breaks snapshot isolation. | **ACCEPT** (already implied, now explicit) | Snapshots own immutable versions of maps/columns/matrices (COW), so the described aliasing cannot happen *if* that invariant holds; but reusing slots while old snapshots exist forces COW on every touched column. D-05' adds epoch-based slot retirement and generation-tagged ids (no hash maps at all — see 2.5). |
| 2.3 | COW chunked columns kill SIMD; inferred schema aborts imports. | **PARTIAL** | Chunks are 2¹⁶ contiguous values; one pointer chase per 65 536 elements is noise. Schema: import aborting on row 5 000 001 is a real usability failure — D-19' adds numeric widening, staged import validation, and an explicit `Any` column type. |
| 2.4 | `GrB_Matrix_build` needs an empty matrix; replay is impossible; serialize doubles memory; OOM aborts. | **PARTIAL** | Replay onto loaded matrices uses batched `setElement` + **one** `wait` per matrix (O(nnz + k log k) *once*), or container unload → append → rebuild. Not "tens of minutes". `GxB_Matrix_serialize` allocates one *compressed* blob per matrix; we serialize matrices one at a time and bound the peak by the largest relation (T-051'). SuiteSparse returns `GrB_OUT_OF_MEMORY` rather than aborting; Rust allocation failure aborts — documented v1 limitation, no query memory budget in v1. |
| 2.5 | Memory: ~10 GB static for 10M V / 100M E; edge id map alone 3.2 GB. | **ACCEPT** (the table is rough but the order of magnitude is right) | Generation-tagged ids eliminate both hash maps (−3.5 GB in the reviewer's table). Structural relations cut topology to ~4 B/edge. Transposes remain the largest optional cost; S-03 decides eager/lazy per relation. A memory model with measured numbers is now a deliverable (T-085'). |
| 3.1 | Materialization (tuples → ids → property gather) dominates and is sized as 1 day. | **ACCEPT** | T-065 (S) is replaced by T-026 (L): a batched gather operator built on container unload (zero-copy index arrays), id = f(slot, gen) without maps, and columnar gathers; benchmarked separately from matrix time. |
| 3.2 | Multi-variable patterns need hash joins, so why GraphBLAS at all? | **PARTIAL** | Bindings are preserved by using a *binding matrix* `F : bindings × V` and `mxm` instead of `vxm` (each row is one partial binding). Triangles/diamonds are masked `mxm`, which is the linear-algebra form of a multiway intersection. Hash joins remain for non-chaining joins — every engine has them. New T-066. |
| 3.3 | "v1 = walks" explodes combinatorially and matches no standard. | **REJECT** on facts, **ACCEPT** on naming | Boolean `⊕=OR` frontier iteration computes *reachability sets*, bounded by \|V\| per hop — nothing explodes; that is the whole point of the algebra. ISO GQL defines path modes `WALK` (default), `TRAIL`, `SIMPLE`, `ACYCLIC`. v1 semantics are renamed "endpoint/reachability semantics (GQL WALK mode, rows deduplicated per endpoint)"; path *enumeration* (rows per trail) is v2 with a hard bound. Parent/shortest-path tracking uses built-in positional semirings, no JIT. |
| 3.4 | Two topologies = two engines; hyper-expansion loses bindings; incidence transposes ignored. | **PARTIAL** | Bindings: same fix as 3.2 (binding matrices). Transposes: correct — S-03 now covers incidence matrices (`vxm` reads rows; `mxv` needs columns). "Two engines": the physical operators are the same (`vxm/mxm/mxv` with masks) over different matrices; the planner has one extra operator, not a second pipeline. S-05 evaluates collapsing binary edges into incidence, which would make it *one* representation. |
| 3.5 | Mask-only interface makes point lookups 1000× slower. | **PARTIAL** (number is invented; concern is right) | A single-entry `GrB_Vector` is sparse; the cost is FFI + dispatch (µs), not a 20 M allocation. Still: D-21' adds a direct row-iteration fast path for small frontiers; masks are the interface for *set* predicates. |
| 3.6 | Cannot be within 2× of LAGraph; tombstoned slots corrupt PageRank; LAGraph must be forked. | **ACCEPT** | Dead slots are isolated vertices and do change PageRank normalisation and component counts. T-072 adds a "live-induced subgraph view" (`GrB_extract` on live slots, cached per snapshot) used by all global analytics; LAGraph is linked, not forked. The 2× target applies to the algorithm on that view; view construction is reported separately. |
| 4.1 | Sizing is fantasy; M0–M4 is 24–36 months solo. | **ACCEPT** | S/M/L replaced with focused-week ranges per task and summed per milestone (§4). Total for v1 ≈ 115–175 focused weeks — the reviewer's order of magnitude is right. Consequence: a **v0** (in-memory library, save/load, no transactions) is defined as the first shippable increment so the two big bets (mutation model, hypergraph value) are tested before the storage engine is built. |
| 4.3 | No one wants a Rust API without Cypher; JSON CLI is unusable; rejecting openCypher/GQL isolates the project. | **PARTIAL** | The JSON CLI is dropped. v1 remains API-first (a language before the engine is how scope dies), but v2 targets a **GQL-flavoured subset** (ISO standard, has path modes, hyperedge patterns are an extension either way) rather than an invented grammar. Python bindings (PyO3) are added as an optional v1.1 deliverable because that is where analytics users are. Audience is an owner question (Q-08), not a reviewer assertion. |
| 5 | "Do not write a custom storage engine; use SQLite/LMDB." | **ACCEPT** (adapted) | Matrices must live in memory regardless, so durability only needs a KV: D-23' backs catalog, columns, id maps, and the *mutation log* with an embedded transactional KV (`redb`, MIT/Apache-2.0; alternatives evaluated in T-050'). One commit domain, no custom WAL, no CRC/torn-write code. Only matrix snapshots use our own files (GraphBLAS blobs). This removes most of WS5. |

Things the review got outright wrong and that should not be re-litigated:
`ANY_PAIR` kernels do not read matrix values; positional semirings are built-in;
`GrB_Vector` with one entry is not a 20 M allocation; GQL has WALK mode; reachability
via OR-frontiers is bounded by \|V\|; `GRAPHBLAS_COMPACT=OFF` precompiles built-in
kernels; SuiteSparse reports OOM instead of aborting.

---

## 0. Facts established by research (2026-09-19)

| Fact | Consequence |
|---|---|
| SuiteSparse:GraphBLAS latest stable is **10.5.1 (2026-09-12)**, Apache-2.0 ("no plans to change this"). LZ4/xxHash/ZSTD are BSD. | Pin ≥ 10.5.1 (10.5.0 resize bug). |
| Published Rust bindings (`suitesparse_graphblas_sys`, `graphblas_sparse_linear_algebra`) are **CC BY-NC 4.0**; `issundb-graphblas-sys` licence unconfirmed. | Own `-sys` crate. |
| GraphBLAS 10.x: 32-bit indices **only when dimensions and nvals fit** (< 2³¹); `GxB_Container` for bulk I/O; `extractElement` no longer forces pending work (10.4); `dup` **carries pending work** (10.3); sparse/hypersparse growth-resize does not wait (10.5); memory arenas, `GxB_atfork_*` (10.4); `GxB_Context` (since 8.x) for per-user-thread settings. | Dimensions < 2³¹; contexts per thread; never rely on `dup` to flush. |
| JIT: run-time C compiler, cache in `~/.SuiteSparse`, per-process cache. Built-in kernels precompiled unless `GRAPHBLAS_COMPACT`. | JIT off; built-in types/ops only; allow-list benchmarked (T-018). |
| OpenMP mandatory for performance; Apple clang needs `libomp`; mixing `libgomp`/`libomp` in one process is unsafe. | T-017 packaging policy. |
| Single-element inserts → unsorted pending list; deletions → zombies; `wait` = sort + merge, worst case O(nnz + k log k). | Fold policy is the central open engineering question (S-04). |
| LAGraph (BSD-2): BFS, CC, PageRank, TC, SSSP, betweenness, … | Oracle + linked dependency; needs live-induced views (T-072). |
| ISO GQL path modes: WALK (default), TRAIL, SIMPLE, ACYCLIC. | v1 = WALK/reachability semantics; enumeration v2. |
| `redb` is an embedded, MVCC, single-writer, MIT/Apache-2.0 KV in pure Rust. | Durability substrate (D-23'). |

Full URLs in `docs/PLAN.v1.md` §0.

---

## 1. Corrections to `guidelines.md` (unchanged from v1, condensed)

1. Boolean adjacency loses edge identity → edge-id matrices or incidence (D-06').
2. No transposes → S-03 (now including incidence matrices).
3. "Apply delta at commit" ignores pending-tuple cost and reader safety → D-15/D-16'.
4. No dimension policy → D-10'.
5. Hypergraph formulas muddled → D-11/D-13 with roles.
6. MVP query is not a "small language" → v1 API-first, v2 GQL subset.
7. Disk-paged properties are the wrong v1 → memory-resident + KV durability.
8. Columns need validity bitmaps, tombstones, schema rules → D-19'.
9. Labels are vectors, not diagonal matrices (D-09).
10. Thread safety and JIT unaddressed → T-015/T-016/T-018.
11. Version 10.5.1.

---

## 2. Decisions of record

Primes (D-xx') mark decisions changed in v2.

### 2.1 Licensing and dependencies
- **D-02** nodus licence deferred (Q-01); everything stays compatible with proprietary, Apache-2.0, or dual licensing. DCO before any public contribution.
- **D-03'** OpenMP runtime: dynamic link to the platform runtime (`libomp` on macOS/clang, `libgomp` on gcc/Linux) in **library** builds; static `libomp` permitted only in the standalone CLI binary. Never ship two runtimes.
- **D-04'** GraphBLAS vendored as a pinned submodule, built by `build.rs` (CMake, `GRAPHBLAS_USE_JIT=OFF`, `GRAPHBLAS_COMPACT=OFF`, OpenMP required). Missing OpenMP is a **build error with instructions**, not a silent single-threaded fallback; feature `no-openmp` exists for CI/debug only. Feature `system` links a system libgraphblas.

### 2.2 Scope
- **v0** (first shippable): in-memory embedded library; property graph + hypergraph; save/load whole-database snapshots; analytics; single-threaded API (one `&mut Database`). No transactions, no WAL, no concurrency. Purpose: prove the kernel and the hypergraph value with real users/datasets before building a storage engine.
- **v1**: + snapshot-isolated readers / single writer, durable commits via KV-backed mutation log, crash safety, query IR + planner, Rust API, CLI.
- **v1.1** (optional): Python bindings; PreJIT kernels.
- **v2**: GQL-flavoured query language with hyperedge patterns; path enumeration.
- **Out of scope (all versions listed)**: server/network, replication, multi-writer, disk paging, full-text/vector search, GPU, user-defined GraphBLAS types.

### 2.3 Identity and topology
- **D-05'** `VertexId = (generation: u24) << 40 | slot: u40`. `slot` is the matrix index; `generation` is bumped when a slot is reused. `slot → generation` is a `Vec<u32>`; `id → slot` is a shift and a generation check. **No hash maps.** Same scheme for `EdgeId` (slot = incidence column / edge-property row). Slots are **retired, not freed**: a freed slot carries the commit epoch of its deletion and is reusable only when the oldest live snapshot is newer (epoch-based reclamation). Ids are therefore stable for the life of the database; compaction (renumbering) is an explicit offline rebuild that invalidates ids, documented as such. (This deliberately relaxes the guidelines' "never derive ids from slots": the generation makes a reused slot a *different* id.)
- **D-06'** Relation kinds:
  - `Structural`: `A_R : BOOL`, iso (values cost nothing), no edge ids, no edge properties, no multi-edges. For analytical datasets. ~4 B/edge + indices.
  - `Identified`: `A_R : UINT64` holding the `EdgeId` for a unique (s,t); tag bit 63 marks a multi-edge whose ids live in `MultiEdges: BTreeMap<(R,s,t), SmallVec<EdgeId>>` plus a reverse `BTreeSet<(R,t,s)>` so vertex deletion is O(log n + k) on both sides.
  - Type rule: `A_R` is only exposed through structural/positional semirings; value semirings require a typed weight matrix `W_{R,prop}` materialised from an edge column (cached per snapshot). Enforced by the Rust API of `RelationMatrix`.
  - S-05 evaluates the alternative "all binary edges are 2-role hyperedges in incidence matrices" (multi-edges free, one representation, adjacency derived); if it wins on the gather benchmark, `Identified` is re-implemented on top of it.
- **D-08'** Transposes (adjacency **and** incidence): default lazy — materialised on first use, cached in the snapshot, rebuilt at fold. S-03 measures eager vs lazy vs none per relation with real inbound-traversal mixes.
- **D-09** One `GrB_Vector<BOOL>` per label; `alive` vector.
- **D-10'** Dimension = capacity, < 2³¹, grown by doubling on the writer's copy (a snapshot's matrices are never resized in place). Growth is a rare stop-the-world fold of all relations. S-02 measures growth factor and hypersparse behaviour below capacity.

### 2.4 Hypergraph model (unchanged)
- **D-11** Hyperedge type `T` declares roles `r₁..r_k`; one incidence matrix `H_{T,r} : V × E_T` per (type, role); type `BOOL` iso or `UINT32` ordinal (Q-04).
- **D-12** One `EdgeId` space for binary and hyperedges.
- **D-13** Operators: `incident(v,T,r) = vxm(v, H_{T,r})`; `members(e,T,r) = mxv(H_{T,r}, e)`; `hyper_expand = mxv(H_{T,to}, vxm(v, H_{T,from}))`; co-membership `H Hᵀ`, line graph `Hᵀ H` (masked `mxm`). Binding-preserving forms use binding matrices (D-28').

### 2.5 Concurrency and transactions
- **D-14** Single writer, many readers; readers hold `Arc<Snapshot>`; commit = publish new snapshot by pointer swap. A snapshot's objects are immutable and materialised (D-17).
- **D-15** Per relation: `Base` (immutable, no pending work) + writer-side `Δ⁺`, `Δ⁻` (small GraphBLAS matrices or sorted Rust sets).
- **D-16'** Fold policy (decided by S-04 with numbers; hypothesis stated):
  - Insertions compose for every semiring we use in traversal (`⊕` idempotent): `v×(Base∪Δ⁺) = (v×Base) ∪ (v×Δ⁺)`. Readers may consume unfolded `Δ⁺`.
  - Deletions do **not** compose. Strategy: `R₁ = v×Base`, `R₂ = v×Δ⁻`; entries in `R₁∖R₂` are final; for the (usually few) columns in `R₂`, recompute exactly on `Base[:, cols] ⊙ ¬Δ⁻` (`GrB_extract` + masked `eWiseMult`), cost proportional to the touched columns. Non-idempotent semirings (analytics) always run on a folded `Base`.
  - Fold trigger: `|Δ| > θ_R` or a deletion-heavy read; folding produces a *new* `Base` (old one stays alive for older snapshots), cost O(nnz(Base) + k log k).
  - Option (d) **row-chunked relations** (`Base` split into fixed row ranges, each its own `GrB_Matrix`): fold cost becomes O(nnz(chunk)); `vxm` runs per chunk and concatenates. Adds planner complexity; measured in S-04.
  - Per-commit full fold is retained in the spike **only as the baseline to beat**; it is not a candidate for OLTP workloads.
- **D-17** `GrB_wait(MATERIALIZE)` on every object before it enters a snapshot; debug assertion that snapshot objects have no pending work.
- **D-18'** Every thread that calls GraphBLAS engages its own `GxB_Context` with a thread count drawn from a global budget (`total = cores`, reader default 1–2, analytics may request up to the budget). Rayon is used only for Rust-side work. Callers on async runtimes must use their blocking pool (documented).

### 2.6 Properties
- **D-19'** Column store, slot-aligned, `Column { values, valid: Bitmap }`, one column per (label-or-type, property). Types inferred on first write; **numeric widening** (`I64 → F64`) is allowed; other conflicts are errors *at staging time*: bulk import validates the whole batch before committing anything. An explicit `Any` (tagged-union) column type is available for dirty data. Optional declared schema (Q-05).
- **D-20** Value types v1: `Null, Bool, I64, F64, String (interned u32), Bytes, Timestamp`. Lists/maps v2.
- **D-21'** Set predicates → `GrB_Vector<BOOL>` masks. Frontiers of ≤ `k_small` slots (default 8) bypass GraphBLAS and iterate CSR rows directly via `GxB_Iterator`/container views.
- **D-22** Hash index per (label, property); optional ordered index; rebuilt on open unless measured to be too slow.

### 2.7 Durability
- **D-23'** One durability domain: an embedded transactional KV (`redb`; T-050' also evaluates `fjall` and LMDB via `heed`) stores catalog, columns (chunked), id/generation vectors, and the **mutation log** (topology mutations since the last matrix checkpoint). A commit is one KV transaction. Matrix checkpoints are GraphBLAS serialized blobs in `snap/NNNN/` referenced from the KV; a checkpoint is atomic by construction (blob written + fsynced before the KV record that references it).
- **D-24'** Mutation log records are logical (`AddEdge{id,R,s,t}` …) and idempotent on replay; the log is truncated after a checkpoint.
- **D-25** Checkpoints are reproducible from log + previous checkpoint; a GraphBLAS blob-format change must never lose data (log is the source of truth until checkpointed under the new version).
- **D-26'** Recovery: open KV → load checkpoint blobs → replay mutation log with batched `setElement` + one `wait` per matrix (or container append/rebuild if faster, T-052) → rebuild indexes → invariant check.

### 2.8 Query layer
- **D-27** v1: typed Rust query builder over a logical IR; no text syntax.
- **D-28'** Physical operators are semiring-parametrised and come in two shapes: **set frontier** (`GrB_Vector`, no bindings retained) and **binding frontier** (`F : bindings × V` matrix, `mxm`, rows are partial bindings). The planner uses set frontiers until a variable must be returned or joined, then switches. Masked `mxm` covers cyclic patterns (triangle-style multiway intersections). Hash join for non-chaining joins.
- **D-29'** Variable-length patterns v1 = **reachability semantics** (GQL WALK mode, rows deduplicated by endpoint, bounded by `max` hops); shortest paths via positional-semiring parents. Path enumeration (TRAIL/SIMPLE) is v2 with mandatory bounds.
- **D-31 (new)** v2 language: a documented **subset of ISO GQL** syntax (no compatibility claim) plus a hyperedge pattern extension. openCypher is not targeted.

### Open decisions (owner)
- **Q-01** Licence. *Assumed:* keep all options open.
- **Q-02** Workload: OLTP-ish or analytical? *Assumed:* analytical with batched writes. If OLTP: S-04 (incl. row-chunking) moves to the front of M2 and v0 gets no transactions at all until it is resolved.
- **Q-03** Now spike S-05 (incidence for all binary edges).
- **Q-04** Membership ordinals/weights? *Assumed:* optional `UINT32`.
- **Q-05** Declared vs inferred schema. *Assumed:* inferred + widening + optional declaration.
- **Q-06** v2 language surface (GQL subset + hyperedges).
- **Q-07** Platforms: Linux x86-64/aarch64, macOS arm64. Windows deferred.
- **Q-08 (new)** Primary audience for v0/v1: Rust application developers (embedded), or analytics users (Python)? Decides whether T-094 (PyO3) is in v1 or v1.1.

---

## 3. Workstreams and tasks

Fields: **id · title · effort in focused weeks (range) · depends on · acceptance**.
Efforts assume one experienced systems engineer working on nothing else; multiply by
1.3–1.5 for integration and review overhead. Spikes end in a decision record in
`docs/decisions/`.

### WS0 — Repository and policy (≈ 7–9 w)
- **T-001** `[superseded definition; in force: T-001 DONE]` Workspace skeleton (`graphblas-sys, graphblas, nodus-core, nodus-store, nodus-txn, nodus-query, nodus-algo, nodus, nodus-cli`) · 0.5 · — · builds.
- **T-002** `[superseded definition; in force: T-002 EXTERNAL]` `cargo-deny` + `cargo-about`, CI gate · 0.5 · T-001 · NC crate in a test branch fails CI.
- **T-003** `[superseded definition; in force: T-003 EXTERNAL]` CI matrix (Linux gcc/clang x86-64, Linux aarch64, macOS arm64), sanitizers, Miri for pure-Rust crates · 2 · T-010.
- **T-005** `[superseded definition; in force: T-005 PARTIAL]` Benchmark harness + dataset fetcher (SNAP, LDBC Graphalytics, MatrixMarket, HIF hypergraphs) · 2 · T-025.

### WS1 — GraphBLAS FFI (≈ 14–18 w)
- **T-010** `[superseded definition; in force: T-010 PARTIAL]` `graphblas-sys`: submodule @ v10.5.1, CMake in `build.rs`, bindgen allow-list, `system` feature · 2 · T-001 · init/finalize round-trip on all CI targets.
- **T-011** `[superseded definition; in force: T-011 DONE]` Committed bindings + regeneration diff check · 0.5 · T-010.
- **T-012** `[superseded definition; in force: T-012 PARTIAL]` Safe core: `Context` (init once, JIT off, error → `Result`), type markers, `Matrix<T>`/`Vector<T>`/`Scalar<T>` with `Drop`, `Send` not `Sync` · 2 · T-010 · ASan/valgrind leak-free.
- **T-013** `[superseded definition; in force: T-013 PARTIAL]` Ops surface (descriptors, built-in ops/monoids/semirings incl. positional, `mxm/mxv/vxm`, eWise, apply, select, reduce, assign/extract, transpose, element ops, build, extractTuples, resize, wait, dup, clear) · 3–5 · T-012 · per-op tests vs hand-computed results.
- **T-014** `[superseded definition; in force: T-014 PARTIAL]` Bulk I/O: `GxB_Container` load/unload (32/64-bit), serialize/deserialize, iterators · 2 · T-012 · round-trip proptest.
- **T-015** `[superseded definition; in force: T-015 DONE]` Shared-read contract test: N threads reading one materialised matrix under TSan/ASan (all ops we use, incl. iterators and `extract`); documented failure mode if reads mutate · 1 · T-013 · **gate for D-14**; fallback = per-snapshot `dup`.
- **T-016 `[superseded definition; in force: T-016 PARTIAL]` (new)** `GxB_Context` wrapper: per-thread engage/disengage, thread budget semaphore, nthreads/chunk settings · 1 · T-012 · oversubscription test: 8 readers on 16 cores never exceed 16 OpenMP threads total.
- **T-017 `[superseded definition; in force: T-017 PARTIAL]` (new)** Packaging policy: detect OpenMP at build time with actionable errors; dynamic runtime linking; document macOS (`libomp`) and Linux (gcc vs clang) paths; CLI static build; verify no dual-runtime symbols in a test host that also loads NumPy · 1–2 · T-010.
- **T-018 `[superseded definition; in force: T-018 PARTIAL]` (new)** JIT-off cliff audit: benchmark every semiring/op in the planner allow-list JIT-off vs JIT-on; any > 2× gap gets a PreJIT kernel or is removed from the allow-list · 1 · T-013, T-005.
- **S-01** `[superseded definition; in force: S-01 PARTIAL]` Fork/exec and multi-process behaviour (JIT off, `GxB_atfork_*`, child calling GraphBLAS after fork under libomp and libgomp) · 0.5 · T-012 · decision record; if unsafe, document "no fork after init".

### WS2 — In-memory kernel (≈ 18–24 w)
- **T-020'** `[superseded definition; in force: T-020 DONE]` Generation-tagged ids, slot allocator with epoch retirement queue, `Vec<u32>` generations; proptest (stale id never resolves) · 1 · T-001.
- **S-02'** `[superseded definition; in force: S-02 DONE]` Dimension/growth: doubling capacity from 2¹⁶; measure `resize` cost, hypersparse vs sparse transitions, 32-bit index retention · 1 · T-013, T-005.
- **S-03'** `[superseded definition; in force: S-03 DONE]` Transposes for adjacency **and** incidence: eager / lazy / none under inbound-heavy and delete-heavy mixes · 1–2 · S-02'.
- **S-05 `[superseded definition; in force: S-05 DONE]` (new)** Binary edges as 2-role incidence: memory, traversal, and **gather** (edge property materialisation) vs `Identified` adjacency + side table · 2 · T-023, T-026 · decision record; may replace D-06' `Identified`.
- **T-021'** `[superseded definition; in force: T-021 DONE]` `Relation` (`Structural` and `Identified` kinds), multi-edge side tables (both orders), neighbours/degree/edge lookup · 3 · T-020', S-02', S-03' · oracle differential tests, 50 seeds.
- **T-022** `[superseded definition; in force: T-022 PARTIAL]` Vertex delete across relations/incidences with configurable hyperedge cascade · 1 · T-021', T-023.
- **T-023** `[superseded definition; in force: T-023 DONE]` `HyperRelation` (roles), CRUD, membership queries · 3 · T-020', S-02' · oracle tests.
- **T-024** `[superseded definition; in force: T-024 PARTIAL]` Traversal primitives (set-frontier `vxm/mxv`, masked BFS, k-hop, `mxm` chains) with semiring parameter and the type rule of D-06' · 2 · T-021', T-023 · equals oracle; BFS levels equal LAGraph.
- **T-025** `[superseded definition; in force: T-025 DONE]` Batch build path (COO → build / container) for import and replay · 1 · T-021', T-023, T-014.
- **T-026 `[superseded definition; in force: T-026 PARTIAL]` (new, replaces T-065)** Materialisation/gather operator: container unload of result pattern (zero-copy indices) → ids by shift → batched column gathers (vertex and edge properties, multi-edge expansion) → typed row batches · 3 · T-021', T-030 · benchmark: rows/s for 1-hop with 3 properties; reported separately from matrix time.
- **T-027 `[superseded definition; in force: T-027 DONE]` (new)** Small-frontier fast path (D-21'): direct row iteration for ≤ k slots; crossover measured · 1 · T-024.

### WS3 — Properties (≈ 7–9 w)
- **T-030** `[superseded definition; in force: T-030 PARTIAL]` `Value`, interner, chunked (2¹⁶) typed columns with validity bitmaps; vertex/edge families · 2 · T-020'.
- **T-031** `[superseded definition; in force: T-031 PARTIAL]` Predicate → mask, vectorised · 2 · T-030, T-013.
- **T-032** `[superseded definition; in force: T-032 NOT STARTED]` Hash / ordered indexes · 2 · T-030.
- **T-033'** `[superseded definition; in force: T-033 PARTIAL]` Catalog + schema rules (widening, `Any`, optional declarations, staged import validation) · 1–2 · T-030.

### WS4 — Transactions (≈ 12–16 w; **first in M2 if Q-02 = OLTP**)
- **S-04'** `[superseded definition; in force: S-04 SUPERSEDED]` Fold policy: implement (b) threshold fold + Δ⁺ composition + Δ⁻ column recheck, and (d) row-chunked relations; baseline (a) per-commit fold. Workloads: 10⁶ and 10⁸ base edges; 10⁵ commits of 1–10 mutations (10 % deletions) interleaved with BFS and 2-hop reads; report commit p50/p99, read slowdown vs folded, memory · 3 · T-021', T-024 · decision record.
- **T-040** `[superseded definition; in force: T-040 DONE]` `Snapshot` (immutable matrices, columns, generations), `read()` / `write()` · 2 · T-021', T-023, T-030 · TSan-clean readers vs writer.
- **T-041** `[superseded definition; in force: T-041 DONE]` `WriteTxn`: mutation buffer, read-your-writes over `Base ⊕ Δ`, constraints, commit/rollback · 3 · T-040, S-04'.
- **T-042'** `[superseded definition; in force: T-042 DONE]` Commit pipeline: KV transaction (log + columns + generations) → fold per policy → publish snapshot; failure leaves the old snapshot intact · 2 · T-041, T-050'.
- **T-043** `[superseded definition; in force: T-043 NOT STARTED]` COW chunk versioning for columns · 2 · T-040 · 1 000 commits do not multiply column memory.
- **T-044 `[superseded definition; in force: T-044 PARTIAL]` (new)** Epoch-based slot reclamation: snapshot registry, oldest-live-epoch, retire queue drain · 1 · T-040, T-020' · proptest: no slot reused while an older snapshot is alive.

### WS5 — Durability (≈ 6–8 w, down from v1)
- **T-050'** `[superseded definition; in force: T-050 DONE]` KV evaluation and integration (`redb` default; `fjall`, `heed`/LMDB compared on commit latency, size, licence) · 2 · T-030.
- **T-051'** `[superseded definition; in force: T-051 PARTIAL]` Checkpoint writer: serialize relations one at a time from a read snapshot, fsync blob, then KV reference; peak memory bounded by the largest relation · 2 · T-040, T-014.
- **T-052'** `[superseded definition; in force: T-052 PARTIAL]` Recovery: KV open → blobs → batched replay (one `wait` per matrix) → indexes → invariants; 10⁷-edge recovery timed · 2 · T-050', T-051', T-025.
- **T-053** `[superseded definition; in force: T-053 DONE]` Checkpoint policy, log truncation, format-version fields · 0.5 · T-052'.
- **T-054** `[superseded definition; in force: T-054 PARTIAL]` `docs/format.md` · 1 · T-053.

### WS6 — Query IR, planner, executor (≈ 16–22 w)
- **T-060** `[superseded definition; in force: T-060 DONE]` Logical IR + typed builder + validation · 2 · T-033'.
- **T-061'** `[superseded definition; in force: T-061 PARTIAL]` Physical operators: label scan, index lookup, mask filter, set-frontier expand/hyper-expand, mask, reduce, gather (T-026), hash join, project, limit, aggregate · 4–5 · T-024, T-031, T-040.
- **T-062** `[superseded definition; in force: T-062 PARTIAL]` Rule-based lowering: filter pushdown, start-side selection, set- vs binding-frontier choice, transpose use, semiring choice · 3–4 · T-060, T-061'.
- **T-063'** `[superseded definition; in force: T-063 PARTIAL]` Variable-length reachability (`*min..max`, type alternation via cached structural unions, WALK semantics) · 2 · T-061'.
- **T-064** `[superseded definition; in force: T-064 PARTIAL]` Statistics at commit; planner uses them · 2 · T-062.
- **T-066 `[superseded definition; in force: T-066 PARTIAL]` (new)** Binding-frontier operators (`F : bindings × V`, `mxm`, masked `mxm` for cyclic patterns, row-explosion guard) · 2 · T-061'.
- **T-067 `[superseded definition; in force: T-067 PARTIAL]` (new)** Shortest-path operators via positional semirings (parents, single path reconstruction) · 1 · T-024.

### WS7 — Algorithms (≈ 6–8 w)
- **T-070'** `[superseded definition; in force: T-070 PARTIAL]` BFS, SSSP (on weight matrices), CC, PageRank, TC, degree stats via LAGraph on live-induced views, plus native equivalents where LAGraph's interface does not fit · 3–4 · T-024, T-072 · ε-equal to LAGraph on ≥ 5 graphs; within 2× runtime on the same view.
- **T-071** `[superseded definition; in force: T-071 DONE]` Hypergraph analytics (hyperdegree, s-components via `H Hᵀ`, clustering coefficient) · 2 · T-023.
- **T-072 `[superseded definition; in force: T-072 PARTIAL]` (new)** Live-induced subgraph view: `GrB_extract` on live slots, structural `BOOL` copy, cached per snapshot, result remap · 1 · T-021'.

### WS8 — Verification & validation (≈ 13–17 w)
- **T-080** `[superseded definition; in force: T-080 DONE]` Oracle differential testing framework (naive reference graph; same proptest op sequences) · 2 · T-021'.
- **T-081'** `[superseded definition; in force: T-081 PARTIAL]` Crash injection: fail points at blob write/fsync, KV commit, checkpoint reference; reopen and compare with oracle · 2–3 · T-042', T-052'.
- **T-082** `[superseded definition; in force: T-082 DONE]` Invariant checker (`Database::check()`; incl. no pending work in snapshot objects, generation consistency, multi-edge tables ↔ matrices) · 1.5 · T-021', T-023, T-030.
- **T-083** `[superseded definition; in force: T-083 DONE]` Fuzzing: mutation-log decoder, checkpoint loader, mutated GraphBLAS blobs must error not crash · 1.5 · T-051'.
- **T-084** `[superseded definition; in force: T-084 PARTIAL]` Concurrency: TSan + `loom` on snapshot swap, epoch registry, context budget · 1.5 · T-040, T-044.
- **T-085'** `[superseded definition; in force: T-085 PARTIAL]` Benchmarks as regression gates **and a published memory model**: measured B/vertex and B/edge per relation kind, with/without transposes, at 10⁶/10⁷/10⁸ edges; commit latency; recovery time · 2 · T-070', T-042', T-052'.
- **T-086** `[superseded definition; in force: T-086 PARTIAL]` Validation datasets: LDBC SNB SF0.1–1; a real hypergraph (DBLP co-authorship via HIF); 20 golden queries · 2 · T-025, T-061'.
- **T-087** `[superseded definition; in force: T-087 PARTIAL]` `unsafe` audit, ASan/Miri, `cargo geiger` · 1 · T-013, T-040.

### WS9 — API, CLI, bindings, docs (≈ 7–9 w)
- **T-090** `[superseded definition; in force: T-090 DONE]` `nodus` facade (no GraphBLAS types in the public API; checked by a compile test) · 2 · T-041, T-061', T-070'.
- **T-091** `[superseded definition; in force: T-091 PARTIAL]` Import/export (CSV, Parquet, MatrixMarket, HIF) with staged validation · 2 · T-025, T-090.
- **T-092'** `[superseded definition; in force: T-092 NOT STARTED]` CLI: `create, import, export, stats, check, bench`. **No JSON query DSL.** `query` arrives with the v2 language. · 1 · T-090.
- **T-093** `[superseded definition; in force: T-093 DONE]` Docs: architecture, data model, transaction guarantees, format, memory model, API guide · 2 · T-090.
- **T-094 `[superseded definition; in force: T-094 PARTIAL]` (new, v1.1 or v1 per Q-08)** Python bindings (PyO3/maturin): open, CRUD, query builder, algorithms, NumPy/SciPy sparse export of relation matrices · 3 · T-090.

### v2 (not scheduled)
- **T-100** `[superseded definition; in force: T-100 PARTIAL]` GQL-subset grammar + hyperedge extension spec; **T-101** parser; **T-102** AST → IR; **T-103** guidelines' acceptance queries pass; **T-104** grammar fuzzing; **T-105** path enumeration (TRAIL/SIMPLE, bounded).

---

## 4. Milestones, effort, dependency graph

| Milestone | Contents | Focused weeks (sum of ranges) | Exit criteria |
|---|---|---|---|
| **M0 Foundation** | WS0 (T-001–T-004, T-006), WS1 | 20–27 | FFI on all CI targets; T-015 shared-read gate passed or fallback chosen; context budget works; packaging policy verified; JIT-off audit clean; licence gate live. |
| **M1 Kernel** | S-02', S-03', S-05, T-020'–T-027, T-030, T-080, T-082, T-005 | 24–31 | Oracle tests green (50 seeds); BFS = LAGraph; gather benchmark published; three decision records. |
| **v0 release** | M0 + M1 + T-051' (save) + T-052' (load, no log) + T-070'/T-072 + T-093 (subset) [+ T-094 if Q-08 = Python] | **≈ 50–65 total** | Usable embedded analytical library: load a dataset, mutate single-threaded, save/load, run analytics and hypergraph queries via the builder. Decision point: continue to the storage engine or not. |
| **M2 Properties + Txn** | T-031–T-033', S-04', T-040–T-044, T-084 | 19–25 | Readers/writer TSan-clean; fold policy chosen with numbers; slot reclamation proven. |
| **M3 Durable** | T-050'–T-054, T-081', T-083 | 10–13 | Crash-injection matrix green; recovery timed; format documented. |
| **M4 Query + analytics + API** | WS6, T-071, T-085', T-086, T-087, T-090–T-093 | 27–36 | Golden queries; memory model published; no GraphBLAS leak; CLI `check` on validation sets. **= v1.** |
| **M5 Language** | T-100–T-105 | 12–18 | Guidelines' acceptance queries lower to GraphBLAS ops. |

**Total to v1: ≈ 115–175 focused weeks** (≈ 2.5–3.5 person-years with overhead;
≈ 12–18 calendar months for a team of three). v0 is the only near-term commitment;
everything after it is contingent on what v0 teaches (Q-02 especially).

Critical path: T-010 → T-012 → T-013 → T-015 (gate) → T-021' → T-026 → S-05 → v0;
then S-04' → T-041 → T-042' → T-081'. The gates most likely to change the design are
**T-015** (shared reads), **S-04'** (fold policy), and **S-05** (incidence-only edges).

```mermaid
graph LR
  T001-->T010-->T012-->T013-->T015
  T012-->T016
  T010-->T017
  T013-->T018
  T013-->T014
  T001-->T020
  T013-->S02-->S03
  T020-->T021
  S02-->T021
  S03-->T021
  T020-->T023
  T021-->T024
  T023-->T024
  T021-->T026
  T030-->T026
  T023-->S05
  T026-->S05
  T021-->S04
  T024-->S04
  T021-->T040
  T030-->T040
  T040-->T041
  S04-->T041
  T041-->T042
  T050-->T042
  T040-->T044
  T040-->T051
  T014-->T051
  T050-->T052
  T051-->T052
  T033-->T060
  T024-->T061
  T031-->T061
  T040-->T061
  T026-->T061
  T060-->T062
  T061-->T062
  T061-->T066
  T021-->T072-->T070
  T042-->T081
  T052-->T081
  T041-->T090
  T061-->T090
  T070-->T090
```

---

## 5. Risks (ranked)

1. **Shared-read safety of materialised objects is not a documented guarantee** (T-015 gate). Fallback: per-snapshot `dup` of touched matrices (memory) or per-relation read locks (latency).
2. **Deletion-heavy small transactions** (S-04'). Fallback: row-chunked relations; if still inadequate, v1 documents batched-write workloads only and Q-02 is revisited.
3. **Memory**: ≈ 10 GB static at 10M V / 100M E with identified edges and transposes is plausible; structural relations and lazy transposes are the levers; the memory model (T-085') must be published, not guessed.
4. **OpenMP packaging** (T-017): the single most likely source of user-facing build failures; mitigated by detection, docs, and prebuilt CLI binaries.
5. **Gather dominates query time** (T-026): expected, measured, and optimised as a first-class operator; if it still dominates > 80 %, the planner must push property filters *before* expansion more aggressively (T-062) and cache structural unions.
7. **Effort**: v1 is multi-person-year; v0 exists so that a wrong bet costs a quarter, not a year.
8. **Scope creep toward a full language** before v0 ships.

---

## 6. What would change this plan

- **Q-02 = OLTP**: S-04' first in M2; row-chunking likely mandatory; v0 excludes transactions entirely.
- **S-05 `[superseded definition; in force: S-05 DONE]` wins**: `Identified` relations become derived views over incidence matrices; multi-edge side tables are deleted; D-06' rewritten.
- **T-015 `[superseded definition; in force: T-015 DONE]` fails**: snapshots `dup` touched matrices per commit; memory model and fold policy re-measured.
- **Q-08 = Python**: T-094 moves into v0.
