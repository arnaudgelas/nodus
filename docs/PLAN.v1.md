# nodus — Plan: an embedded graph/hypergraph database on SuiteSparse:GraphBLAS

> **Superseded plan version.** Task lines carry `[superseded definition; in force: <ID> <status>]`: the status shown is that of the definition currently in force (see `PLAN.md` and `PLAN.v4.md`), audited 2026-10-05. Evidence is in [`PLAN-STATUS.md`](PLAN-STATUS.md). The plan text itself is unchanged.

Status: draft v1 (2026-09-19). Input: `guidelines.md`. This document is the
plan of record; `guidelines.md` is advisory and is corrected below where it is
wrong or under-specified.

Principle kept from the guidelines: **Rust is the database; GraphBLAS is the
graph-compute ISA.** Everything else in the guidelines is challenged on merit.

---

## 0. Facts established by research (2026-09-19)

| Fact | Consequence |
|---|---|
| SuiteSparse:GraphBLAS latest stable is **10.5.1 (2026-09-12)**, Apache-2.0, "no plans to change this". LZ4/xxHash/ZSTD are BSD. | Pin ≥ 10.5.1 (10.5.0 has a resize bug, fixed in 10.5.1). License-clean. |
| Both published Rust bindings (`suitesparse_graphblas_sys`, `graphblas_sparse_linear_algebra`) are **CC BY-NC 4.0**. `issundb-graphblas-sys` exists (bindgen, vendored source) but its license was not confirmed. | **Write our own `-sys` crate.** Nothing NC or unverified in the dependency tree. |
| GraphBLAS 10.x: 32-bit indices used automatically when possible; `GxB_Container` replaces pack/unpack; `GrB_Matrix_extractElement` no longer forces pending work (10.4); `GrB_*_dup` now **carries pending work** (10.3, behaviour change); resize on sparse/hypersparse growth no longer waits (10.5); memory arenas / pluggable allocators (10.4); `GxB_atfork_*` (10.4). | Container-based bulk load/unload is the import/export path; never rely on `dup` to "flush". |
| JIT: kernels compiled **at run time with the same C compiler used to build GraphBLAS**, cached in `~/.SuiteSparse`; multiple processes need distinct JIT caches (10.1.1). Built-in types/ops have precompiled kernels unless `GRAPHBLAS_COMPACT`. | An embedded DB cannot assume a C compiler on the user's machine. **Restrict v1 to built-in types/semirings, JIT off by default (`GxB_JIT_CONTROL = off`)**, optional PreJIT later. |
| OpenMP is mandatory for performance. No documented guarantee for concurrent *reads* of one object; GraphBLAS mutates objects lazily (pending tuples, zombies, format switches, hyper↔sparse) — even "read" calls like `nvals` may finalize pending work. | Readers may only touch objects with **no pending work** and must not race a writer. This shapes the transaction design (§2.5). |
| Single-element inserts go to an unsorted pending list; `GrB_wait` merges in O(nnz + k log k). Deletions are zombies until wait. | Naive "apply delta to matrix at every commit, then wait" → repeated O(nnz) merges under small transactions. Needs a delta layer or batching (spike S-04). |
| LAGraph (BSD-2) provides reference algorithms (BFS, CC, PageRank, triangle count, SSSP, betweenness, …) and a test harness; requires GraphBLAS ≥ 9. | Use as **correctness/perf oracle**, and optionally link it (BSD is fine). |
| Competing embedded Rust graph DBs exist (e.g. Grafeo, pure Rust, LPG+RDF). None are GraphBLAS/hypergraph-based. HyperGraphDB (Java, BerkeleyDB-backed) is the only mature hypergraph DB; it uses incidence indices, not matrices. | Hypergraph-native + linear-algebra execution is the actual differentiator. Make it central, not an add-on. |

Sources:
- https://github.com/DrTimothyAldenDavis/GraphBLAS (README, Doc/ChangeLog, stable)
- https://github.com/DrTimothyAldenDavis/SuiteSparse/releases/tag/v7.14.1
- https://lib.rs/crates/suitesparse_graphblas_sys , https://crates.io/crates/graphblas_sparse_linear_algebra
- https://docs.rs/issundb-graphblas-sys/latest/issundb_graphblas_sys/
- https://github.com/GraphBLAS/LAGraph , https://lagraph.readthedocs.io/
- https://arxiv.org/html/2502.13862v1 (pending tuples / zombies cost model)
- https://hypergraphdb.org/docs/hypergraphdb.pdf
- https://github.com/GrafeoDB/grafeo

---

## 1. Challenges to `guidelines.md`

These are not nitpicks; each one changes the design.

1. **Boolean adjacency matrices lose edge identity.** `A_FOLLOWS[s,t] = true` cannot answer "which edge?", cannot hold edge properties, and cannot represent two FOLLOWS edges between the same pair (multigraph). Any property-graph API (`create_edge` returning an `EdgeId`, edge properties, `WHERE r.since > 2020`) needs the edge id reachable from the matrix. Fix: §2.3.
2. **No transposes.** Inbound traversal (`<-[:FOLLOWS]-`) and vertex deletion (clear column *and* row) on a CSR matrix are O(nnz) without a maintained transpose. Either maintain `Aᵀ` per relation (2× memory, 2× write cost) or accept O(nnz) inbound. This is a measured decision (S-03), not a default.
3. **"Apply topology delta to matrices at commit" is under-specified and probably wrong for small transactions** (pending-tuple merge cost, readers racing lazy finalization). Fix: §2.5 with a spike.
4. **Matrix dimension policy is missing.** Vertex count grows; matrices have fixed dimensions. Options: (a) allocate every matrix at a huge dimension (e.g. 2⁴⁰) and rely on hypersparse storage; (b) resize in chunks. (a) is simplest and GraphBLAS makes it nearly free in memory, but hypersparse row lookup is a binary search and some kernels choose worse paths. Spike S-02.
5. **Hypergraph notation in the guidelines is muddled** (`eᵀ Hᵀ`). Correct formulation, with `H : V × E` incidence, `v` an n-vector frontier: incident hyperedges `e = vxm(v, H)` (an m-vector); members `w = mxv(H, e)`. Directed: `e = vxm(v, H_out)`, `w = mxv(H_in, e)`. Generalise to **roles** (§2.4) so directed = roles `{out, in}` and n-ary relations with named roles come for free.
6. **The MVP acceptance test is far larger than the "deliberately small language" it claims.** `-[:KNOWS|FOLLOWS*1..5]->` + property predicates + RETURN projection is a variable-length regular path query with type alternation, a planner, and an expression evaluator. Keep the goal, but make the **Rust API the v1 product** and the language a v2 milestone with an explicit grammar scope (§4, M5).
7. **A disk-paged property store is the wrong v1 ambition.** GraphBLAS forces topology to be memory-resident. A database whose topology is in RAM but whose properties page from disk is more complex and not faster. v1 is **memory-resident + WAL + snapshots** (the SQLite-of-graphs analogy still holds: single file/directory, embedded, durable). Paging properties is a v3 concern, if ever.
8. **`Column` enum of typed vectors is fine but the guidelines skip nulls, deletions, and per-label schemas.** Column store needs a validity bitmap, tombstones/free-list aligned with vertex slots, and either schema-on-write (typed columns per label) or schema-on-read (dynamic). Decision in §2.6.
10. **Thread safety and JIT are not mentioned at all** in the guidelines; both constrain the design (facts table above).
11. **`graphblas_sparse_linear_algebra` license is correctly flagged**, but the guidelines miss that the `-sys` crate is also NC. Own bindings, both layers.
12. **Version:** 10.5.1, not 10.5.0.

---

## 2. Decisions of record (D-xx) and open decisions (Q-xx)

### 2.1 Licensing and dependency policy
- **D-02** nodus's own license is deferred (**Q-01**) but every choice keeps proprietary, Apache-2.0, and dual-licensing open. Contributors sign nothing yet; if the repo becomes public before Q-01 is answered, add a DCO/CLA first.
- **D-04** GraphBLAS is **vendored as a git submodule at a pinned tag** and built by `build.rs` via CMake (`GRAPHBLAS_USE_JIT=OFF` by default, `GRAPHBLAS_COMPACT=OFF` so all built-in kernels are precompiled). A `system` feature links a system libgraphblas instead (for distros).

### 2.2 Scope of v1 (what we are and are not building)
- Embedded library (Rust API), single process, one directory on disk, memory-resident data, durable via WAL + snapshots, crash-safe.
- Property graph **and** hypergraph in one model. Hyperedges are primary, not an extension.
- Multiple concurrent readers, one writer, snapshot-consistent reads.
- Analytics via semiring-parametrised operators and a small algorithm library.
- **Out of v1:** query language (v2), replication/clustering/server/network protocol, MVCC with concurrent writers, disk paging, full-text/vector search, GPU, custom user-defined GraphBLAS types (JIT dependency).

### 2.3 Topology representation
- **D-05** Vertex identity: `VertexId(u64)` = monotonically increasing, never reused, externally visible. `Slot(u64)` = matrix row/col index, reusable after deletion via free list. Bidirectional map `VertexId ⇄ Slot` (dense `Vec<VertexId>` by slot; hash or sorted index by id). Same for `EdgeId ⇄ EdgeSlot` (hyperedge columns).
- **D-07** Every binary edge is *also* representable as a 2-role hyperedge, but v1 does **not** materialise binary edges in incidence matrices (measure first; Q-03).
- **D-08** Transposes: decided by spike S-03. Default assumption: maintain `A_Rᵀ` lazily (materialised on first inbound use, invalidated by writes, rebuilt at commit if dirty), not eagerly.
- **D-09** Labels: one `GrB_Vector<bool>` (length = vertex dimension) per label; vertices may carry multiple labels. `GrB_Vector<bool> alive` marks live slots.
- **D-10** Dimension policy: decided by spike S-02. Candidate A: fixed `2^40` (hypersparse). Candidate B: capacity doubling with `GrB_Matrix_resize` on all matrices under the writer lock.

### 2.4 Hypergraph model
- **D-11** A hyperedge type `T` declares an ordered set of **roles** `r₁..r_k` (k ≥ 1). Storage: one incidence matrix per (type, role): `H_{T,r} : V × E_T`, `GrB_BOOL` (or `GrB_UINT8`/`UINT32` if a per-membership ordinal/weight is needed — Q-04). Undirected hyperedge = one role `member`. Directed = roles `{tail, head}`. n-ary relation (`purchased(buyer, seller, item)`) = three roles.
- **D-12** Hyperedge ids are `EdgeId`s from the same counter as binary edges (one id space for "edges"), so properties and WAL records are uniform.
- **D-13** Primitive operators: `IncidentHyperedges(v_frontier, T, role) = vxm(v, H_{T,role})`; `Members(e_frontier, T, role) = mxv(H_{T,role}, e)`; `HyperExpand(v, T, from_role, to_role) = mxv(H_{T,to}, vxm(v, H_{T,from}))`; plus `Degree`, `CoMembership = H Hᵀ` (mxm, masked), `LineGraph = Hᵀ H`.

### 2.5 Transactions and concurrency
- **D-14** Single writer (mutex), many readers. Readers hold an `Arc<Snapshot>`. Commit publishes a new snapshot by pointer swap. Readers never call GraphBLAS on an object the writer may touch.
- **D-15** Matrix state per relation = `Base` (GraphBLAS matrix, **guaranteed no pending work**, immutable while referenced by any snapshot) + write-side `Delta` (Rust-side sorted sets of inserts/deletes, or two small GraphBLAS matrices `Δ⁺`, `Δ⁻`). Reads compute against `(Base ⊕ Δ⁺) ⊖ Δ⁻` only inside the writer's own transaction; committed snapshots see `Base` only *after* the delta has been folded.
- **D-16** Folding policy (when `Δ` is merged into a new `Base`): spike S-04 decides between (a) fold at every commit (simplest; `GrB_wait` cost per commit), (b) fold when `|Δ| > θ` or at reader request, with readers applying `Δ` via masked `eWiseAdd`/`select` on the fly (delta-aware reads), (c) copy-on-write of `Base` per commit. **Hypothesis: (b).** The guidelines' "apply delta at every commit" is (a); it must be measured, not assumed.
- **D-17** `GrB_wait(GrB_MATERIALIZE)` is called on every object before it enters a snapshot. Invariant checked in debug builds via `GrB_get(..., GxB_...)`/pending count where available, otherwise by construction.
- **D-18** OpenMP threads are GraphBLAS's; Rust-side parallelism (rayon) is limited to non-GraphBLAS work in v1 to avoid oversubscription. `GxB_GLOBAL_NTHREADS` configurable.

### 2.6 Properties
- **D-19** Column store, slot-aligned: `Column { values: TypedVec, valid: Bitmap }`, one column per (label-or-type, property name). Schema-on-read (a property appears when first set; type inferred and fixed per column; a type conflict is an error, not a coercion). Q-05 asks whether typed schema declaration should be mandatory.
- **D-20** Value types v1: `Null, Bool, I64, F64, String (interned, u32 id), Bytes, Timestamp(i64 ns)`. Lists/maps are v2.
- **D-21** Predicate evaluation on a column yields a `GrB_Vector<bool>` mask over slots; that is the only interface between property filtering and traversal.
- **D-22** Indexes v1: hash index on `(label, property)` for equality lookups; ordered (BTree) index optional per property for ranges. Both are Rust-side, rebuilt from columns on recovery (not persisted) unless rebuild cost proves prohibitive (measure).

### 2.7 Persistence
- **D-23** Directory layout: `MANIFEST` (atomic rename), `catalog.bin`, `wal/NNNN.log`, `snap/NNNN/{matrices/*.grb, columns/*.col, maps.bin}`.
- **D-24** WAL records are logical mutations (`AddVertex{id,labels}`, `AddEdge{id,type,s,t}`, `AddHyperedge{id,type,roles:[(role,[v])]}`, `Set{entity,prop,value}`, `Del*`), length-prefixed, CRC32C per record, txn framing `Begin/Commit`. fsync on commit (configurable group commit).
- **D-25** Snapshots: GraphBLAS `GxB_Matrix_serialize` (ZSTD) blobs for matrices — **checkpoints, not the format** (a snapshot must be reproducible from the WAL alone; a serialize-format change in GraphBLAS must never lose data). Columns serialized with our own simple format. Snapshot taken from a read snapshot (no writer stall beyond the pointer swap).
- **D-26** Recovery: load latest complete snapshot, replay WAL segments > snapshot LSN, rebuild indexes and id maps, verify invariants (§5.4).

### 2.8 Query layer (v2, designed in v1)
- **D-27** v1 ships a **typed Rust query builder** over the logical IR (`Scan(label) → Filter → Expand(R, dir) → HyperExpand(T, from, to) → …`) with a rule-based lowering to physical GraphBLAS operators. No text syntax in v1.
- **D-28** Physical ops are semiring-parametrised (`Boolean`, `AnyPair`, `MinPlus`, `PlusTimes`, `MaxMin`, …) so path algorithms are the same operator with a different semiring.
- **D-29** Text language (v2): small Cypher-flavoured grammar, **explicitly not openCypher-compatible**, with first-class hyperedge patterns (syntax to be designed, Q-06). The MVP acceptance queries from the guidelines are the v2 milestone gate.

### Open decisions (need the owner's answer; assumptions used meanwhile)
- **Q-01** Final license of nodus. *Assumption:* keep all options open (D-01/D-02).
- **Q-02** Dominant workload: OLTP-ish mutation vs analytical traversal. *Assumption:* analytical-leaning with bulk + moderate incremental writes; single writer is acceptable. If OLTP with many small commits is the goal, D-16 must resolve to (b) and S-04 becomes critical path.
- **Q-03** Should binary edges also be stored as 2-role hyperedges (uniform model, 2× memory) or only as adjacency (fast, two code paths)? *Assumption:* adjacency only; measure.
- **Q-04** Do memberships need per-(vertex, hyperedge, role) weights/ordinals (e.g. author position)? *Assumption:* yes, optional; incidence matrices are `UINT32` ordinal-or-1 (still built-in type).
- **Q-05** Schema: declared (strict) or inferred? *Assumption:* inferred with per-column fixed type; optional declaration.
- **Q-06** Query language surface (v2). Not blocking v1.
- **Q-07** Target platforms: Linux x86-64/aarch64 and macOS arm64 assumed; Windows/MSVC deferred (OpenMP via vcomp is weak).

---

## 3. Workstreams and tasks

Task fields: **id · title · size (S≤1d, M≤1w, L>1w of focused work) · depends on · deliverable · acceptance**.
Spikes (S-xx) are time-boxed experiments that must end in a written decision in `docs/decisions/`.

### WS0 — Repository, build, policy
- **T-001** `[superseded definition; in force: T-001 DONE]` Cargo workspace skeleton: `crates/{graphblas-sys, graphblas, nodus-core, nodus-storage, nodus-txn, nodus-query, nodus-algo, nodus, nodus-cli}` · S · — · compiles empty · `cargo build` green.
- **T-003** `[superseded definition; in force: T-003 EXTERNAL]` CI matrix (Linux x86-64 gcc/clang, Linux aarch64, macOS arm64), with libomp; sanitizers job (ASan/UBSan on the C build + `-Zsanitizer=address` for the FFI crate); Miri for pure-Rust crates · M · T-001, T-010 · all jobs green.
- **T-005** `[superseded definition; in force: T-005 PARTIAL]` Benchmark harness (`criterion` + dataset fetcher for LDBC Graphalytics / SNAP graphs; MatrixMarket loader) · M · T-020 · reproducible numbers with `cargo bench`, results committed as CSV under `bench/results/`.

### WS1 — GraphBLAS FFI (`graphblas-sys`, `graphblas`)
- **T-010** `[superseded definition; in force: T-010 PARTIAL]` `graphblas-sys`: submodule pin GraphBLAS v10.5.1; `build.rs` builds via CMake (JIT off, OpenMP on, static lib), `system` feature for pkg-config; bindgen over `GraphBLAS.h` with an allowlist (no `GxB_*` JIT/experimental symbols unless used) · M · T-001 · `GrB_init`/`GrB_finalize` round-trip test; builds on all CI targets.
- **T-011** `[superseded definition; in force: T-011 DONE]` Bindgen determinism: commit generated bindings (`bindings.rs`) and add a CI check that regenerating yields no diff · S · T-010.
- **T-012** `[superseded definition; in force: T-012 PARTIAL]` Safe core: `Context` (init/finalize once, `GxB_JIT_CONTROL=off`, thread count, error → `Result<_, GrbError>` with the `GrB_error` string), `Type` markers for the 11 built-in types, `Matrix<T>`, `Vector<T>`, `Scalar<T>` with `Drop`, `Send` (not `Sync`) · M · T-010 · every `GrB_Info` ≠ success becomes an `Err`; leak test under valgrind/ASan.
- **T-013** `[superseded definition; in force: T-013 PARTIAL]` Ops surface: descriptors, built-in unary/binary/index-unary ops, monoids, semirings as zero-sized types; `mxm/mxv/vxm`, `eWiseAdd/Mult/Union`, `apply`, `select`, `reduce` (to vector/scalar), `assign/subassign/extract`, `transpose`, `setElement/removeElement/extractElement`, `build`, `extractTuples`, `nvals`, `resize`, `wait(COMPLETE|MATERIALIZE)`, `dup`, `clear` · L · T-012 · each op has a unit test against a tiny hand-computed matrix.
- **T-014** `[superseded definition; in force: T-014 PARTIAL]` Bulk I/O: `GxB_Container` load/unload (CSR/CSC/COO with 32/64-bit indices), `serialize/deserialize` (ZSTD level configurable), `GxB_Iterator` row/entry iterators wrapped as Rust iterators · M · T-012 · round-trip property test (random sparse → container → matrix → container).
- **T-015** `[superseded definition; in force: T-015 DONE]` Thread-safety contract doc + tests: (a) two threads reading one *materialised* matrix concurrently for 10⁶ ops under TSan/ASan; (b) demonstrate that reading while another thread does `setElement` **is** a data race (documentation of why D-14/D-17 exist) · M · T-013.
- **S-01 `[superseded definition; in force: S-01 PARTIAL]` (spike)** Fork/exec and multi-process behaviour with JIT off; confirm no `~/.SuiteSparse` writes; `GxB_atfork_*` usage · S · T-012 · decision record.

### WS2 — Core graph kernel (`nodus-core`), in-memory
- **T-020** `[superseded definition; in force: T-020 DONE]` IDs and maps: `VertexId`, `EdgeId`, `Slot`, free-list allocator, `IdMap` (slot→id vec, id→slot index) with tombstone semantics; property tests (never reuse an id; slot reuse only after delete) · M · T-001.
- **S-02 `[superseded definition; in force: S-02 DONE]` (spike)** Dimension policy (D-10): build 10⁶-vertex random graph under (A) fixed 2⁴⁰ hypersparse vs (B) resize-doubling; measure memory, `vxm` BFS time, `setElement` throughput, `resize` cost · M · T-013, T-005 · decision record.
- **S-03 `[superseded definition; in force: S-03 DONE]` (spike)** Transpose policy (D-08): inbound traversal and vertex deletion cost with eager `Aᵀ`, lazy `Aᵀ`, and none; on 10⁶–10⁷ edges · M · S-02 · decision record.
- **T-021** `[superseded definition; in force: T-021 DONE]` `Relation` (binary): `A_R : UINT64` per type, multi-edge side table, insert/delete edge, `edge_id(s,t)`, `edges_between(s,t)`, in/out neighbours, degree; label vectors; `alive` vector · L · T-020, S-02, S-03 · differential tests against a naive `HashMap<(s,t),Vec<EdgeId>>` oracle (proptest, 10⁴ random ops).
- **T-022** `[superseded definition; in force: T-022 PARTIAL]` Vertex delete: clear row/col across all relations and incidence matrices, detach from hyperedges (policy: cascade delete of hyperedge vs remove membership — configurable, default cascade only when the hyperedge becomes empty in a required role), free slot · M · T-021, T-023 · oracle tests.
- **T-023** `[superseded definition; in force: T-023 DONE]` `HyperRelation`: `H_{T,role}` matrices (D-11), create/delete hyperedge, add/remove member, `members(e, role)`, `incident(v, T, role)`, degree; hyperedge slot allocator · L · T-020, S-02 · differential tests vs a naive set-of-sets oracle.
- **T-024** `[superseded definition; in force: T-024 PARTIAL]` Traversal primitives (semiring-parametrised): `expand(frontier, R, dir, semiring)`, `hyper_expand(frontier, T, from, to, semiring)`, k-hop, masked (visited) BFS level-sync, `mxm` chain for 2-hop pattern · M · T-021, T-023 · results equal the oracle BFS; LAGraph BFS parent/level equality on SNAP graphs.
- **T-025** `[superseded definition; in force: T-025 DONE]` Batch build path: `build_from_tuples` for relations/incidences (COO → `GrB_Matrix_build` / Container), used by bulk import and recovery · M · T-021, T-023, T-014 · 10⁷ edges load-time benchmark recorded.

### WS3 — Properties (`nodus-core` / `nodus-storage`)
- **T-030** `[superseded definition; in force: T-030 PARTIAL]` `Value` type, string interner (persisted), typed `Column` with validity bitmap and slot alignment, per-entity-kind column families (vertex / edge / hyperedge) · M · T-020 · proptest: set/get/unset/delete-slot round-trips.
- **T-031** `[superseded definition; in force: T-031 PARTIAL]` Predicate → mask: `Expr` (comparisons, boolean ops, `IS NULL`, `IN`, string prefix) evaluated column-wise into `GrB_Vector<bool>`; vectorised over the column (no per-row GraphBLAS calls) · M · T-030, T-013 · equal to a scalar-evaluated oracle; benchmark 10⁷ rows.
- **T-032** `[superseded definition; in force: T-032 NOT STARTED]` Indexes: hash equality index per (label, prop); optional BTree range index; maintained under writer, rebuilt on recovery · M · T-030 · oracle tests; lookup ≪ scan in benchmark.
- **T-033** `[superseded definition; in force: T-033 PARTIAL]` Schema catalog: labels, relation types, hyperedge types + roles, property columns + types; catalog versioning · M · T-030.

### WS4 — Transactions (`nodus-txn`)
- **S-04 `[superseded definition; in force: S-04 SUPERSEDED]` (spike)** Delta/fold policy (D-16): implement (a) fold-per-commit and (b) threshold fold with delta-aware reads on a prototype; workload = 10⁶ base edges, 10⁵ commits of 1–10 edges each interleaved with BFS reads · L · T-021 · decision record with numbers; **critical path if Q-02 = OLTP**.
- **T-040** `[superseded definition; in force: T-040 DONE]` `Snapshot` (immutable, `Arc`) holding materialised matrices, columns (COW or versioned), id maps; `Database::read()` returns a snapshot; `Database::write()` takes the writer lock · M · T-021, T-023, T-030 · TSan-clean test: N readers hammering BFS while a writer commits.
- **T-041** `[superseded definition; in force: T-041 DONE]` `WriteTxn`: mutation buffer (Rust-side), read-your-own-writes views (`Base ⊕ Δ`), constraint checks (dangling endpoints, type/role validity), `commit()` / `rollback()` · L · T-040, S-04.
- **T-042** `[superseded definition; in force: T-042 DONE]` Commit pipeline: WAL append + fsync → fold deltas into new matrices (per S-04) → publish snapshot → release lock; failure at any step leaves the previous snapshot intact · M · T-041, T-050 · crash-injection tests (T-072).
- **T-043** `[superseded definition; in force: T-043 NOT STARTED]` COW for columns: per-column versioned chunks so a snapshot does not copy all properties per commit · M · T-040 · memory benchmark: 1000 commits do not multiply column memory.

### WS5 — Persistence (`nodus-storage`)
- **T-050** `[superseded definition; in force: T-050 DONE]` WAL: segment files, record encoding (D-24), CRC32C, `Begin/Commit` framing, torn-write detection, fsync/group-commit options · M · T-030 · fuzz the decoder (`cargo-fuzz`); property test: any prefix of a valid log replays to a prefix of committed txns.
- **T-051** `[superseded definition; in force: T-051 PARTIAL]` Snapshot writer: serialize matrices (T-014), columns, id maps, catalog, into `snap/NNNN/`, then `MANIFEST` atomic rename; runs from a read snapshot · M · T-040, T-014.
- **T-052** `[superseded definition; in force: T-052 PARTIAL]` Recovery: manifest → snapshot load → WAL replay via T-025 batch path → index rebuild → invariant check · M · T-050, T-051, T-025 · recovery of 10⁷-edge DB timed and recorded.
- **T-053** `[superseded definition; in force: T-053 DONE]` Checkpoint policy + WAL truncation + `MANIFEST` versioning/format-version field; upgrade path stub · S · T-052.
- **T-054** `[superseded definition; in force: T-054 PARTIAL]` Format documentation `docs/format.md` (all on-disk structures, byte-exact) · S · T-053.

### WS6 — Query IR, planner, executor (`nodus-query`)
- **T-060** `[superseded definition; in force: T-060 DONE]` Logical IR (D-27) + typed Rust builder; validation (types/roles exist, variables bound) · M · T-033.
- **T-061** `[superseded definition; in force: T-061 PARTIAL]` Physical operators over snapshots: `LabelScan`, `IndexLookup`, `ColumnFilter→Mask`, `VxM/MxV/MxM` expand, `HyperExpand`, `Mask`, `Reduce`, `Materialize(rows)`, `HashJoin` (for multi-variable patterns that do not chain), `Project`, `Limit`, `Aggregate(count/sum/min/max)` · L · T-024, T-031, T-040.
- **T-062** `[superseded definition; in force: T-062 PARTIAL]` Rule-based lowering: filter pushdown to masks, start-side selection (smallest frontier), vector-vs-matrix choice (`vxm` when frontier is a single/known set, `mxm` for pattern joins), direction/transposes per D-08, semiring selection · L · T-060, T-061.
- **T-063** `[superseded definition; in force: T-063 PARTIAL]` Variable-length paths: bounded `*min..max` via iterated masked `vxm` with union accumulate; type alternation via `eWiseAdd` of relation matrices (materialised union cached per snapshot); cycle handling semantics documented (walks vs simple paths — v1 = walks) · M · T-061.
- **T-064** `[superseded definition; in force: T-064 PARTIAL]` Statistics (nnz per relation, label cardinalities, column NDV) collected at commit; planner uses them for start-side/ordering · M · T-062.
- **T-065** `[superseded definition; in force: T-065 SUPERSEDED]` Result model: row-oriented `Rows` with typed columns; entity handles resolve ids ↔ slots · S · T-061.

### WS7 — Algorithms (`nodus-algo`)
- **T-070** `[superseded definition; in force: T-070 PARTIAL]` BFS (levels/parents), SSSP (min-plus), connected components (FastSV-style), PageRank, triangle count, degree stats — all over snapshot matrices, semiring-based · L · T-024 · results bit-equal/ε-equal to LAGraph on ≥ 5 SNAP graphs; runtime within 2× of LAGraph (record numbers).
- **T-071** `[superseded definition; in force: T-071 DONE]` Hypergraph analytics: hyperdegree, s-connected components (via `H Hᵀ` co-membership with threshold), hypergraph clustering coefficient; oracle = naive Rust · M · T-023 · tests.
- **T-072 `[superseded definition; in force: T-072 PARTIAL]` → moved to WS8**.

### WS8 — Verification & validation
- **T-080** `[superseded definition; in force: T-080 DONE]` Oracle differential testing framework: naive reference graph (`HashMap`-based, in `tests/oracle`) exercised with the same proptest operation sequences as nodus; compare after every op · M · T-021 · runs in CI with ≥ 10⁴ ops per seed, 50 seeds.
- **T-081** `[superseded definition; in force: T-081 PARTIAL]` Crash-injection: fail-point at each fsync/rename/write in commit and checkpoint; after each injected crash, reopen and assert (i) DB opens, (ii) state equals oracle at last committed txn, (iii) invariants hold · L · T-042, T-052 · matrix of ≥ 30 fail points × 20 seeds green.
- **T-082** `[superseded definition; in force: T-082 DONE]` Invariant checker (`Database::check()`): every nonzero in `A_R` refers to a live edge with matching endpoints; every edge appears exactly once (or in the multi-table); incidence columns ↔ hyperedge records; slot maps consistent; column lengths = capacity; no pending work in snapshot objects · M · T-021, T-023, T-030 · used by T-080/T-081 and `nodus-cli check`.
- **T-083** `[superseded definition; in force: T-083 DONE]` Fuzzing: WAL decoder, snapshot loader, serialized matrix blobs (mutate ZSTD blob → must error, never UB) · M · T-050, T-051 · 24h fuzz run clean before each release.
- **T-084** `[superseded definition; in force: T-084 PARTIAL]` Concurrency tests under TSan + `loom` for the snapshot swap/refcount logic · M · T-040.
- **T-085** `[superseded definition; in force: T-085 PARTIAL]` Benchmarks (T-005) as regression gates: BFS/PageRank/CC vs LAGraph; insert throughput; commit latency p50/p99; recovery time; memory per edge · M · T-070, T-042, T-052 · CI perf job with ±10% alert.
- **T-086** `[superseded definition; in force: T-086 PARTIAL]` Validation datasets: LDBC SNB scale factor 0.1–1 loaded via bulk import; a hypergraph dataset (e.g. co-authorship from DBLP / HIF format) loaded natively; a set of 20 golden queries via the Rust builder with checked answers · M · T-025, T-061.
- **T-087** `[superseded definition; in force: T-087 PARTIAL]` Memory-safety review of all `unsafe` (FFI crate + any raw pointer in snapshot machinery); ASan/Miri clean; `cargo geiger` report · S · T-013, T-040.

### WS9 — Public API, CLI, docs
- **T-090** `[superseded definition; in force: T-090 DONE]` `nodus` facade: `Database::open/create`, `read()`, `write()`, vertex/edge/hyperedge CRUD builders, property get/set, query builder entry, algorithm entry; **no GraphBLAS type leaks** (compile-time check: `graphblas` is not a public dependency) · M · T-041, T-061, T-070.
- **T-091** `[superseded definition; in force: T-091 PARTIAL]` Bulk import (CSV/Parquet/MatrixMarket/HIF) and export · M · T-025, T-090.
- **T-092** `[superseded definition; in force: T-092 NOT STARTED]` `nodus-cli`: `create`, `import`, `stats`, `check`, `bench`, `query` (builder DSL in JSON until v2 syntax exists) · M · T-090.
- **T-093** `[superseded definition; in force: T-093 DONE]` Docs: architecture (this plan condensed), data model with hypergraph roles, transaction guarantees (exactly what a reader sees; durability settings), format (T-054), API guide with the guidelines' example rewritten to the real API · M · T-090.

### v2 (planned, not scheduled): query language
- **T-100** `[superseded definition; in force: T-100 PARTIAL]` Grammar spec incl. hyperedge patterns (Q-06); **T-101** lexer/parser (`logos` + handwritten or `chumsky`); **T-102** AST → logical IR; **T-103** MVP acceptance queries from `guidelines.md` pass; **T-104** grammar fuzzing.

---

## 4. Dependency graph and milestones

```mermaid
graph LR
  T001-->T002-->T003
  T001-->T010-->T011
  T010-->T012-->T013-->T014
  T013-->T015
  T012-->S01
  T001-->T020
  T013-->S02
  T005-->S02
  S02-->S03
  T020-->T021
  S02-->T021
  S03-->T021
  T020-->T023
  S02-->T023
  T021-->T022
  T023-->T022
  T021-->T024
  T023-->T024
  T014-->T025
  T021-->T025
  T023-->T025
  T020-->T030-->T031
  T013-->T031
  T030-->T032
  T030-->T033
  T021-->S04
  T021-->T040
  T023-->T040
  T030-->T040
  T040-->T041
  S04-->T041
  T041-->T042
  T050-->T042
  T040-->T043
  T030-->T050
  T040-->T051
  T014-->T051
  T050-->T052
  T051-->T052
  T025-->T052
  T052-->T053-->T054
  T033-->T060
  T024-->T061
  T031-->T061
  T040-->T061
  T060-->T062
  T061-->T062
  T061-->T063
  T062-->T064
  T024-->T070
  T023-->T071
  T021-->T080
  T042-->T081
  T052-->T081
  T041-->T090
  T061-->T090
  T070-->T090
  T090-->T091
  T090-->T092
  T090-->T093
```

Milestones (each gated by tests, not by dates):

| Milestone | Contents | Exit criteria |
|---|---|---|
| **M0 Foundation** | WS0, WS1 (T-010…T-015, S-01) | FFI crate builds on all CI targets, JIT off, all built-in kernels present, thread-safety contract documented, license gate live. |
| **M1 In-memory kernel** | S-02, S-03, T-020…T-025, T-080, T-082 | Property graph + hypergraph CRUD and traversals pass 50-seed oracle differential tests; BFS equals LAGraph; dimension and transpose decisions recorded with numbers. |
| **M2 Properties + Txn** | WS3, S-04, WS4, T-084 | Readers/writer concurrency TSan-clean; commit policy decided with numbers; predicate masks vectorised. |
| **M3 Durable** | WS5, T-081, T-083 | Crash-injection matrix green; recovery of 10⁷ edges timed; format documented. |
| **M4 Queryable + analytics** | WS6, WS7, T-085, T-086, WS9 | Golden queries via Rust builder; algorithms within 2× LAGraph; public API has no GraphBLAS leak; CLI `check` passes on validation datasets. **= v1.** |
| **M5 Language (v2)** | T-100…T-104 | The two acceptance queries from `guidelines.md` (variable-length typed path with property filter; hyperedge traversal) run and lower to GraphBLAS ops, verified by plan inspection. |

Critical path: T-010 → T-012 → T-013 → S-02 → T-021 → S-04 → T-041 → T-042 → T-081. The two spikes on it (S-02, S-04) are the places where the guidelines' assumptions are most likely to be wrong; do them early and do not skip writing the decision record.

---

## 5. Risks (ranked) and mitigations

1. **Small-transaction write cost on GraphBLAS** (pending-tuple merges). Mitigation: S-04 early; delta layer; batch API as first-class. If unresolvable, v1 documents "bulk + batched writes" as the supported workload (still matches Q-02 assumption).
2. **Undocumented thread-safety of concurrent reads** on one object. Mitigation: T-015 tests under TSan; D-17 invariant; snapshot immutability; if TSan finds races even for materialised objects, fall back to per-snapshot matrix `dup` (memory cost) or a read lock per relation.
3. **Hypersparse dimension strategy backfires** (S-02) → resize path with all-matrices resize under the writer lock; 10.5.x makes growth-resize cheap.
4. **Multi-edge side table complexity** leaks into every traversal that needs edge ids. Mitigation: keep an `edges_between` API and a `needs_edge_ids` flag in the planner; only that path touches the table.
5. **JIT-off performance cliffs**: a few built-in combinations fall back to generic kernels. Mitigation: restrict semirings to a documented allow-list; PreJIT those kernels into the vendored build later (T-0xx v1.1).
7. **Scope creep toward Cypher**. Mitigation: D-27/D-29; v1 has no parser.
8. **Memory-resident design limits dataset size to RAM.** Accepted for v1 (GraphBLAS requires it anyway); 32-bit indices in 10.x halve index memory; document limits.

---

## 6. What would change this plan

- **Q-02 = OLTP**: S-04 becomes the first task after M0; D-16(b) mandatory; consider per-relation writer locks (v1.1).
- **Q-03 = uniform incidence for binary edges**: drop the multi-edge side table (multi-edges become distinct hyperedge columns for free); adjacency `A_R` becomes a derived, cached `H_out Hᵀ_in` product — simpler model, slower binary traversal by a constant factor. Worth a spike if the answer is "hypergraphs are primary".
- **Q-05 = strict schema**: T-033 gains DDL, T-030 loses inference; predicates get compile-time types (planner simplification).
