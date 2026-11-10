# Plan task status — evidence record

> **Historical audit snapshot.** The statuses and totals in this file describe
> the revision and commands named below; they are not the completion percentage
> of current
> HEAD. The current prioritized backlog is `docs/EXECUTION-PLAN.md`. At HEAD
> `170700e`, the ordered-predicate Python test and pending-retirement checkpoint
> leak called out by this audit are fixed; the original observations remain
> below as dated
> evidence. The fresh EP-01 result at `5f34ed3` is in
> [`evidence/BASELINE-5f34ed3.md`](evidence/BASELINE-5f34ed3.md); it does not
> alter the historical totals below.

Audited **2026-10-05** against `main` at `2ed76e4` (macOS arm64, system SuiteSparse:GraphBLAS 10.5.1; the GQL
"patterns" lane and the conformance-matrix refresh landed after this audit and only touch v2-language tasks). Every task in
`docs/PLAN.md` and `docs/PLAN.v{1..4}.md` was audited by one agent and then independently re-checked by an adversarial
verifier who re-ran tests/commands and looked for over- and under-claiming. **Where they disagreed the verifier's (more
conservative) status is used.** One disagreement occurred: T-026.

Post-audit reconciliation through `170700e`:

| Later change | Current interpretation |
|---|---|
| `2247147`, `cd1e134`, `2ed76e4` | Pattern extensions and conformance coverage landed after the audit baseline; they are represented in EP-29/EP-30 rather than retroactively changing the counts below. |
| `170700e` | Fixed the stale Python ordered-comparison expectation and added shaping coverage. |
| Pending-retirement checkpoint fix | `free_list_for_checkpoint()` and `save_with_pending_retired_slots_reloads_them_reusable` close the leak reported later in `REPOSITORY-STATUS.md`; EP-12 retains the recovery-order follow-up. |
| Documentation reconciliation | CONTRIBUTING's engine/unsafe text, the GQL status header, the publication-cost claim, and the draft-CLA contradiction are corrected in the active documents. |

How to read this file: each ID has the status of the definition **in force** (the latest plan version that defines or
overrides it; `PLAN.md` v5 deltas override v4, v4 overrides v3 …). Older plan files mark their task lines as
*superseded definitions* and point here.

| Status | Meaning |
|---|---|
| DONE | every acceptance criterion in the task text is met **and** concrete evidence exists (test/measurement/command) |
| PARTIAL | some criteria met; the missing ones are listed |
| NOT STARTED | no implementation (deferred is noted) |
| SUPERSEDED | replaced or dropped by a later plan version / recorded decision |
| UNVERIFIABLE | cannot be established locally |

Numeric acceptance criteria without evidence of that number make a task PARTIAL, not DONE. CI/Linux/power-cut items cannot be
DONE from local evidence: no git remote is configured and no workflow has ever run.

**Audit totals at `2ed76e4` (79 records):** DONE 25, EXTERNAL 3, NOT STARTED 3,
PARTIAL 43, SUPERSEDED 5. Do not reuse these counts for another revision.

| ID | Status | Title | What is missing |
|---|---|---|---|
| [P-002](#p-002) | DONE | Data model prototype (role-typed hyperedges as H_{T,r}, generation ids |  |
| [P-003](#p-003) | PARTIAL | Operators (incident, members, hyper_expand, co-membership, Reach D-29' | Prototype's unbounded Reach with min_len>=1 does not satisfy D-29'' semantics (only min_len 0/1-on-acyclic cases pass). Plan text D-29'' itself should be amended (visited-mask closure is only exact for min<=1 and non-seed-revisit cases). |
| [P-004](#p-004) | PARTIAL | Experiments (S-02, S-03, S-05, S-04-lite, T-015-P, value split) | Value split is not the experiment specified (no analytics, no LAGraph, masked ops not counted as 'mxm/masked'); 43.6% is only on the author's chosen denominator (mxm vs vxm), 5-8% on total wall time. T-015-P covered a subset of ops/types… |
| [P-005](#p-005) | EXTERNAL | Users (>= 5 external users, structured interviews) | Everything: needs real external practitioners. Exit criteria 1 and 5 depend on it. v0 engineering proceeded under an explicit owner override (V0-SCAFFOLD-STATUS.md sec 0). |
| [P-006](#p-006) | PARTIAL | Report: go/no-go for v0 with the decision records | Updated report reflecting the value-split result and later decisions; a real go/no-go requires P-005. |
| [S-01](#s-01) | PARTIAL | Fork/exec, multi-process, GxB_atfork_*, Python multiprocessing (fork v | Linux/libgomp fork scenarios; automated Python fork/spawn tests in the repo. |
| [S-02](#s-02) | DONE | Dimension policy (D-10): fixed 2^31-1 hypersparse vs doubling capacity |  |
| [S-03](#s-03) | DONE | Transposes (adjacency + incidence): eager / lazy / none |  |
| [S-04](#s-04) | SUPERSEDED | Fold-policy measurement (wait curves, in-place fold rate, delta+ reads |  |
| [S-05](#s-05) | DONE | Binary edges as 2-role incidence vs Identified adjacency + side tables |  |
| [T-001](#t-001) | DONE | Workspace (graphblas-sys, graphblas, nodus-core, nodus-store, nodus-al |  |
| [T-002](#t-002) | EXTERNAL | cargo-deny / cargo-about gate; NC crate on a test branch fails CI | A CI run proving the gate fails the build (needs a remote + runner). |
| [T-003](#t-003) | EXTERNAL | CI matrix (Linux gcc/clang x86-64, Linux aarch64, macOS arm64; ASan/UB | Execution on runners; Linux results. |
| [T-005](#t-005) | PARTIAL | Benchmark harness + dataset fetcher (SNAP, LDBC Graphalytics, MatrixMa | LDBC Graphalytics fetcher/loader (and no LDBC runs). Real-dataset measurements in docs/measurements/real-datasets/. Fetch URLs were not exercised here (network); dataset provenance unverified (REPOSITORY-STATUS.md 'Dataset provenance'). |
| [T-010](#t-010) | PARTIAL | graphblas-sys: vendored GraphBLAS 10.5.1 submodule, CMake in build.rs, | (1) No GrB_init/GrB_finalize round-trip test (finalize is never called by design). (2) No evidence the build works on Linux x86-64 / Linux aarch64 / any CI target besides local macOS arm64: needs a GitHub runner or Linux hosts (EXTERNAL)… |
| [T-011](#t-011) | DONE | Committed bindings + regeneration diff check |  |
| [T-012](#t-012) | PARTIAL | Safe core: Context, type markers, Matrix/Vector/Scalar, Drop, Send | (1) A leak test under ASan/LSan or valgrind that is committed and runs somewhere (the only ASan with leak detection would be Linux CI, never run). (2) Only 4 of the 11 built-in GraphBLAS types have a marker (v1 text). (3) The GrB_error s… |
| [T-013](#t-013) | PARTIAL | GraphBLAS ops surface | Direct per-op tests for ~13 vector/mixed/reduce-to-vector functions; removeElement; eWiseUnion (v1 only); wait(COMPLETE); GrB_ALL sentinel for assign/extract (ops.rs doc); type coverage of 4 of 11 built-in types. |
| [T-014](#t-014) | PARTIAL | Bulk I/O: GxB_Container load/unload (32/64-bit), iterators | A randomised (proptest-style) round-trip test of random sparse matrix -> container -> matrix -> container, as the acceptance literally states; literal GxB_Iterator wrappers were dropped by design (documented, treat as superseded in inten… |
| [T-015](#t-015) | DONE | Immutability / shared-read audit; shrunk to Rust-side TSan re-run | Nothing against the v5 text. Caveats: macOS arm64 only (Linux TSan unrun, EXTERNAL); the two nodus-core TSan tests + 4 probes are a narrower op set than 'all ops'; the real race was only found because the C library was instrumented, and … |
| [T-015-P](#t-015-p) | PARTIAL | Phase-P C harness: read-only container + hyper-hash hazard under TSan | (1) The harness is not on main (only on branch phase-p-prototype). (2) Its TSan result could not detect races inside an uninstrumented libgraphblas, so 'clean' is weaker than the plan's exit criterion 2 implies; later work (T-015 rows, s… |
| [T-016](#t-016) | PARTIAL | GxB_Context wrapper + thread budget | Thread-budget policy/semaphore; use of GxbContext by any reader/analytics thread in nodus-core/nodus-algo; the oversubscription test (multi-thread, OpenMP-ON); evidence that NTHREADS is honoured by kernels. |
| [T-017](#t-017) | PARTIAL | Packaging: OpenMP detection, dynamic runtime, macOS libomp, wheel bund | A passing NumPy+PyTorch coexistence test for the wheel configuration that is meant to ship on every platform (macOS OFF passed once; ON fails by design; Linux unrun); Linux x86-64/aarch64 wheel builds, auditwheel repair, second-machine i… |
| [T-018](#t-018) | PARTIAL | JIT-off audit | Either a PreJIT kernel for the >2x operator(s) or removal from the allow-list, or an explicit recorded owner waiver of the 2x rule. The raw measurement output of the original audit was not committed (only the table in docs; the run scrip… |
| [T-019](#t-019) | SUPERSEDED | CSR view: C shim over GxB_Iterator accessors, Rust CsrView, benchmark  |  |
| [T-019''](#t-019) | PARTIAL | Rust CSR arena + read-only container publication, readonly/sparsity as | A committed publication-cost benchmark at realistic sizes, and either an updated claim (O(nvec), small constant, nnz-independent) or a design change. The O(1) expectation is false after the section 36 fix, and docs/design/03-topology-sto… |
| [T-020](#t-020) | DONE | Generation ids, slot allocator |  |
| [T-021](#t-021) | DONE | Relation (Structural, Identified), side tables, neighbours/degree/edge |  |
| [T-022](#t-022) | PARTIAL | Vertex delete across relations/incidences; hyperedge cascade policy | Per-type (configurable) hyperedge cascade policy: the option to drop a hyperedge when it loses a member / becomes empty is absent; only keep-hyperedge-drop-membership is implemented and documented (api-guide.md:286). |
| [T-023](#t-023) | DONE | HyperRelation (roles), CRUD, membership queries |  |
| [T-024](#t-024) | PARTIAL | Traversal primitives / set operators over TopologyRead with Reach and  | LAGraph BFS equality never executed (LAGraph absent; substitute oracles only). No literal TopologyRead trait; set operators are not uniformly routed through CsrView (traversal.rs and comembership.rs use other abstractions). |
| [T-025](#t-025) | DONE | Batch build (COO -> build/container) for import and load |  |
| [T-026](#t-026) | PARTIAL | Gather operator | Edge-property gather and multi-edge expansion in the gather operator (no edge property store exists); vertex-property gather and rows/s benchmark are done. |
| [T-027](#t-027) | DONE | Small-frontier fast path on the CSR view |  |
| [T-028](#t-028) | SUPERSEDED | Sparsity control per object; snapshot publication forces D-32 |  |
| [T-029](#t-029) | DONE | ExpandRows: CSR-view slicing for morsels; GrB_extract above measured c |  |
| [T-030](#t-030) | PARTIAL | Value, interner, chunked typed columns with validity bitmaps | Edge and hyperedge property column families (v1/v2 text; v4's condensed one-liner omits them but no decision record drops them). Interner is per-column, not shared/catalog-level. If the owner accepts v4's one-line text as the whole defin… |
| [T-031](#t-031) | PARTIAL | Predicate -> mask, vectorised | A genuinely vectorised, column-wise mask (typed slot-range column read / interned-id compare / GrB bool vector output); boolean ops / IN / prefix as predicate forms; 10^7-row benchmark. What exists is a compiled scalar per-row evaluator … |
| [T-032](#t-032) | NOT STARTED | Indexes: hash equality index per (label,prop); optional BTree range in | Everything. Deliberately deferred (decision-log.md:52 D-22 'T-032 deferred out of v0 unless P users need it'; REPOSITORY-STATUS.md 'API \| Scoped planner/statistics and indexes ... Indexes remain deliberately deferred unless users need t… |
| [T-033](#t-033) | PARTIAL | Catalog + schema rules (widening, Any, staged import) | A real schema catalog: declared/inferred column types visible and enforceable, label/relation/role registry as a first-class object with versioning, the 1,024 types x roles cap with reported counts, and staged validation as a column-leve… |
| [T-040](#t-040) | DONE | Snapshot (immutable matrices, columns, generations), read()/write() |  |
| [T-041](#t-041) | DONE | WriteTxn: mutation buffer, read-your-writes, constraints, commit/rollb |  |
| [T-042](#t-042) | DONE | Commit pipeline: log append+fsync -> apply -> fold per policy -> publi |  |
| [T-043](#t-043) | NOT STARTED | COW chunk versioning for columns | Chunk-level copy-on-write (Arc'd chunks, clone-on-first-write) and the 1,000-commit memory benchmark. Note structural/identified/hyper relations DO have O(changes) persistent levels (V0-SCAFFOLD-STATUS.md sections 24-27); columns were no… |
| [T-044](#t-044) | PARTIAL | Epoch-based slot reclamation | A randomised property assertion of 'no slot reused while an older snapshot is alive' (only one deterministic scenario asserts it directly). Opt-in / default-off; 'EpochRetired + group_commit' documented as untested (database.rs group_com… |
| [T-050](#t-050) | DONE | Append-only log: encoding, CRC32C, framing, torn-write detection, fsyn |  |
| [T-051](#t-051) | PARTIAL | Streaming checkpoint writer (container views + columns + generations + | An automated peak-memory test (regression guard) rather than a manually-run benchmark. Catalog content is a stand-in (T-033). |
| [T-052](#t-052) | PARTIAL | Load / recovery: container load + column chunks + index rebuild + inva | 10^8-edge load timing; current-revision timings for identified/hyper at 10^7 and for the real-data LJ run (pre-streaming-load); log-replay (open-time) measurement and model; docs/design/05-persistence.md:133 is stale and should be correc… |
| [T-053](#t-053) | DONE | Checkpoint policy, log truncation, format-version fields |  |
| [T-054](#t-054) | PARTIAL | docs/format.md - on-disk format documentation | Byte-exact specification of the log (record/segment layout, TAIL manifest 'NDLT', WAL op payload encoding in wal.rs, .checkpoint.lock/lock files) in docs/format.md, if the v1 'all on-disk structures' wording is intended; a test that rege… |
| [T-060](#t-060) | DONE | Logical IR + typed builder + validation |  |
| [T-061](#t-061) | PARTIAL | Physical operators / relational pipeline (morsel-driven executor) | Morsel-driven vectorised executor with selection vectors; IndexLookup (no index type exists); Aggregate as a physical operator in the builder engine (only in GQL evaluator) |
| [T-062](#t-062) | PARTIAL | Planner (filter-before-expand, start side, bound/unbound analysis, tra | Planner in nodus-algo/facade (filter-before-expand not enforced for builder users); automatic bound/unbound Collect/Bind placement analysis; semiring selection |
| [T-063](#t-063) | PARTIAL | Variable-length reachability (*min..max, type alternation, WALK) | Cached structural unions of relation matrices (alternation is computed uncached) |
| [T-064](#t-064) | PARTIAL | Statistics at commit; planner uses them | Commit-time collection and persistence of statistics (nnz per relation, label cardinalities, NDV); statistics available to builder/other planners |
| [T-065](#t-065) | SUPERSEDED | Result model (rows with typed columns) |  |
| [T-066](#t-066) | PARTIAL | Algebraic sub-plan operators (SetExpand, Reach, HyperExpand, CoMembers | MaskedMxM operator for set-valued cyclic patterns |
| [T-067](#t-067) | PARTIAL | Shortest-path operators via positional semirings (parents, single path | Path reconstruction operator (BFS-parent chain or SSSP parents) in the algebraic engine; parents for weighted SSSP |
| [T-068](#t-068) | PARTIAL | Golden semantics suite (30 patterns, hand-derived, both executors agre | A single enumerated 30-pattern suite; a cross-executor (algebraic vs relational) agreement test |
| [T-070](#t-070) | PARTIAL | Core analytics (BFS, SSSP, CC, PageRank, TC, degree stats) | LAGraph comparison (correctness and 2x runtime); runs on >= 5 real graphs |
| [T-071](#t-071) | DONE | Hypergraph analytics (hyperdegree, s-components, clustering) |  |
| [T-072](#t-072) | PARTIAL | Live-induced view | Per-snapshot/mutation-invalidated cache of the view (every request rebuilds) |
| [T-080](#t-080) | DONE | Oracle differential testing framework | Nothing required by the in-force v4 text. Caveats for the owner: (1) not proptest-based (no shrinking); (2) v1's 10^4 ops/seed not reached (max ~140 ops/seed; 5 deeper seeds); (3) CI execution on a runner is unobserved (EXTERNAL part). |
| [T-081](#t-081) | PARTIAL | Crash injection (commit/log + checkpoint) | (1) Literal '>= 30 fail points x 20 seeds' (v1 number) not demonstrable as such: fail points yes, seed dimension absent in the exhaustive matrices. (2) Evidence is SIMULATED crash (injected error + post-hoc file mutation) and SIGKILL; re… |
| [T-082](#t-082) | DONE | Database::check() invariant checker | Nothing against the in-force v4 text. Caveats: facade/Python users cannot call check(); the 'nodus-cli check' consumer does not exist; negative (fault-injection) tests exist for only some ViolationKinds (parity, free-list, dead slot, col… |
| [T-083](#t-083) | DONE | Fuzz the checkpoint loader (and log decoder) | Nothing required by v4. Caveats: seeded mutation harness, not coverage-guided fuzzing; the 100k sweep was not re-run on the current streaming loader; no 24 h campaign (v1 only); mutated GraphBLAS blobs are covered via the loader's CRC/bo… |
| [T-084](#t-084) | PARTIAL | Concurrency tests: TSan + loom | loom is not used at all; TSan evidence is historical (macOS only), covers GraphBLAS reader paths + two core tests, not the facade durable/group-commit/compactor concurrency; no Linux run (EXTERNAL). |
| [T-085](#t-085) | PARTIAL | Benchmarks + published memory model + traversal/gather split | (1) 10^8-edge measurements for Identified, incidence and HyperRelation (and transposed Structural); (2) split rows for PageRank and bounded variable-length reach; (3) no CI regression gate (v1/v2 only); (4) figures predate current engine… |
| [T-086](#t-086) | PARTIAL | Validation datasets + 20 golden queries | LDBC SNB SF0.1-1 never loaded; DBLP co-authorship specifically not used (other real HIF hypergraphs are); golden queries run on a hand-built 14-vertex fixture, not on a validation dataset; no dataset-level check() gate. |
| [T-087](#t-087) | PARTIAL | unsafe audit, ASan/Miri, cargo geiger | ASan covers vendored C only on macOS (Rust side uninstrumented); Linux ASan/UBSan and all CI jobs unrun (EXTERNAL); Miri covers only pure-Rust subset by construction; geiger numbers not refreshed after the audit refresh; the audit itself… |
| [T-090](#t-090) | DONE | nodus facade (no GraphBLAS types in public API) |  |
| [T-091](#t-091) | PARTIAL | Import/export: CSV, Parquet, MatrixMarket, HIF; staged validation | Parquet import/export (blocked by a licence-policy decision: deny.toml exception or a different dependency). Also CSV/MatrixMarket structural-only; HIF export drops edge attributes. |
| [T-092](#t-092) | NOT STARTED | nodus-cli: create, import, export, stats, check, bench | Entire CLI: create, import, export, stats, check. Library functions it would wrap exist (T-091 import/export, Snapshot stats, core check()). Note T-001's v2 crate list included nodus-cli, which was not created. |
| [T-093](#t-093) | DONE | Docs: architecture, data model, memory model, format, API guide, threa |  |
| [T-094](#t-094) | PARTIAL | Python package (PyO3/maturin) | HyperNetX import; wheels for any T-003 target unbuilt/unverified here (EXTERNAL: runners/remote). The stale ordered-predicate test recorded by this audit is fixed at HEAD. |
| [T-100](#t-100) | PARTIAL | Grammar spec incl. hyperedge patterns (v2 language) | A single up-to-date normative grammar is still missing and Q-06 is not formally closed. The stale design-09 status header is fixed at HEAD; implementation exists in `nodus-gql`. |

## Judgement calls and plan-text drift found by the audit

These are findings at the audited revision. The historical plan was not
rewritten; active entry-point corrections made later are called out inline.

- **P-003 correctness (prototype):** the Phase P prototype's unbounded `Reach` with `min_len >= 1` returns wrong endpoints on cycles
  (2-cycle a<->b, seed a, `min=1` gives {b}, `min=2` gives {} — both should be {a,b}). The Rust engine was fixed later; the prototype
  (branch `phase-p-prototype` only, not on main) was not.
- **P-004:** the value-split experiment covers only the golden queries, with no analytics or LAGraph; the measured mxm share
  (~41.7-43.6%) is mxm versus vxm/mxv only and is 5-8% of total wall time.
- **P-006:** the go/no-go report is stale (criterion 4 recorded as unknown although the value split later ran).
- **PLAN.md D-10 / D-15 / D-16** still state the pre-experiment decisions; `docs/design/decision-log.md` records D-10' (doubling
  capacity) and D-15'/D-16' (LSM levels). The plan text lags the decision log.
- **T-005:** no LDBC Graphalytics fetcher/loader.
- **T-015:** DONE only under the v5 (shrunk) definition — the Rust-side TSan re-run on macOS. Under the stronger v4 reading that
  includes Linux it would be PARTIAL/EXTERNAL. The Phase-P C harness (T-015-P) lives only on branch `phase-p-prototype`.
- **T-019'':** the audit found the publication O(1) claim false: measurement
  shows it is linear in matrix rows (about 2.3 ms at 10^7 rows) and independent
  of entry count. The active design text is corrected; a committed benchmark
  remains open under EP-10.
- **T-011:** DONE on the v4 text; the CI wiring has never run on a runner.
- **S-03, S-05, T-060:** borderline DONE (see the records). **T-026** was downgraded from DONE to PARTIAL by the verifier.
- **T-002/T-003:** the `cargo deny` gate works locally; the workflows were written but have never run (no git remote).

## Records

### P-001

- met: Q-01 (licence) decided before P-005  
  Evidence: PLAN.md:128 D-02' (2026-09-20, Apache-2.0) and :179 'Q-01 decided 2026-09-20: Apache-2.0 + CLA'; LICENSE is Apache-2.0 text; Cargo.toml workspace license = Apache-2.0. P-005 never started, so ordering holds trivially.

Commands run by the auditor:

The CLA (CLA.md) is an unreviewed draft that tells readers NOT to require signature until
reviewed, while CONTRIBUTING.md:10-20 says it is required: internal inconsistency.

Verifier: Agree PARTIAL.

### P-002

**DONE** — Data model prototype (role-typed hyperedges as H_{T,r}, generation ids, label vectors, binary edges both ways)  
Definition used: PLAN.md (v5) Part 0 line 95 (new in v5)

- met: role-typed hyperedge types as H_{T,r} incidence matrices  
  Evidence: phase-p-prototype@54fe2c9 prototype/nodus_proto/model.py:97 HyperedgeType (role -> BOOL incidence), :239 add_hyperedge, :259 remove_hyperedge; tests test_model.py::test_hyperedge_shared_column_across_roles
- met: generation ids  
  Evidence: prototype/nodus_proto/identity.py:34 pack_id (gen:u24<<40|slot:u40), :49 SlotAllocator (immediate reuse, gen bump, stale rejection); tests/test_identity.py (4 tests)
- met: labels as vectors  
  Evidence: model.py:122-160 add_vertex/set_label/has_label; BOOL vector per label + alive vector; test_model.py::test_labels_and_alive
- met: binary edges both ways (adjacency UINT64 with tag-bit side table, and 2-role incidence), side by side  
  Evidence: model.py:72 IdentifiedRelation (UINT64 + side tables), :81 Incidence2Relation, :89 RelationType holding Structural+Identified+Incidence2 built in lockstep by add_edge (:176); tests test_identified_side_table_on_multi_edge, test_incidence2_matches_edge_count

Commands run by the auditor:
- `git archive phase-p-prototype -> scratchpad; python3.12 venv with python-graphblas 2025.2.0 + suitesparse-graphblas 9.4.5.0; `python -m pytest -q` in prototype/ -> 51 passed in 20.80s (32 original + 19 hardening)`

Notes: The prototype code exists ONLY on branch phase-p-prototype (head 54fe2c9), deliberately not merged to main (PHASE-P-TECHNICAL-EXECUTION-REPORT.md header); main holds only the decision-record write-ups (docs/phase-p-decision-records/P002-P003-REPORT.md). Runs on SuiteSparse 9.4.5, not 10.5.1 (python-graphblas pins <10): recorded deviation, immaterial to the model. 'Tag bit 63' scheme later found unimplementable on D-05 ids (decision-log D-06) - a Rust-side finding, prototype used its own packing so P-002 as specified is satisfied.

Verifier: Agree DONE. Re-ran in fresh py3.12 venv (python-graphblas 2025.2.0, SuiteSparse 9.4.5) from branch phase-p-prototype@54fe2c9: 51 passed. Code is only on that branch (not on main). Tag-bit-63 replaced by side tables (intent met).

### P-003

**PARTIAL** — Operators (incident, members, hyper_expand, co-membership, Reach D-29'', predicate masks, gather to pandas, golden queries)  
Definition used: PLAN.md (v5) Part 0 line 96; Reach semantics = D-29'' (PLAN.md v5, line ~121 in I.1) and D-13''

- met: incident, members, hyper_expand  
  Evidence: prototype/nodus_proto/operators.py:54,63,72; tests test_incident_and_members_roundtrip, test_hyper_expand_buyer_to_item
- met: frontier co-membership and guarded matrix co-membership (D-13'': refuse if sum|e|^2 > budget, default 1e8)  
  Evidence: operators.py:132 co_members_frontier, :160 co_members_matrix, ComembershipRefused :119, DEFAULT_COMEMBER_BUDGET 10**8; tests test_comembership_guard_triggers_on_huge_hyperedge, test_comembership_guard_bypassed_with_mask, hardening exact-boundary test
- met: predicate masks; gather to pandas  
  Evidence: operators.py:219 predicate_mask; gather.py:23,36; tests test_predicate_mask, test_gather_vertices_to_dataframe, test_gather_edges_to_dataframe
- met: Golden queries incl. the 'Alice as buyer AND Bob as seller' intersection  
  Evidence: tests/test_operators.py::test_role_intersection_golden_query (+3-way variant in test_hardening.py); 18 golden queries total (value_split.py runs them)
- **NOT met**: Reach with D-29'' semantics: set of v such that a walk of length l in [min,max] exists  
  Evidence: BOUNDED Reach is correct (reach.py:~65-75, tests vs oracle). UNBOUNDED (max_len=None) with min_len>=1 is WRONG: reach.py uses a visited-mask closure and only records frontier vertices not previously visited. Reproduced: graph a<->b, seed a. reach(min=1,max=None) returned {b} (correct: {a,b}); reach(min=2,max=None) returned {} (correct {a,b}); bounded min=1,max=4 and min=2,max=4 correctly return {a,b}. Script: scratchpad/pp/prototype/reachchk.py. The prototype follows D-29'' text literally ('max = inf uses the visited-mask closure'), so the plan's algorithm sentence contradicts its own semantics sentence for min>=1. The Rust engine was later fixed (docs/REPOSITORY-STATUS.md 'Fixed exact unbounded WALK reachability for minimum lengths above zero'), but the prototype was not and its tests do not cover it.

**Missing:** Prototype's unbounded Reach with min_len>=1 does not satisfy D-29'' semantics (only min_len 0/1-on-acyclic cases pass). Plan text D-29'' itself should be amended (visited-mask closure is only exact for min<=1 and non-seed-revisit cases).

Commands run by the auditor:
- `pytest prototype/tests -> 51 passed (all tests green; none cover unbounded min>=1 on a cycle)`
- `PYTHONPATH=. python reachchk.py -> min1/None: [1]; min2/None: []; min1/4: [0,1]; min2/4: [0,1]`

Notes: Everything else in P-003 is solidly evidenced and independently re-run. Throwaway code lives only on branch phase-p-prototype (54fe2c9).

Verifier: Agree PARTIAL. Independently reproduced Reach defect: 2-cycle a<->b seed a: min1/max None -> [b] (expected {a,b}); min2/max None -> [] ; bounded min1/4 and min2/4 -> {a,b}. Cause visible in reach.py: seeds pre-loaded into visited mask. pytest 51 passed (no test covers it). Rest of P-003 evidenced.

### P-004

**PARTIAL** — Experiments (S-02, S-03, S-05, S-04-lite, T-015-P, value split)  
Definition used: PLAN.md (v5) Part 0 lines 97-103

- met: S-02 fixed 2^31-1 hypersparse vs doubling (traversal, insert, memory, GxB_SPARSITY_STATUS)  
  Evidence: See S-02 record. Decision record docs/phase-p-decision-records/S-experiments-DECISION-RECORDS.md; rerun s02_dimension.py -> A hypersparse vs B sparse, nbytes 3,720,344 vs 2,524,456 @50k/250k
- met: S-03 transposes eager/lazy/none, adjacency and incidence  
  Evidence: See S-03 record; rerun s03_transpose.py reproduces none 5.0ms vs lazy/eager 0.02ms
- met: S-05 identified adjacency + side table vs incidence-only (memory, traversal, gather)  
  Evidence: See S-05 record; rerun reproduces Identified traversal 4-9x faster, incidence gather ~1.3x faster
- met: S-04-lite GrB_wait cost vs k pending and nnz (sparse vs hypersparse)  
  Evidence: See S-04 record; rerun s04_wait_cost.py small-scale; larger-scale follow-up (1M,10M nnz) only in committed results/s04_wait_cost.csv and the decision record, not rerun
- met: T-015-P: C harness, read-only arrays, every op we use from N threads under TSan, sparse + hypersparse, GxB_HYPER_HASH disabled and enabled, confirm GxB_OUTPUT_IS_READONLY on mutation attempts  
  Evidence: harness/t015p/t015p.c on phase-p-prototype. Rebuilt with -fsanitize=thread against Homebrew SuiteSparse 10.5.1 (header GxB_IMPLEMENTATION 10.5.1) and ran 4 configs (sparse t4, sparse t8 no-hash, hyper t8, hyper t8 no-hash): all exit 0, 0 TSan warnings, setElement on read-only -> info=-7003 GxB_OUTPUT_IS_READONLY. Limits: only FP64 PLUS_TIMES, ops = extractElement/mxv/vxm/mxm/transpose/row iteration/extractTuples (not literally 'every op we use'); the system Homebrew lib is OpenMP-built. Later (V0-SCAFFOLD-STATUS sec 32/36) TSan on the vendored OpenMP-OFF build found a real nvec_nonempty reader race the harness could not see; fixed in engine (sec 36.1) and drafted upstream (docs/upstream/suitesparse-nvec-nonempty-race.md, NOT filed).
- **NOT met**: Value split: for each golden query AND analytic, time in mxm / masked ops / LAGraph vs plain vxm  
  Evidence: prototype/experiments/value_split.py covers the 18 golden queries only; no analytics (PageRank/CC/etc.) and no LAGraph (unreachable from python-graphblas). Only literal Matrix.mxm vs vxm/mxv is bucketed; masked ops fall in 'other'. Rerun result: mxm fraction of (mxm+vxm/mxv) = 41.68% (recorded 43.6%); conservative fraction of total wall time = 5.39% (recorded 7.9%). The 'both guarded co-membership only' mxm call site means result is dominated by 2 of 18 queries, equal-weighted.

**Missing:** Value split is not the experiment specified (no analytics, no LAGraph, masked ops not counted as 'mxm/masked'); 43.6% is only on the author's chosen denominator (mxm vs vxm), 5-8% on total wall time. T-015-P covered a subset of ops/types. All Python numbers are SuiteSparse 9.4.5, not 10.5.1. Throwaway code/CSVs only on branch phase-p-prototype.

Commands run by the auditor:
- `pytest prototype/tests -> 51 passed`
- `value_split.py -> 41.68% primary / 5.39% conservative`
- `s02/s03/s05/s04 default-scale reruns -> conclusions reproduce`
- `t015p rebuilt (-fsanitize=thread) and run x4 -> PASS, no TSan banner, -7003 on mutation`

Notes: Each sub-experiment ran with real numbers; only the value split deviates from its literal text. Owner should know the headline '43.6% clears 30%' depends on excluding the 'other' bucket from the denominator.

Verifier: Agree PARTIAL. value_split.py: three buckets (mxm, vxm/mxv, other); no analytics, no LAGraph (file header admits the scoping limitation); masked ops fall in 'other'. Other sub-experiments have numbers and decision records.

### P-005

**EXTERNAL** — Users (>= 5 external users, structured interviews)  
Definition used: PLAN.md (v5) Part 0 line 104

- **NOT met**: >= 5 external users (hypergraph/network-science or knowledge-graph practitioners) run the prototype on their data  
  Evidence: No user data anywhere in repo (grep for 'interview' finds only the plan/status docs). docs/phase-p-decision-records/P006-GO-NO-GO-REPORT.md criterion 1: 'NOT MET ... P-005 was never run'. docs/REPOSITORY-STATUS.md:81 lists it as outstanding.
- **NOT met**: structured interviews: what they query, mutate, how often, single/multi-user, durability needs (answers Q-02, Q-08)  
  Evidence: None recorded. PLAN.md:180 'Q-02 Workload - answered by P-005' remains unanswered.

**Missing:** Everything: needs real external practitioners. Exit criteria 1 and 5 depend on it. v0 engineering proceeded under an explicit owner override (V0-SCAFFOLD-STATUS.md sec 0).

Commands run by the auditor:
- `grep -ril interview docs/ -> only status/plan docs`

Notes: Cannot be done by agents without fabricating validation.

Verifier: Agree EXTERNAL. No interview/user evidence in repo; grep confirms.

### P-006

**PARTIAL** — Report: go/no-go for v0 with the decision records  
Definition used: PLAN.md (v5) Part 0 line 105

- met: go/no-go for v0  
  Evidence: docs/phase-p-decision-records/P006-GO-NO-GO-REPORT.md (196 lines, 2026-09-20): verdict 'No-go on v0 funding as of this report'. Evaluated criterion-by-criterion.
- met: with the decision records  
  Evidence: References/consolidates docs/phase-p-decision-records/{P002-P003-REPORT,S-experiments-DECISION-RECORDS,T015P-REPORT}.md and docs/PHASE-P-TECHNICAL-EXECUTION-REPORT.md
- **NOT met**: (implicit) report is current and the go/no-go can actually be called  
  Evidence: Report is stale: says criterion 4 'not visible/unknown' although the value split later landed (execution report: 43.6%); says nothing of D-10' reversal (decision-log), LSM redesign (D-15'/D-16'), or the owner override. Exit criteria 1 and 5 are untestable without P-005, so a legitimate go/no-go cannot be issued; v0 was started by owner override (V0-SCAFFOLD-STATUS.md:14-37).

**Missing:** Updated report reflecting the value-split result and later decisions; a real go/no-go requires P-005.

Commands run by the auditor:
- `read P006-GO-NO-GO-REPORT.md in full`

Notes: Document exists and is honest; its verdict is NO-GO and was overridden, not satisfied.

Verifier: Agree PARTIAL. Report exists (verdict No-go) but is stale: criterion 4 'unknown' though value split later ran; no mention of D-10' reversal / D-15'-D-16' / owner override.

### S-01

**PARTIAL** — Fork/exec, multi-process, GxB_atfork_*, Python multiprocessing (fork vs spawn)  
Definition used: PLAN.v4.md:164 (unchanged in v5, PLAN.md:158). Earlier: v1:143 (+'confirm no ~/.SuiteSparse writes'), v2:191 (+'under libomp and libgomp'; 'if unsafe, document no fork after init'), superseded by v4's shorter text.

- met: Fork/exec + multi-process behaviour studied; GxB_atfork_* semantics established  
  Evidence: V0-SCAFFOLD-STATUS.md sec 33.4 (line 6068+): atfork_prepare/parent are no-ops, child makes arena malloc return NULL (vendor Source/atfork). docs/design/07 sec 3.3 line 153.
- met: Python multiprocessing fork vs spawn tested  
  Evidence: sec 33.4 scenario table: fork pool fresh/inherited db, spawn pool, import-only-then-fork, 120k-vertex stress 8/8 clean (macOS arm64, unguarded wheel). Guarded results table. These were manual scripts; crates/nodus-py/tests/*.py contain NO fork/spawn test (grep).
- met: Decision recorded  
  Evidence: docs/design/decision-log.md:S-01 row: spawn supported, fork refused; implemented as nodus.ForkUnsafeError in crates/nodus-py/src/lib.rs and a Rust-side guard (commit 7b91cd4, crates/nodus/src/database.rs, tests crates/nodus/tests/fork_process.rs).
- not checkable: Behaviour under libgomp / Linux (where fork is the multiprocessing default; v2 text)  
  Evidence: NOT TESTED: no Linux/Docker available (V0-SCAFFOLD-STATUS.md:5920-5936; design/07:186 'Linux wheels - not built'). Decision rests on library contract plus macOS evidence only; no fork failure was ever reproduced.

**Missing:** Linux/libgomp fork scenarios; automated Python fork/spawn tests in the repo.

Commands run by the auditor:
- `cargo test -p nodus -p graphblas-sys --features graphblas-sys/system --test fork_process -> real_fork_scenarios ok (1 passed)`
- `grep -in fork|spawn crates/nodus-py/tests/*.py -> no matches`

Notes: On macOS the spike is complete and the policy implemented. Called PARTIAL because Linux is exactly where the risk lives and is unmeasured (EXTERNAL part: needs a Linux runner).

Verifier: Agree PARTIAL. Re-ran cargo test -p nodus --test fork_process: real_fork_scenarios ok. No fork/spawn python tests in crates/nodus-py/tests; Linux/libgomp untested. The v4 definition in force has no Linux wording; PARTIAL chosen conservatively because Linux is where fork is the multiprocessing default.

### S-02

**DONE** — Dimension policy (D-10): fixed 2^31-1 hypersparse vs doubling capacity  
Definition used: PLAN.v4.md:168 (items: traversal vsm on sparse frontiers + mxm chains, insert throughput, memory, 32-bit index retention, GxB_SPARSITY_STATUS, decision record); moved into Phase P as P-004 / removed from v0 by PLAN.md v5 line 154. (v1:147 used 2^40; v2:195 S-02' doubling from 2^16: superseded.)

- met: traversal (vxm sparse frontier, mxm chains)  
  Evidence: prototype/experiments/s02_dimension.py; decision record table: vxm A 0.095ms vs B 0.067ms @50k; mxm 2-hop/3-hop; scales 5k,50k,1M,2M vertices. Rerun @5k and 50k reproduced.
- met: insert throughput, memory  
  Evidence: ~180k edges/s both (tie); nbytes A 3,720,344 vs B 2,524,456 @50k (rerun identical); RSS delta
- met: 32-bit index retention  
  Evidence: nbytes ratio 1.0000 between dim 2^20 and 2^31-1 at 200k nnz (rerun output)
- met: kernel format choices (GxB_SPARSITY_STATUS observed)  
  Evidence: A hypersparse at every scale, B sparse (rerun output + CSV)
- met: decision record  
  Evidence: docs/phase-p-decision-records/S-experiments-DECISION-RECORDS.md (S-02 + larger-scale follow-up); decision-log.md D-10' row: doubling (B) chosen 2026-09-20, reversing plan default

Commands run by the auditor:
- `python experiments/s02_dimension.py (5k and 50k scales) -> numbers match record`

Notes: DONE as an experiment with decision record. WARNING for plan update: PLAN.md v5 still states D-10 default 'fixed 2^31-1' (PLAN.md:~124) while the decision-log records D-10' = doubling capacity; the plan text is stale. Evidence is Python/SuiteSparse 9.4.5 and <= 2M vertices; the plan's 10-25 s resize-at-1e8 concern was never exercised (decision-log marks D-10' reversible). The 1M/2M follow-up runs were not re-executed here (memory-heavy); taken from committed CSV/record.

Verifier: Agree DONE (no numeric criterion; decision record with numbers). PLAN.md v5 still states D-10 fixed 2^31-1 whereas decision-log D-10' = doubling: plan text stale.

### S-03

**DONE** — Transposes (adjacency + incidence): eager / lazy / none  
Definition used: PLAN.v4.md:169; moved to Phase P / removed from v0 by PLAN.md v5:154. (v1:148 had 1e6-1e7 edges and vertex deletion; v2:196 added incidence.)

- met: eager/lazy/none for adjacency and incidence  
  Evidence: prototype/experiments/s03_transpose.py, results/s03_transpose.csv (24 rows: 2 kinds x 3 policies x 2 scales x 2 batch sizes). Rerun: adjacency none 5.0 ms vs lazy 0.022 ms (about 200x here), incidence none 1.2-1.9 ms vs lazy/eager 0.015-0.05 ms.
- met: decision record  
  Evidence: S-experiments-DECISION-RECORDS.md S-03; decision-log D-08 row: lazy confirmed. Rust realisation: V0-SCAFFOLD-STATUS sec 28 (D-08 per-level lazy cached transpose).

Commands run by the auditor:
- `python experiments/s03_transpose.py -> lazy/eager steady-state ~100x+ faster than none; rebuild cost tracks nnz`

Notes: Gaps vs richer wordings (not in the v4 task text): only REVERSE traversal timed (forward not measured); memory cost of the transpose not in the S-03 table (later measured in Rust: transpose 1.74-2.19x, docs/lane-notes/real-datasets.md); vertex-deletion cost (v1 wording) not measured; max scale 500k edges (v1 asked 1e6-1e7). design/08-phase-p.md line 'traversal both directions, memory, invalidation cost' is slightly more than was measured. Judged DONE against the v4/v5 text; flip to PARTIAL if owner wants design/08's metric list enforced.

Verifier: Agree DONE.

### S-04

**SUPERSEDED** — Fold-policy measurement (wait curves, in-place fold rate, delta+ reads, delta- recheck) / S-04-lite  
Definition used: Full S-04: PLAN.v4.md:234 (Part II coarse, 3 w), earlier v1:162, v2:213 S-04', v3:144 S-04''. Phase-P slice 'S-04-lite' = PLAN.md (v5) line 101 (GrB_wait cost vs k and nnz, sparse vs hypersparse). Full S-04 superseded by decision-log D-15'/D-16' (2026-09-21).

- met: S-04-lite: GrB_wait cost vs k pending and nnz, sparse vs hypersparse  
  Evidence: prototype/experiments/s04_wait_cost.py + results/s04_wait_cost.csv (80 rows), decision record 'S-04-lite' incl. larger-scale follow-up to nnz=1e7: hypersparse slope vs nnz 0.25-0.44 (original 0.77-0.91 RETRACTED), sparse 0.09-0.23, 3-5x jump when k approaches ~10% of nnz. Small-scale rerun reproduced the original (misleading) 0.88 slope; large-scale not rerun.
- not checkable: Full S-04: in-place vs copy fold rate, delta+ composed reads, delta- column recheck, optional blocked prototype  
  Evidence: Not built as specified. decision-log.md:76-77,88: D-15 (Base + delta+/delta-) and D-16 (fold policy) WITHDRAWN 2026-09-21 in favour of D-15'/D-16' LSM immutable levels; 'S-04-lite's finding no longer bears on the design since the write path has no GrB_wait-heavy fold'. Replacement measurements: docs/measurements/maintenance/* and REPOSITORY-STATUS.md (EveryCommit p50 7.3 ms vs tiered p50 0.21 ms, 1M-edge relation).

Commands run by the auditor:
- `python experiments/s04_wait_cost.py (default small scales) -> slopes 0.02-0.20 vs k; hypersparse vs nnz 0.43-0.88 (matches the original, later-retracted record)`

Notes: SUPERSEDED applies to the full S-04 (design it measured no longer exists). S-04-lite is
DONE (with a self-retraction). PLAN.md v5 never mentions D-15'/D-16' (only decision-log and
design/06 do) so PLAN.md text for Part II is stale.

Verifier: Agree. Full S-04 SUPERSEDED by decision-log D-15'/D-16' (Superseded table + rows ~76-77); S-04-lite (counted under P-004) is done. Decision.

### S-05

**DONE** — Binary edges as 2-role incidence vs Identified adjacency + side tables  
Definition used: PLAN.v4.md:170 (memory, traversal, gather); moved to Phase P / removed from v0 by PLAN.md v5:154. (Introduced in v2:197.)

- met: memory  
  Evidence: results/s05_representation.csv: incidence nbytes 1,049,312 (8k/20k) and 8,389,344 (40k/150k) flat; Identified matrix 60 KB-3.6 MB + side-table entry counts (counts, not bytes; Python dict overhead not weighed). Later Rust-side measurement: Identified ~274-405 B/edge heap vs structural ~10 B/edge (docs/lane-notes/real-datasets.md table).
- met: traversal  
  Evidence: rerun: Identified fwd 0.25-0.57 ms vs incidence 5.2 ms at 40k/150k (4-9x); reverse parity on simple graphs
- met: gather  
  Evidence: rerun: incidence 11.4-11.8 ms vs Identified 13.6-15.5 ms at 800 vertices (~1.2-1.3x)
- met: decision record  
  Evidence: S-experiments-DECISION-RECORDS.md S-05: NO clean winner, keep both; decision-log D-06 row (also records that 'tag bit 63' collides with D-05 and was replaced by side-table counts).

Commands run by the auditor:
- `python experiments/s05_representation.py -> trade-off reproduced (4 datasets)`

Notes: Result contradicts the plan's expectation that S-05 may replace Identified; scale only <=150k edges in Python (record itself asks for 1e6+ in Rust before deleting Identified). Judged DONE as a measured decision with numbers; Rust-scale confirmation was partly supplied by T-085/real-datasets runs.

Verifier: Agree DONE, borderline: Python 'memory' axis is matrix nbytes + side-table ENTRY COUNTS (not bytes); decision record says neither dominates and asks Rust-scale confirmation; Rust bytes/edge later measured (docs/lane-notes/real-datasets.md). Kept DONE as a decision with numbers on all three named axes; owner should know the caveat.

### T-001

**DONE** — Workspace (graphblas-sys, graphblas, nodus-core, nodus-store, nodus-algo, nodus, nodus-py)  
Definition used: PLAN.v4.md:146 (unchanged in v5:158); v1:130 'compiles empty, cargo build green'

- met: Cargo workspace with the 7 named crates  
  Evidence: Cargo.toml:3-14 lists all 7 plus nodus-oracle, nodus-gql, nodus-bench (superset; extra crates are later tasks). Each has Cargo.toml + src.
- met: builds (v1 acceptance: cargo build green)  
  Evidence: cargo build --workspace --features graphblas-sys/system -> Finished dev profile; all 10 crates compiled

Commands run by the auditor:
- `cargo build --workspace --features graphblas-sys/system -> Finished`

Notes: Built against system SuiteSparse 10.5.1 (the worktree lacks the vendored submodule). Workspace has extra crates beyond the plan's list; judged by intent.

Verifier: Agree DONE. Re-ran cargo build --workspace --features graphblas-sys/system -> Finished; 10 members in Cargo.toml (superset of 7).

### T-002

**EXTERNAL** — cargo-deny / cargo-about gate; NC crate on a test branch fails CI  
Definition used: PLAN.v4.md:147 (unchanged v5)

- met: cargo-deny gate configured (D-01 allow-list)  
  Evidence: deny.toml; `cargo deny check` -> advisories ok, bans ok, licenses ok, sources ok (run in worktree)
- met: cargo-about notice inventory  
  Evidence: about.toml/about.hbs; `cargo about generate about.hbs` -> 1402-line notice generated; NOTICE file + ci/check-notice.sh + .github/workflows/notice.yml
- met: NC crate on a test branch fails the gate  
  Evidence: Run locally: `cargo add suitesparse_graphblas_sys -p nodus-core` then `cargo deny check licenses` -> 'error[rejected] ... license = "CC-BY-NC-4.0" ... licenses FAILED'; reverted (git checkout of Cargo.toml/Cargo.lock), re-run -> 'licenses ok'. Same result recorded in V0-SCAFFOLD-STATUS.md sec 2.
- not checkable: ...fails CI  
  Evidence: .github/workflows/ci.yml:100-116 job `deny` runs `cargo deny check`; actionlint clean. No git remote is configured (git remote -v empty) and no workflow has ever run on a runner (docs/lane-notes/ci.md 'Nothing here has run on a runner').

**Missing:** A CI run proving the gate fails the build (needs a remote + runner).

Commands run by the auditor:
- `cargo deny check -> all ok`
- `cargo add NC crate + cargo deny check licenses -> FAILED (as required); reverted -> ok`
- `cargo about generate -> 1402 lines`
- `actionlint -> clean (rc 0)`

Notes: All repo-side work is done and the gate demonstrably rejects an NC licence locally; only the literal 'fails CI' is unverifiable here. If the owner treats local gate behaviour as the acceptance, this is DONE.

Verifier: Agree EXTERNAL. Re-ran cargo deny check -> advisories/bans/licenses/sources ok; ci.yml job 'deny' present (lines 99-116); git remote -v empty, ci.md: 'Nothing here has run on a runner'. Repo-side work complete; only literal 'fails CI' unobservable.

### T-003

**EXTERNAL** — CI matrix (Linux gcc/clang x86-64, Linux aarch64, macOS arm64; ASan/UBSan for C; Miri for pure-Rust)  
Definition used: PLAN.v4.md:148 (unchanged v5)

- not checkable: Linux x86-64 gcc + clang  
  Evidence: .github/workflows/ci.yml:35-40 matrix legs written; never executed
- not checkable: Linux aarch64  
  Evidence: ci.yml:41-42 (ubuntu-24.04-arm) written; never executed
- not checkable: macOS arm64  
  Evidence: ci.yml:43-44 (macos-14) written; not run on a runner. Local equivalent only: cargo build + tests on this macOS arm64 machine (see notes).
- not checkable: ASan/UBSan for the C build  
  Evidence: ci.yml `asan` (172-203, Linux aarch64 only; other ASan/TSan in concurrency.yml) and `ubsan` (206-240, 3 OS) jobs + ci/sanitizers.sh + build.rs GRAPHBLAS_SANITIZE=thread|address|undefined (build.rs:42-62). Local runs were recorded in status doc sec 32/36/44 (claims, not re-run: vendored GraphBLAS missing in this worktree).
- not checkable: Miri for pure-Rust crates  
  Evidence: ci.yml `miri` (150-169) + ci/miri.sh; audit 8.2 in docs/unsafe-audit.md claims 68 Miri tests passed locally; not re-run here (needs vendored build script).
- **NOT met**: all jobs green  
  Evidence: No remote configured; docs/lane-notes/ci.md: 'Nothing here has run on a runner ... Unobserved: Linux branch of build-wheel.sh, libomp-dev+clang on ubuntu-24.04, ASan on Linux aarch64, Miri on Linux, the ubuntu-24.04-arm label.'

**Missing:** Execution on runners; Linux results.

Commands run by the auditor:
- `actionlint (no args, all workflows) -> clean rc=0`
- `cargo test --workspace --features graphblas-sys/system -- --test-threads=1 (macOS arm64, system GraphBLAS 10.5.1) -> 386 passed, 1 FAILED, 7 ignored before cargo aborted (no --no-fail-fast): nodus-gql tests/conformance_matrix.rs:214 refused_constructs_are_typed_errors_pointing_at_the_construct fails because the matrix still lists constructs (path variables, OR/NOT in WHERE, COUNT(DISTINCT), etc.) `

Notes: Workflows are written and lint-clean; none has ever run. Several deviations recorded in lane-notes/ci.md (clippy not -D warnings; bindings snapshot gated separately; ASan only aarch64). Local finding: main's own test suite is not fully green on this machine (stale GQL conformance matrix expectations, crates/nodus-gql/tests/conformance_matrix.rs:214), which any green-CI claim must account for.

Verifier: Agree EXTERNAL. Workflows written, never run. Independently re-ran: cargo test -p nodus-gql --test conformance_matrix FAILS (1 failed: refused_constructs_are_typed_errors_pointing_at_the_construct; matrix lists constructs as refused that are now implemented) - main's test suite is not green locally.

### T-004

- met: CONTRIBUTING.md covers decision records  
  Evidence: CONTRIBUTING.md:30-43 points to docs/design/decision-log.md; no template file exists (no docs/decisions/ dir; grep 'template' finds nothing)
- **NOT met**: CONTRIBUTING.md covers unsafe rules  
  Evidence: CONTRIBUTING.md:54-60 literally says 'Not yet written - there is no Rust code yet (v0 is unfunded...). This section will be filled in as part of T-004 once v0 starts'. This is false today (10-crate Rust workspace). De-facto rules exist elsewhere: Cargo.toml:27-29 lints (unsafe_op_in_unsafe_fn deny, undocumented_unsafe_blocks warn) and docs/unsafe-audit.md (T-087), but are not in CONTRIBUTING.

**Missing:** unsafe rules section (stale placeholder); intro paragraph is also stale (says 'currently in Phase P ... Rust code none, v0 unfunded', refers to prototype/ and harness/ which are not on main). Optional: decision-record template. CLA.md is an unreviewed draft saying not to require signature, contradicting CONTRIBUTING.

Commands run by the auditor:
- `read CONTRIBUTING.md (69 lines), ls docs/decisions -> absent, grep template -> none`

Notes: Easy to finish but currently contradicts reality.

Verifier: Agree PARTIAL. CONTRIBUTING.md:54-60 'unsafe code rules' says 'Not yet written - there is no Rust code yet' (verified by reading); intro stale.

### T-005

**PARTIAL** — Benchmark harness + dataset fetcher (SNAP, LDBC Graphalytics, MatrixMarket, HIF)  
Definition used: PLAN.v4.md:150 (unchanged v5); depends on T-025. (v1:134 asked criterion + CSV results under bench/results/: superseded.)

- met: Benchmark harness  
  Evidence: crates/nodus-bench (6270 lines src): memory/split/readpath/gen/load/checkpoint/quick commands. `cargo test -p nodus-bench -p graphblas-sys --features graphblas-sys/system` -> nodus-bench 44 passed; `nodus-bench quick` produced the 4-kind memory table.
- met: Dataset fetcher: SNAP  
  Evidence: scripts/fetch-real-datasets.sh (ca-GrQc, soc-Epinions1, web-Google, soc-LiveJournal1); loader crates/nodus-bench/src/load.rs:364 load_snap
- met: Dataset fetcher/loader: MatrixMarket  
  Evidence: fetch script pulls roadNet-CA.mtx (SuiteSparse collection); load.rs:142 load_matrix_market
- met: Dataset fetcher/loader: HIF  
  Evidence: fetch script downloads 3 HIF example files; load.rs:195 load_hif
- **NOT met**: Dataset fetcher: LDBC Graphalytics  
  Evidence: No Graphalytics fetcher or loader anywhere (grep -ril graphalytics outside docs/PLAN.v*.md -> none). docs/lane-notes/real-datasets.md: 'Nothing here is LDBC SNB: LDBC was not run.'

**Missing:** LDBC Graphalytics fetcher/loader (and no LDBC runs). Real-dataset measurements in docs/measurements/real-datasets/. Fetch URLs were not exercised here (network); dataset provenance unverified (REPOSITORY-STATUS.md 'Dataset provenance').

Commands run by the auditor:
- `cargo test -p nodus-bench -p graphblas-sys --features graphblas-sys/system -> 44 passed, 0 failed`
- `./target/debug/nodus-bench quick -> table of 4 relation kinds`

Notes: Harness itself is substantial and well exercised; one of four named dataset families is absent.

Verifier: Agree PARTIAL. Re-ran cargo test -p nodus-bench: 44 passed. fetch-real-datasets.sh + load.rs:142/195/364 cover MatrixMarket/HIF/SNAP. grep -rli graphalytics (excluding target/.git) matches only PLAN.v1/v2/v4: no LDBC Graphalytics fetcher.

### T-006

In v5: removed from v0 and replaced by P-001 (PLAN.md:154 'T-006 (-> P-001)').

Commands run by the auditor:
- `read PLAN.md:154, P001 reports, REPOSITORY-STATUS.md:82`

Notes: Status SUPERSEDED by P-001 (named in PLAN.md v5). See P-001 for the real status (PARTIAL).

Verifier: Agree SUPERSEDED by P-001 (PLAN.md:154).

### T-010

**PARTIAL** — graphblas-sys: vendored GraphBLAS 10.5.1 submodule, CMake in build.rs, bindgen allow-list, system feature  
Definition used: PLAN.v4 section I.2 WS1 (text: 'submodule @ v10.5.1, CMake in build.rs, bindgen allow-list, system feature . 2 . T-001'; v4 states no acceptance clause). v5 lists T-010 as unchanged. Acceptance clause inherited from PLAN.v2 WS1 / PLAN.v1 T-010: 'init/finalize round-trip on all CI targets' (v1: 'GrB_init/GrB_finalize round-trip test; builds on all CI targets'); v3 says 'T-010-T-014 ... unchanged' and 'unchanged tasks keep their v2 definitions'.

- met: submodule @ v10.5.1  
  Evidence: .gitmodules (path vendor/GraphBLAS, branch = v10.5.1, shallow); `git ls-tree HEAD vendor/GraphBLAS` -> gitlink afbe9aaefe5df7632ca82b478d65d0f6c1e14db0; vendor/GraphBLAS/Include/GraphBLAS.h:290-292 = MAJOR 10 MINOR 5 SUB 1 (read from the main checkout's populated submodule). That the commit is exactly the upstream v10.5.1 tag could not be checked offline (docs/V0-SCAFFOLD-STATUS.md section 3 claims it).
- met: CMake in build.rs  
  Evidence: crates/graphblas-sys/build.rs:195 link_vendored(), cmake::Config with GRAPHBLAS_USE_JIT=OFF (build.rs:248), GRAPHBLAS_COMPACT=OFF, BUILD_SHARED_LIBS=ON. RAN: I copied the submodule sources into this worktree and ran `cargo test -p graphblas -p graphblas-sys` (vendored path, no system feature): build finished in 2m00s, 'vendored GraphBLAS OpenMP ON (libomp prefix: /opt/homebrew/opt/libomp)', all tests passed.
- met: bindgen allow-list  
  Evidence: crates/graphblas-sys/build.rs (allowlist_function / allowlist_var entries, e.g. :430 GrB_init, :516 GxB_Container_new, :518 GxB_load_Matrix_from_Container); wrapper.h; src/bindings_generated.rs 2107 lines.
- met: system feature  
  Evidence: crates/graphblas-sys/Cargo.toml `system = []`; build.rs:179 link_system() (hard-coded default /opt/homebrew/Cellar/suite-sparse/7.14.1 unless GRAPHBLAS_SYSTEM_INCLUDE/LIB set). RAN: `cargo test -p graphblas -p graphblas-sys --features graphblas-sys/system` -> graphblas 41 passed, jit_off 1, matrix_ffi_roundtrip 1, bindings_up_to_date 1, openmp_probe 1, all ok. The Homebrew suite-sparse 7.14.1 bundles GraphBLAS 10.5.1 (header 10/5/1).
- **NOT met**: (inherited v2/v1 acceptance) GrB_init/GrB_finalize round-trip test  
  Evidence: No test calls GrB_finalize: `grep -rn GrB_finalize crates` finds it only in the build.rs allow-list and in a doc comment at crates/graphblas/src/lib.rs:47-51 saying the safe core deliberately never calls it. crates/graphblas/tests/matrix_ffi_roundtrip.rs exercises init + a matrix, not a finalize round trip.
- not checkable: (inherited v2/v1 acceptance) builds on all CI targets  
  Evidence: Only macOS arm64 was built here. .github/workflows/ci.yml has 8 test legs (Linux x86-64 gcc/clang, Linux aarch64, macOS arm64, OpenMP on/off) but its own header says 'NOT RUN: written on a machine with no GitHub runner'; ci/README.md and docs/REPOSITORY-STATUS.md ('No remote or runner is configured here') agree. EXTERNAL.

**Missing:** (1) No GrB_init/GrB_finalize round-trip test (finalize is never called by design). (2) No evidence the build works on Linux x86-64 / Linux aarch64 / any CI target besides local macOS arm64: needs a GitHub runner or Linux hosts (EXTERNAL). (3) The submodule commit's equality with the upstream v10.5.1 tag is asserted in docs but was not independently checked (header version 10.5.1 is confirmed).

Commands run by the auditor:
- `cargo test -p graphblas -p graphblas-sys --features graphblas-sys/system -> 41 + 1 + 1 + 1 + 1 tests ok, 0 failed`
- `cargo test -p graphblas -p graphblas-sys (vendored build from copied submodule sources) -> built in 2m00s, 41 + 1 + 1 + 1 + 1 ok (openmp_probe: library_reports_openmp_present_when_built_with_it)`
- `grep -n 'define GxB_IMPLEMENTATION_' vendor/GraphBLAS/Include/GraphBLAS.h -> 10 / 5 / 1`
- `grep -rn GrB_finalize crates -> no call sites`

Notes: Judged by intent: the engine, not just the scaffold, links the vendored library (docs/V0-SCAFFOLD-STATUS.md section 3 and my build). Status is PARTIAL only because the inherited acceptance text names a finalize round trip and all-CI-target builds, neither of which is evidenced. If the owner reads the v4 text (which has no acceptance clause) as authoritative, the local-macOS part of T-010 is done.

Verifier: Re-ran cargo test -p graphblas -p graphblas-sys --features graphblas-sys/system: all pass. Confirmed no GrB_finalize call site (only allow-list + lib.rs:47-51 doc). Agree PARTIAL: finalize round-trip and all-CI-target builds are not evidenced (the latter EXTERNAL).

### T-011

**DONE** — Committed bindings + regeneration diff check  
Definition used: PLAN.v4 section I.2 WS1 ('Committed bindings + regeneration diff check . 0.5 . T-010'); v1/v2 wording identical in substance (v1: 'add a CI check that regenerating yields no diff'); unchanged in v5.

- met: Committed bindings  
  Evidence: crates/graphblas-sys/src/bindings_generated.rs (2107 lines, header 'automatically generated by rust-bindgen 0.71.1').
- met: Regeneration diff check  
  Evidence: crates/graphblas-sys/tests/bindings_up_to_date.rs:30 `generated_bindings_match_committed_snapshot` (regenerates into OUT_DIR, compares ignoring the bindgen header). RAN: passes with the system feature and with the vendored build (both build modes produce identical bindings). MUTATION CHECK: appended one line to bindings_generated.rs, re-ran -> test FAILED with 'bindings_generated.rs is stale', then restored the file with git checkout (git status clean).
- not checkable: (v1) CI check wiring  
  Evidence: .github/workflows/ci.yml job `bindings` (macOS gates, Linux informational via continue-on-error) runs the test; never executed on a runner (EXTERNAL). Not part of the v4 text.

Commands run by the auditor:
- `cargo test -p graphblas-sys --features graphblas-sys/system --test bindings_up_to_date -> ok`
- `same test in the vendored build -> ok`
- `append a line to bindings_generated.rs and re-run -> FAILED (stale), then git checkout restores`

Notes: DONE on the in-force v4 text. The CI job that would run this on a runner has never run, and its own YAML says the Linux leg is only informational because bindgen output may be platform-dependent (the snapshot was generated on macOS).

Verifier: Re-ran bindings_up_to_date: passes. Test regenerates and compares. Agree DONE on v4 text; CI wiring never run on a runner (EXTERNAL, not part of v4 text).

### T-012

**PARTIAL** — Safe core: Context, type markers, Matrix/Vector/Scalar, Drop, Send  
Definition used: PLAN.v4 section I.2 WS1 ('Safe core: Context, type markers, Matrix<T>/Vector<T>/Scalar<T>, Drop, Send . 2 . T-010 . leak-free under ASan/valgrind'); more detailed v1 text consulted for intent (init/finalize once, JIT off, GrB_error string, 11 built-in types, Send not Sync, 'every GrB_Info != success becomes Err'). v5: unchanged.

- met: Context (init once, JIT off)  
  Evidence: crates/graphblas/src/lib.rs:53 ensure_init() (std::sync::Once, GrB_init NONBLOCKING), :65-95 runtime GxB_JIT_C_CONTROL=OFF, :127 Context::new. RAN tests/jit_off.rs context_init_turns_the_runtime_jit_off -> ok.
- not checkable: type markers  
  Evidence: crates/graphblas/src/lib.rs:550-553: GraphBlasType implemented for bool, f64, i64, i32 only (4 types). PLAN.v1 T-012 asked for 'the 11 built-in types'; v4 states no number. Intent (typed markers) met for the types the engine uses; breadth not.
- met: Matrix<T>/Vector<T>/Scalar<T> with Drop and Send (not Sync)  
  Evidence: lib.rs:571, 805, 955 `unsafe impl Send`; Drop at :784, :937, :997; no Sync impl for the owned types. Tests: tests::matrix_new_set_wait_nvals_roundtrip, vector_new_size_and_wait, scalar_new_and_drop etc. (41 lib tests pass).
- met: every GrB_Info != success becomes an Err (v1 acceptance)  
  Evidence: lib.rs:34 check(); GraphBlasError(pub GrB_Info) at lib.rs:21. Note it carries only the code, NOT the GrB_error() string v1 asked for (GraphBlasError Display prints the enum only).
- **NOT met**: leak-free under ASan/valgrind  
  Evidence: No committed leak test. ci/sanitizers.sh sets ASAN_OPTIONS=detect_leaks=0 (line 57); on macOS LeakSanitizer is unavailable and ASan instruments only the C side; valgrind not installed; the Linux ASan CI leg (ci.yml `asan`, aarch64) has never run. My own ad-hoc check: macOS `leaks --atExit` over the 41 graphblas unit tests (system libgraphblas) reported '205 nodes malloced for 16 KB ... 0 leaks for 0 total leaked bytes'. That is real evidence but not the ASan/valgrind run the plan names, not committed, and not repeated for the vendored OpenMP build (leaks tool could not load its @rpath).

**Missing:** (1) A leak test under ASan/LSan or valgrind that is committed and runs somewhere (the only ASan with leak detection would be Linux CI, never run). (2) Only 4 of the 11 built-in GraphBLAS types have a marker (v1 text). (3) The GrB_error string is not captured in the error type (v1 text). (4) GrB_finalize is never called (deliberate).

Commands run by the auditor:
- `cargo test -p graphblas --features graphblas-sys/system -> 41 passed`
- `leaks --atExit -- <graphblas unit-test binary> --test-threads=1 -> 41 tests ok; 205 nodes malloced for 16 KB; 0 leaks`

Notes: The functional core is clearly built and tested. Marked PARTIAL, not DONE, because the stated acceptance (leak-freedom under ASan/valgrind) has no committed or runner-executed evidence. docs/unsafe-audit.md reports '0 memory leaks' only for Miri on pure-Rust crates, which cannot see the FFI.

Verifier: Confirmed only 4 GraphBlasType impls (bool,f64,i64,i32) at lib.rs:551-554; ci/sanitizers.sh:57 sets detect_leaks=0; no committed leak test. Agree PARTIAL.

### T-013

**PARTIAL** — GraphBLAS ops surface  
Definition used: PLAN.v4 section I.2 WS1 ('Ops surface (descriptors; built-in ops/monoids/semirings incl. positional; mxm/mxv/vxm; eWise; apply; select; reduce; assign/extract; transpose; element ops; build; extractTuples; resize; wait; dup; clear; sparsity controls) . 3-5 . T-012 . per-op tests'). v1 text consulted for element-op list (setElement/removeElement/extractElement) and eWiseUnion; v5 unchanged.

- met: descriptors  
  Evidence: crates/graphblas/src/descriptor.rs; tests descriptor::tests::predefined_transpose_descriptors_are_distinct_nonnull_handles, owned_descriptor_new_and_set_mask_structural pass.
- met: built-in ops/monoids/semirings incl. positional  
  Evidence: crates/graphblas/src/ops.rs (Semiring/Monoid/BinaryOp/UnaryOp/IndexUnaryOp constructors; a curated subset, not the catalogue); test ops::tests::mxm_min_firsti_positional_semiring passes.
- met: mxm/mxv/vxm; eWise; apply; select; reduce; assign/extract; transpose (each with a hand-computed per-op test)  
  Evidence: ops.rs:167 mxm, :194 mxv, :219 vxm, :303-379 eWise, :404 apply, :429 select, :454 reduce_to_scalar, :478 transpose, :502 assign, :531 extract. 10 tests in ops::tests (ops.rs:850+) all pass: mxm_plus_times_fp64_matches_hand_computed_matmul, mxm_lor_land_bool_two_step_reachability, mxm_min_firsti_positional_semiring, vxm_and_mxv_agree_via_transpose, ewise_mult_and_add_semiring, apply_ainv_negates_every_entry, select_offdiag_drops_the_diagonal, reduce_to_scalar_sums_all_entries, transpose_swaps_rows_and_cols, extract_and_assign_a_submatrix.
- not checkable: element ops (set/remove/extract), build, extractTuples, resize, wait, dup, clear, sparsity controls  
  Evidence: lib.rs:589 set_element, :635 extract_element, :649 build, :662 extract_tuples, :673 resize, :680 clear, :687 dup, :598 wait (MATERIALIZE only), :703 set_sparsity_control, :720 sparsity_status; tests matrix_build_then_extract_tuples_roundtrip, matrix_resize_clear_dup, matrix_sparsity_control_and_status pass. NO removeElement: crates/nodus-core/src/relation.rs:42 and hyper_relation.rs:73 document 'No GrB_Matrix_removeElement binding'; build.rs allow-list has none. v4's generic 'element ops' is satisfied only partially (v1 explicitly listed removeElement). wait() has no COMPLETE mode.
- **NOT met**: per-op tests (every op)  
  Evidence: No unit test in crates/graphblas for the vector-side and mixed ops: vector_ewise_add_binaryop, vector_ewise_mult_binaryop, vector_apply, vector_assign, vector_assign_scalar, vector_extract_indices, vector_select, vector_reduce_to_scalar, matrix_reduce_to_vector (reduce to vector), mxv_mixed, vxm_mixed, mxv_published, vxm_published (ops.rs:249-827). They are used by nodus-algo (analytics.rs, hyper_analytics.rs, expand_rows.rs) and nodus-core (level.rs); I did not run those suites for this record, so their indirect coverage is unassessed.

**Missing:** Direct per-op tests for ~13 vector/mixed/reduce-to-vector functions; removeElement; eWiseUnion (v1 only); wait(COMPLETE); GrB_ALL sentinel for assign/extract (ops.rs doc); type coverage of 4 of 11 built-in types.

Commands run by the auditor:
- `cargo test -p graphblas --features graphblas-sys/system -> 41 passed (ops::tests 10, tests:: 9, descriptor 2, container 15, context_thread 5)`
- `grep -rn 'ops::vector_\|matrix_reduce_to_vector' crates -> callers only in nodus-algo/nodus-core, no graphblas-level tests`

Notes: Core matrix ops are real and verified against hand-computed results. PARTIAL because the acceptance says per-op tests and an explicit part of the op list (removeElement in the v1 wording; vector ops in practice) lacks them.

Verifier: Confirmed vector_* / matrix_reduce_to_vector functions exist (ops.rs:621-827) with no tests in crates/graphblas; no removeElement anywhere outside bindings. Agree PARTIAL.

### T-014

**PARTIAL** — Bulk I/O: GxB_Container load/unload (32/64-bit), iterators  
Definition used: PLAN.v4 section I.2 WS1 ('Bulk I/O: GxB_Container load/unload (32/64-bit), iterators . 1.5 . T-012 . round-trip proptest'). v1 text (serialize/deserialize, CSR/CSC/COO, GxB_Iterator wrappers) is older and narrowed by v2/v4. v5 unchanged (but v5's T-019'' 'replaces the iterator shim').

- met: GxB_Container load/unload  
  Evidence: crates/graphblas/src/container.rs: publish() :1386 (unload into container, reload read-only), PublishedMatrix::unpublish() :1227, CsrArena/IndexArray/RawArray; tests unpublish_round_trips_to_the_same_entries, publish_unpublish_publish_reuses_the_same_arrays (same Ap/Ah/Ai/Ax addresses after a cycle) pass. Also used for checkpoint load (from_csr, container tests from_csr_*) - all pass.
- met: 32/64-bit indices  
  Evidence: container.rs IndexArray enum (U32/U64); test huge_dimensions_produce_real_64_bit_indices (2^40 dims -> as_u64_slice is Some) passes; small matrices cover the 32-bit path.
- not checkable: iterators  
  Evidence: No GxB_Iterator wrapper exists (grep GxB_Iterator in crates/graphblas -> nothing). docs/V0-SCAFFOLD-STATUS.md section 7 states the arena `rows(slot)` accessor replaced iterators, consistent with v5's T-019'' 'replaces the iterator shim'. Judged by intent: row iteration over a published matrix is available as direct Rust slice reads; literal GxB_Iterator wrapping was dropped.
- **NOT met**: round-trip proptest  
  Evidence: container::tests::round_trip_property_build_unload_reload_extract_tuples (container.rs:1699) is a fixed 4-entry 20x20 f64 example, not property-based. No proptest/quickcheck dependency anywhere (`grep proptest crates/*/Cargo.toml` only hits a comment in nodus-oracle/Cargo.toml saying a hand-rolled generator is used instead). Randomised coverage exists only indirectly via nodus-oracle differential tests, which I did not run for this record.

**Missing:** A randomised (proptest-style) round-trip test of random sparse matrix -> container -> matrix -> container, as the acceptance literally states; literal GxB_Iterator wrappers were dropped by design (documented, treat as superseded in intent). serialize/deserialize (v1/v2 wording) is absent but no longer in the v4 text.

Commands run by the auditor:
- `cargo test -p graphblas --features graphblas-sys/system -> container::tests 15 pass incl. round_trip_property_build_unload_reload_extract_tuples, huge_dimensions_produce_real_64_bit_indices`
- `grep -rn 'proptest' crates/*/Cargo.toml -> comment only`

Notes: The mechanism is solid and heavily used downstream; the literal acceptance 'proptest' is not met, hence PARTIAL.

Verifier: Confirmed container.rs:1699 test is a fixed example and no proptest dependency. Agree PARTIAL.

### T-015

**DONE** — Immutability / shared-read audit; shrunk to Rust-side TSan re-run  
Definition used: v5 delta (PLAN.md section I.2: 'T-015 shrinks to the Rust-side TSan re-run (0.5 w)'; the C-harness half moved to Phase P as T-015-P, recorded separately below). Prior definitions: v1 (10^6 reads under TSan/ASan + a demonstration that read-while-write races), v2 (N threads, gate for D-14, fallback dup), v3 T-015'' (source read of GB_wait.c / GB_hyper_hash_build.c; sparse + hypersparse TSan test; fallback RwLock), v4 T-015 ((a) source audit of wait/hyper-hash, (b) N threads x all ops + iterators, sparse and hypersparse, (c) decision record). v5 overrides to the Rust-side TSan re-run.

- met: Rust-side TSan re-run (v5)  
  Evidence: ci/sanitizers.sh thread off|on runs the crates/graphblas/tests/openmp_hazard.rs probes plus two nodus-core concurrency tests (snapshot::tests::readers_share_one_arc_snapshot_concurrent_graphblas_accessors_are_correct, ...concurrent_first_column_reads_build_each_transpose_once...) with the vendored C compiled -fsanitize=thread and Rust -Zsanitizer=thread -Zbuild-std. Recorded results docs/V0-SCAFFOLD-STATUS.md section 32.2 (OpenMP-OFF: FAIL, real race in GB_nvec_nonempty_update/_set) and section 36.3 (after the fix at container.rs count_nonempty_vectors :813 / from_arena: 0 reports, rc=0 on all probes, OpenMP ON and OFF; control run with the fix reverted reproduces the 5 + 2 reports). RE-RUN HERE: see evidence_commands_run (ci/sanitizers.sh thread off).
- met: Concurrent-read tests of one published sparse and one hypersparse matrix with every op the engine uses (v4 (b), Rust level)  
  Evidence: container::tests::published_matrix_is_sync_concurrent_reads_are_correct_sparse and ..._hypersparse (container.rs:1976, :2037): 8 threads x 50/25 iterations x extractElement/rows/mxv/vxm/transpose/mxm/nvals against hand-computed values on one Arc<PublishedMatrix>; both pass here (non-sanitised run). These are not among the 6 tests ci/sanitizers.sh runs under TSan.
- met: Source audit + decision record (v4 (a)/(c))  
  Evidence: docs/V0-SCAFFOLD-STATUS.md section 36.1 (reads GB_wait.c:134, GB_wait.h:79 GB_will_wait, GB_load_from_container.c:64, GB_hyper.h) and docs/design/decision-log.md D-32''/D-33'' ('Decided'); docs/phase-p-decision-records/T015P-REPORT.md (status 'proposed').
- not checkable: Linux / CI execution of the TSan gate  
  Evidence: ci.yml/concurrency.yml sanitizer jobs have never run on a runner (ci/README.md: 'No Linux execution has yet verified this'). Only macOS arm64 evidence exists. EXTERNAL for the Linux half.
- not checkable: iterators under TSan (v4 (b))  
  Evidence: No GxB_Iterator exists in the engine any more (see T-014); not applicable after the v5 change.

**Missing:** Nothing against the v5 text. Caveats: macOS arm64 only (Linux TSan unrun, EXTERNAL); the two nodus-core TSan tests + 4 probes are a narrower op set than 'all ops'; the real race was only found because the C library was instrumented, and the earlier Phase-P 'clean' (T-015-P) ran against an uninstrumented library (see T-015-P).

Commands run by the auditor:
- `ci/sanitizers.sh thread off (nightly, -Zsanitizer=thread -Zbuild-std, vendored C built -fsanitize=thread, OpenMP off) -> 'sanitizer gate (thread, OpenMP=off): PASS': build-only rc=0; 4 openmp_hazard probes rc=0 reports=0; 2 nodus-core concurrency tests rc=0 reports=0; 'reports whose stacks name our code: none'. This is the configuration that failed (5+2 reports) before the section 36 fix. OpenMP-O`
- `cargo test -p graphblas --features graphblas-sys/system -> container::tests::published_matrix_is_sync_concurrent_reads_are_correct_{sparse,hypersparse} ok`

Notes: Status is DONE on the v5 definition because the TSan gate was actually executed here (see command result) and the earlier failure was fixed with a control run on record. If the owner wants the stronger v4 reading (all ops incl. Linux), downgrade to PARTIAL/EXTERNAL.

Verifier: Plan v5 line 154 confirms the shrunk scope (Rust-side TSan re-run). Cited tests exist (container.rs:1976/2037, snapshot.rs:1091/5115). Auditor's recorded macOS arm64 OpenMP-off TSan PASS accepted; I did not re-run the nightly build-std gate. Agree DONE only for the v5 reduced scope on macOS; Linux/OpenMP-ON TSan are EXTERNAL/unre-run and the v4 'all ops + iterators' reading is not met. Borderline: downgrade to PARTIAL if the owner wants the v4 reading.

### T-015-P

**PARTIAL** — Phase-P C harness: read-only container + hyper-hash hazard under TSan  
Definition used: PLAN.md (v5) Part 0, P-004 bullet 'T-015-P: C harness - load read-only arrays, run every op we use from N threads under TSan, on sparse and hypersparse inputs, with GxB_HYPER_HASH disabled and enabled; confirm GxB_OUTPUT_IS_READONLY on mutation attempts'. Exit criterion 2: 'T-015-P clean (or the mutex fallback chosen knowingly)'.

- met: C harness: load read-only arrays  
  Evidence: harness/t015p/t015p.c exists only in commit 2b0ed6a on branch `phase-p-prototype` (git merge-base --is-ancestor 2b0ed6a main -> NOT in main history; main contains only docs/phase-p-decision-records/T015P-REPORT.md, which cites harness/t015p/ paths that do not exist on main). I extracted it from git and built it (clang -fsanitize=thread against Homebrew GraphBLAS 10.5.1).
- met: N threads, sparse and hypersparse, HYPER_HASH disabled and enabled  
  Evidence: RAN 12 configurations ({--sparse,--hyper} x {hash default, --disable-hash} x {4,8,16} threads): all exit 'PASS', zero ThreadSanitizer banners.
- met: confirm GxB_OUTPUT_IS_READONLY on mutation attempts  
  Evidence: every run printed '[mutation] GrB_Matrix_setElement_FP64 on readonly B -> info=-7003 (GxB_OUTPUT_IS_READONLY)'; the Rust test container::tests::published_setelement_via_raw_ffi_is_refused_readonly confirms the same through the safe wrapper.
- **NOT met**: run every op we use ... under TSan  
  Evidence: Harness ops (t015p.c:331-387): extractElement, mxv, vxm, mxm, transpose-as-input mxv, extractTuples, row iteration; FP64 only, one semiring (PLUS_TIMES). Not exercised: reduce, apply, select, eWise, extract/assign, bool/int types, LOR_LAND semiring (the engine's main one). More importantly: the TSan run instruments only the harness - `nm -u` of the Homebrew libgraphblas shows 0 tsan references, so GraphBLAS-internal accesses are invisible to it. A later run with the C instrumented (V0-SCAFFOLD-STATUS section 32.2) found a real reader-vs-reader race (GB_nvec_nonempty_update) on an OpenMP-OFF build that T-015-P's 'clean' result missed; it was fixed in section 36.

**Missing:** (1) The harness is not on main (only on branch phase-p-prototype). (2) Its TSan result could not detect races inside an uninstrumented libgraphblas, so 'clean' is weaker than the plan's exit criterion 2 implies; later work (T-015 rows, sections 32/36) covers that gap. (3) Op coverage is a subset. (4) The decision record is labelled 'proposed' in T015P-REPORT.md (the decision log marks D-32''/D-33'' Decided).

Commands run by the auditor:
- `git merge-base --is-ancestor 2b0ed6a main -> NOT in main (only on phase-p-prototype)`
- `git show 2b0ed6a:harness/t015p/t015p.c > scratch; clang -std=c11 -O1 -g -fsanitize=thread ... -lgraphblas -> built`
- `./t015p {--sparse|--hyper} [--disable-hash] --threads {4,8,16} -> 12/12 PASS, 0 TSan warnings, mutation -> -7003 each`
- `nm -u /opt/homebrew/Cellar/suite-sparse/7.14.1/lib/libgraphblas.10.5.1.dylib | grep -c tsan -> 0`

Notes: Phase P is described in the plan as throwaway Python/C experiments; this one reproduces. I did not mark DONE because of the 'every op' wording and the uninstrumented-library limitation, both of which later work showed to matter.

Verifier: Confirmed commit 2b0ed6a is not an ancestor of main and harness/ does not exist on main. Agree PARTIAL.

### T-016

**PARTIAL** — GxB_Context wrapper + thread budget  
Definition used: PLAN.v4 section I.2 WS1 ('GxB_Context wrapper + thread budget . 1 . T-012'); acceptance from PLAN.v2 T-016: 'oversubscription test: 8 readers on 16 cores never exceed 16 OpenMP threads total' (v2 also: 'per-thread engage/disengage, thread budget semaphore, nthreads/chunk settings'). v3 'unchanged', v5 unchanged.

- met: GxB_Context wrapper (new/engage/disengage/free, NTHREADS/CHUNK get/set)  
  Evidence: crates/graphblas/src/context_thread.rs (GxbContext, EngageGuard); tests context_thread::tests::{new_context_starts_disengaged_with_world_defaults, nthreads_and_chunk_set_get_roundtrip, engage_then_drop_disengages_without_error, engaging_a_second_context_supersedes_the_first_without_explicit_disengage, mxm_completes_correctly_with_nthreads_constrained_to_one} all pass here.
- **NOT met**: thread budget (semaphore)  
  Evidence: No budget/semaphore exists: `grep -rni 'thread_budget\|ThreadBudget\|semaphore' crates` finds no code. GxbContext is referenced nowhere outside context_thread.rs (`grep -rn GxbContext crates` -> only that file), i.e. no engine thread engages a context, so D-18 (decision-log: 'Decided') is not wired in. crates/nodus-algo/src/live_view.rs:350 has only a comment about a future 'GxB_Context thread budget'.
- **NOT met**: oversubscription test: 8 readers on 16 cores never exceed 16 OpenMP threads (v2 acceptance)  
  Evidence: No such test. context_thread.rs's own docs (and V0-SCAFFOLD-STATUS section 12) say the wrapper was only exercised sequentially, single thread, on a build with OpenMP off; whether NTHREADS changes execution was not established. The vendored OpenMP-ON build now works (my run: openmp_probe passes) but no test engages contexts on multiple threads.

**Missing:** Thread-budget policy/semaphore; use of GxbContext by any reader/analytics thread in nodus-core/nodus-algo; the oversubscription test (multi-thread, OpenMP-ON); evidence that NTHREADS is honoured by kernels.

Commands run by the auditor:
- `cargo test -p graphblas --features graphblas-sys/system -> context_thread::tests 5/5 ok`
- `grep -rn 'GxbContext' crates -> only crates/graphblas/src/context_thread.rs`
- `grep -rni 'thread_budget|semaphore' crates -> none`

Notes: Only the wrapper half of the task exists.

Verifier: Agree PARTIAL: wrapper exists with tests, no budget/semaphore, no consumer of GxbContext, no oversubscription test.

### T-017

**PARTIAL** — Packaging: OpenMP detection, dynamic runtime, macOS libomp, wheel bundling test with NumPy+PyTorch, multiprocessing guidance  
Definition used: PLAN.v4 section I.2 WS1 ('Packaging: OpenMP detection with actionable errors; dynamic runtime; macOS libomp; wheel bundling test with NumPy+PyTorch loaded in the same process; multiprocessing guidance . 2 . T-010'). v2 'new' T-017 text is similar ('verify no dual-runtime symbols in a test host that also loads NumPy'). v5 unchanged. Plan D-03 'never two runtimes'.

- met: OpenMP detection with actionable errors  
  Evidence: crates/graphblas-sys/build.rs:99-150 resolve_openmp(): GRAPHBLAS_OPENMP=on|off|auto; `on` panics with install instructions (brew install libomp / OpenMP_ROOT) when no runtime found (macOS); SUITESPARSE_USE_STRICT for other platforms. My vendored build reported 'OpenMP ON (libomp prefix: /opt/homebrew/opt/libomp)' and openmp_probe passed. The failure path itself was not exercised (libomp is installed here).
- not checkable: dynamic runtime  
  Evidence: Claimed: V0-SCAFFOLD-STATUS section 33.2 (macOS wheel bundles libomp as a dylib; otool -L output). Could not re-verify: no maturin / wheel tooling in this environment (`which maturin` -> none).
- met: macOS libomp documented/handled  
  Evidence: build.rs module docs and panic text; docs/design/07-build-packaging.md section 3.
- **NOT met**: wheel bundling test with NumPy + PyTorch loaded in the same process  
  Evidence: Test was run once (V0-SCAFFOLD-STATUS section 33.3, macOS arm64, torch 2.14.0): the OpenMP-ON wheel FAILS in either import order once a Database is opened (3/3 SIGABRT, 'OMP: Error #15'); the OpenMP-OFF wheel passes. design 07 section 3.2: 'D-03's never-two-runtimes ... the test fails'; the project's resolution is to ship OFF as the default (wheels.yml header). The passing default-wheel check on Linux (ci/wheel-smoke.sh CHECK_TORCH=1, wheels.yml) has never run (EXTERNAL). I could not reproduce the macOS run: no torch (`python3 -c 'import torch'` fails) and no wheel.
- met: multiprocessing guidance  
  Evidence: docs/api-guide.md:1372-1382 (supports spawn, refuses fork with an open Database); crates/nodus-py/src/lib.rs ForkUnsafeError / ENGINE_PID guard; design 07 section 3.3. Rust-side fork refusal later added (REPOSITORY-STATUS 'Forked inherited snapshots').
- not checkable: Linux / aarch64 wheels, second-machine import  
  Evidence: Never built: docs say 'no Docker'; wheels.yml 'NOT RUN'. EXTERNAL.

**Missing:** A passing NumPy+PyTorch coexistence test for the wheel configuration that is meant to ship on every platform (macOS OFF passed once; ON fails by design; Linux unrun); Linux x86-64/aarch64 wheel builds, auditwheel repair, second-machine import (EXTERNAL: runners/Docker); dynamic-runtime claim unverified locally.

Commands run by the auditor:
- `cargo test -p graphblas -p graphblas-sys (vendored, OpenMP on via libomp) -> ok, openmp_probe library_reports_openmp_present_when_built_with_it`
- `which maturin; python3 -c 'import torch' -> not available, wheel/torch test not re-run`

Notes: Recorded outcome contradicts D-03 for the OpenMP-ON wheel; mitigation (ship OFF) is a policy choice, owner decision recorded as recommendation only in design 07 section 3.2 ('none yet chosen'), while wheels.yml already implements OFF as default.

Verifier: Agree PARTIAL: no maturin/torch here so wheel/torch test not re-run; recorded outcome is that the OpenMP-ON wheel fails the torch coexistence test; Linux wheels EXTERNAL.

### T-018

**PARTIAL** — JIT-off audit  
Definition used: PLAN.v4 section I.2 WS1 ('JIT-off audit: allow-listed semirings/ops JIT-off vs JIT-on; > 2x gaps get PreJIT or are dropped . 1 . T-013, T-005'); identical intent in v2 ('any > 2x gap gets a PreJIT kernel or is removed from the allow-list'). v5 unchanged.

- met: allow-listed semirings/ops benchmarked JIT-off vs JIT-on  
  Evidence: scripts/jit-audit.c (387 lines, 23 operators); build.rs GRAPHBLAS_JIT=on knob; results table in docs/V0-SCAFFOLD-STATUS.md section 33.5 / design 07 section 3.5 (22 of 23 within 0.82-1.09x). RE-RUN HERE on a busy machine (a TSan build was running): built a JIT-on library, ran the same binary against both, JIT_C_CONTROL 2 vs 4: most ops 0.7-1.5x, but reduce_to_vector LOR_MONOID_BOOL off/on = 12.2x (0.002429 s vs 0.000199 s) and reduce_to_vector PLUS_MONOID_INT64 = 3.8x (the latter was 0.82x in the recorded run, so likely load noise).
- **NOT met**: > 2x gaps get PreJIT or are dropped  
  Evidence: The 5.88x gap on GrB_Matrix_reduce_Monoid(GrB_LOR_MONOID_BOOL) was recorded and deliberately NOT PreJIT-ed and NOT dropped: build.rs:620 still allow-lists GrB_LOR_MONOID_BOOL and ops.rs:83 still exposes it; no PreJIT directory/kernel exists in the repo (`grep -ri prejit crates scripts` -> only NOTICE tooling). V0-SCAFFOLD-STATUS section 33.5 and design 07 section 3.5: 'Recorded, not PreJIT-ed' on the lane's own judgement (0.4 ms absolute). No owner decision record overriding the rule was found.
- met: runtime JIT really off in the shipped library  
  Evidence: tests/jit_off.rs context_init_turns_the_runtime_jit_off passes; JIT_C_CONTROL read back 2 in the OFF build in my run.

**Missing:** Either a PreJIT kernel for the >2x operator(s) or removal from the allow-list, or an explicit recorded owner waiver of the 2x rule. The raw measurement output of the original audit was not committed (only the table in docs; the run script was a scratch file). The audit predates T-005's published harness (single machine, macOS only).

Commands run by the auditor:
- `GRAPHBLAS_JIT=on cargo build -p graphblas-sys (separate target dir) -> built`
- `cc scripts/jit-audit.c; run against JIT-off and JIT-on libs -> 24-line TSVs; LOR_MONOID_BOOL reduce 12.2x, PLUS_MONOID_INT64 reduce 3.8x (loaded machine), others within ~0.4-1.5x (some noisy)`

Notes: The audit is done and honest; the plan's decision rule is not satisfied for at least one operator.

Verifier: Confirmed docs (decision-log D-04, design 07 s3.5) record the 5.9x LOR_MONOID_BOOL gap as 'recorded, not PreJIT-ed' on the lane's own judgement; allow-list unchanged; no owner waiver. Agree PARTIAL.

### T-019

**SUPERSEDED** — CSR view: C shim over GxB_Iterator accessors, Rust CsrView, benchmark row slicing vs iterator FFI vs GrB_extract  
Definition used: PLAN.v4 section I.2 WS1 ('T-019 (new): CSR view: C shim over GxB_Iterator inline accessors ... Rust CsrView ... benchmark ... at |I| in {1,10^2,10^4,10^6} . 1.5 . T-014'); explicitly overridden by v5 ('T-019'' replaces the iterator shim').

- not checkable: C shim over GxB_Iterator inline accessors + Rust CsrView  
  Evidence: Superseded by PLAN.md (v5) section I.2: 'T-019'' replaces the iterator shim: Rust CSR arena + read-only container loading/unloading' and D-33'' (docs/design/decision-log.md). No C shim exists in the repo (no .c files under crates/).

Notes: See T-019'' for the replacement task. The v4 benchmark of row slicing vs iterator FFI vs extract at four |I| sizes is not carried into T-019''; the row-slicing-vs-extract crossover is T-029's territory (not audited in this partition).

Verifier: Agree SUPERSEDED by v5 (PLAN.md line 155) and D-33''.

### T-019''

**PARTIAL** — Rust CSR arena + read-only container publication, readonly/sparsity assertions, publication-cost benchmark  
Definition used: PLAN.md (v5) section I.2: 'T-019'' replaces the iterator shim: Rust CSR arena + read-only container loading/unloading, GxB_IS_READONLY and GxB_SPARSITY_STATUS assertions, benchmark of publication cost (O(1) expected) . 1.5 w . T-014'.

- met: Rust CSR arena  
  Evidence: crates/graphblas/src/container.rs CsrArena<T> (Ap/Ah/Ai/Ax as RawArray/IndexArray), rows(slot); tests rows_accessor_matches_hand_built_matrix, from_csr_* pass.
- met: read-only container loading/unloading  
  Evidence: container.rs:1386 publish(), :1227 unpublish(); tests publish_reports_readonly_and_pinned_sparsity, published_setelement_via_raw_ffi_is_refused_readonly (GxB_OUTPUT_IS_READONLY), publish_unpublish_publish_reuses_the_same_arrays pass.
- met: GxB_IS_READONLY and GxB_SPARSITY_STATUS assertions  
  Evidence: container.rs:989 assert_invariants(): GxB_IS_READONLY == 1 (:996-1000), GxB_WILL_WAIT == 0 (:1008), GxB_SPARSITY_STATUS in {HYPERSPARSE, SPARSE} (:1020), plus nvec_nonempty materialisation check (:1036). Called at publication; re-checkable via nodus_core::check.
- **NOT met**: benchmark of publication cost  
  Evidence: No benchmark exists in the repo: crates/nodus-bench has no publication benchmark (`grep -i publish crates/nodus-bench/src` -> no relevant hit), and the only timing is the informational eprintln in container::tests::publish_unpublish_publish_reuses_the_same_arrays on a 5x5 matrix (V0-SCAFFOLD-STATUS section 8: 'not a strict benchmark ... no benchmark at realistic relation sizes was run'). design/03 section 8 says 'benchmarked and expected O(1)'.
- **NOT met**: publication cost is O(1)  
  Evidence: MEASURED HERE with an out-of-tree harness (scratch crate, release build, 8 shapes): publish of an already-materialised matrix is linear in nvec, independent of nnz. n=nnz=1e3: 10.5 us; 1e4: 5 us; 1e5: 28 us; 1e6: 259 us; 1e7: 2.29 ms (re-publish 3.3 ms); n=1e6 nnz=1e7: 235 us (same as nnz=1e6); n=1e7 nnz=1e6: 8.2 ms; n=2^31 nnz=1e6 (hypersparse): 10.2 ms (re-publish 21 ms). unpublish is O(1) (1-6 us at all sizes). Cause: from_arena() counts non-empty vectors in Rust (count_nonempty_vectors, container.rs:813, O(nvec)) so GraphBLAS never lazily writes nvec_nonempty (section 36 race fix), and assert_invariants recounts it (:1036). So 'pointer moves only' no longer holds; cost is a cheap O(nvec) scan, milliseconds at 10^7 vectors.

**Missing:** A committed publication-cost benchmark at realistic sizes, and either an updated claim (O(nvec), small constant, nnz-independent) or a design change. The O(1) expectation is false after the section 36 fix, and docs/design/03-topology-storage.md section 8 still says O(1).

Commands run by the auditor:
- `cargo test -p graphblas --features graphblas-sys/system -> container tests 15/15 ok`
- `scratch crate pubbench (path-depends on graphblas, release): publish/unpublish/republish timing for n,nnz in {1e3..1e7, 2^31} -> linear in nvec, nnz-independent (numbers above)`

Notes: Mechanism is fully built, asserted, and exercised throughout the engine (Level::from_arenas etc.). The benchmark deliverable is missing and the O(1) expectation does not hold.

Verifier: Plan v5 line 155 criterion O(1) expected. Confirmed count_nonempty_vectors is an O(nvec) loop (container.rs:813) and no publication benchmark in nodus-bench. Agree PARTIAL.

### T-020

**DONE** — Generation ids, slot allocator  
Definition used: PLAN.v4 I.2 (WS2) ; v5 'unchanged'; earlier: v1 T-020 (IdMap, proptest), v2/v3 T-020' (generation-tagged ids, epoch retirement queue, proptest stale id never resolves)

- met: Generation ids  
  Evidence: crates/nodus-core/src/id.rs: Id<K> = gen:u24<<40|slot:u40, VertexId/EdgeId distinct types; tests id.rs:573-720 (pack/unpack, range rejection)
- met: Slot allocator, immediate reuse in v0  
  Evidence: id.rs SlotAllocator (gens Vec<u32> + free stack), tests free_then_reallocate_same_slot_bumps_generation; free_list_reuses_most_recently_freed_slot
- met: Retirement-queue-ready  
  Evidence: id.rs:277-291 SlotReusePolicy::EpochRetired with retired Vec<(slot,epoch)> and release_retired; shipped in commit 9be498f 'opt-in epoch retirement'
- met: (v2 criterion, not in force) stale id never resolves  
  Evidence: id.rs:801 property_random_allocate_free_sequence_preserves_resolve_invariant (fixed-seed LCG, not the proptest crate); generation_retires_slot_at_max_gen_instead_of_wrapping id.rs:738

Commands run by the auditor:
- `cargo test --release -p nodus-core -p nodus-algo -p nodus --features graphblas-sys/system -> all test binaries ok (nodus-core 137 passed/1 ignored; nodus-algo suites ok; nodus suites ok); also debug run of nodus-core+nodus-algo+nodus-oracle+graphblas-sys ok (oracle differential 9 passed, maintenance 11 passed)`
- `cargo test -p nodus-core -p graphblas-sys -- id::tests::property oracle_ generation_retires -> 19 passed`

Notes: v4 states no numeric acceptance criterion for T-020. Property tests use a hand-rolled LCG with fixed seeds rather than the proptest crate (v1/v2 wording); judged by intent.

Verifier: Re-derived from plan text and code; re-ran cargo test --release (nodus-core 137 ok/1 ignored, nodus-algo, nodus-oracle 9+11, graphblas-sys all ok). Agree.

### T-021

**DONE** — Relation (Structural, Identified), side tables, neighbours/degree/edge lookup  
Definition used: PLAN.v4 I.2 T-021 (v5: 'unchanged'); v2 T-021' same text

- met: Relation Structural + Identified kinds  
  Evidence: crates/nodus-core/src/relation.rs StructuralRelation/IdentifiedRelation (+ published level-based forms); docs V0-SCAFFOLD-STATUS.md s13
- met: Side tables, neighbours/degree/edge lookup  
  Evidence: relation.rs IdentifiedRelation by_st/by_ts, edges_between, neighbours_out/in, degree_out/in
- met: oracle differential tests, 50 seeds  
  Evidence: relation.rs:2391 ORACLE_SEEDS=50 (120 ops/seed): oracle_structural_matches_reference_hashmap_across_50_seeds and oracle_identified_..._across_50_seeds; plus crates/nodus-oracle/tests/differential.rs SEEDS=100 x 4 compaction policies; crates/nodus-algo/tests/identified_oracle.rs 25 seeds. All pass

Commands run by the auditor:
- `cargo test --release -p nodus-core -p nodus-algo -p nodus --features graphblas-sys/system -> all test binaries ok (nodus-core 137 passed/1 ignored; nodus-algo suites ok; nodus suites ok); also debug run of nodus-core+nodus-algo+nodus-oracle+graphblas-sys ok (oracle differential 9 passed, maintenance 11 passed)`

Notes: Design changed by D-10' (doubling capacity) and level lists (D-15'/D-16'); judged by intent. v1's '10^4 random ops' wording is not in force.

Verifier: Re-derived from plan text and code; re-ran cargo test --release (nodus-core 137 ok/1 ignored, nodus-algo, nodus-oracle 9+11, graphblas-sys all ok). Agree.

### T-022

**PARTIAL** — Vertex delete across relations/incidences; hyperedge cascade policy  
Definition used: PLAN.v4 I.2 T-022 (v5 unchanged); v1 text: 'configurable, default cascade only when hyperedge becomes empty'; design/02-data-model.md:130 'per-type policy: drop the hyperedge, or drop the membership and keep the hyperedge'

- met: Vertex delete across all relations/incidences  
  Evidence: crates/nodus/src/database.rs:1568 WriteTxn::remove_vertex cascades to every structural, identified, hyper relation and clears all columns; oracle Model::remove_vertex (nodus-oracle/src/lib.rs:253) used by differential + kill_process tests
- **NOT met**: Hyperedge cascade policy  
  Evidence: Only one fixed policy exists: drop the membership, keep the hyperedge (even if it becomes empty). No per-type/configurable policy and no 'drop the hyperedge' option; hyper_relation.rs:81-87 and :463 still defer the policy to 'T-022' and nothing implements it

**Missing:** Per-type (configurable) hyperedge cascade policy: the option to drop a hyperedge when it loses a member / becomes empty is absent; only keep-hyperedge-drop-membership is implemented and documented (api-guide.md:286).

Commands run by the auditor:
- `cargo test --release -p nodus-core -p nodus-algo -p nodus --features graphblas-sys/system -> all test binaries ok (nodus-core 137 passed/1 ignored; nodus-algo suites ok; nodus suites ok); also debug run of nodus-core+nodus-algo+nodus-oracle+graphblas-sys ok (oracle differential 9 passed, maintenance 11 passed)`
- `grep Cascade/policy in crates -> no policy type or option exists`

Notes: PARTIAL chosen conservatively: v4 wording 'hyperedge cascade policy' is satisfiable by a single fixed policy, but design doc 02 s4 specifies two options per type.

Verifier: Re-derived from plan text and code; re-ran cargo test --release (nodus-core 137 ok/1 ignored, nodus-algo, nodus-oracle 9+11, graphblas-sys all ok). Agree. Confirmed PARTIAL: database.rs:1568 remove_vertex cascades; hyper on_vertex_deleted only drops membership; hyper_relation.rs:81-87 still defers policy to T-022; design/02:131 specifies per-type policy.

### T-023

**DONE** — HyperRelation (roles), CRUD, membership queries  
Definition used: PLAN.v4 I.2 T-023 (v5 unchanged); v1 acceptance 'differential tests vs naive set-of-sets oracle'

- met: Roles, hyperedge create/delete, add/remove member, members(e,role), incident(v,role)  
  Evidence: crates/nodus-core/src/hyper_relation.rs:307-466 (create_hyperedge, add_member, remove_member, is_member, delete_hyperedge, incident, members); Published/Working level-based forms :500-1115
- met: oracle tests  
  Evidence: hyper_relation.rs unit tests (:1257 vertex_delete_cascade_clears_membership_in_every_role, :1403 direct_import_and_slot_level_frontier_match_the_per_membership_api); nodus-oracle Model.hyper compared by differential.rs (100 seeds x 4 policies, green)

Commands run by the auditor:
- `cargo test --release -p nodus-core -p nodus-algo -p nodus --features graphblas-sys/system -> all test binaries ok (nodus-core 137 passed/1 ignored; nodus-algo suites ok; nodus suites ok); also debug run of nodus-core+nodus-algo+nodus-oracle+graphblas-sys ok (oracle differential 9 passed, maintenance 11 passed)`

Verifier: Re-derived from plan text and code; re-ran cargo test --release (nodus-core 137 ok/1 ignored, nodus-algo, nodus-oracle 9+11, graphblas-sys all ok). Agree.

### T-024

**PARTIAL** — Traversal primitives / set operators over TopologyRead with Reach and co-membership guard  
Definition used: PLAN.md (v5) T-024'' (2.5 w) overrides v4 T-024 (v4 acceptance: 'equals oracle; BFS = LAGraph')

- met: set frontier vxm/mxv, masked BFS (k-hop), reachability (D-29'' Reach with min/max, WALK semantics), mxm chains  
  Evidence: crates/nodus-core/src/traversal.rs:227 expand_frontier, :244 k_hop, :290 reach, :370 two_hop_via_mxm; slot-level re-expression nodus-algo/src/frontier.rs:472 k_hop_slots, :526 reach_slots
- met: type rule of D-06  
  Evidence: traversal.rs:49-131 StructuralExpand trait is the enforcement mechanism
- met: D-13'' co-membership: frontier form default; matrix form refused if sum|e|^2 > budget (default 10^8) returning estimate  
  Evidence: nodus-algo/src/comembership.rs:69-110 CardinalityGuardExceeded{estimate,budget}; DEFAULT_BUDGET=100_000_000 (ir.rs:130, hyper_analytics.rs:23); tests nodus-algo/tests/golden_queries.rs:305, nodus-gql/tests/golden_gql.rs:187
- met: equals oracle  
  Evidence: traversal.rs:652-722 oracle_* across 60/60/60/50 seeds; nodus-algo/tests/golden_queries.rs:144 oracle_reach_via_builder... 40 seeds; read_path_oracle.rs 25 seeds x 6 shapes; all pass
- **NOT met**: BFS = LAGraph (v4 acceptance)  
  Evidence: LAGraph is not vendored (vendor/ has only GraphBLAS; nodus-algo/src/analytics.rs:2-6 says so); BFS is compared only against naive Rust oracles, no LAGraph equality run anywhere
- not checkable: Set operators read topology through a TopologyRead trait (D-34)  
  Evidence: No Rust trait named TopologyRead exists (grep: docs only). nodus-algo/src/topology.rs:167 CsrView is documented as 'TopologyRead' (design/04 s6) and frontier/expand_rows use it, but nodus-core traversal uses StructuralExpand and comembership uses PublishedHyperRelation::incident/members directly. Intent (a view abstraction stable across levels) is largely met via newest-wins level lists; literal trait is absent

**Missing:** LAGraph BFS equality never executed (LAGraph absent; substitute oracles only). No literal TopologyRead trait; set operators are not uniformly routed through CsrView (traversal.rs and comembership.rs use other abstractions).

Commands run by the auditor:
- `cargo test --release -p nodus-core -p nodus-algo -p nodus --features graphblas-sys/system -> all test binaries ok (nodus-core 137 passed/1 ignored; nodus-algo suites ok; nodus suites ok); also debug run of nodus-core+nodus-algo+nodus-oracle+graphblas-sys ok (oracle differential 9 passed, maintenance 11 passed)`

Notes: decision-log.md D-34 says 'v1 half re-targeted ... to levels'. If owner accepts naive-oracle equality as the LAGraph substitute and CsrView as TopologyRead, this could be DONE; I did not assume that.

Verifier: Re-derived from plan text and code; re-ran cargo test --release (nodus-core 137 ok/1 ignored, nodus-algo, nodus-oracle 9+11, graphblas-sys all ok). Agree. Confirmed PARTIAL: no TopologyRead trait in code (design/03 s3 specifies one; V0-SCAFFOLD-STATUS:562,1563 say absent), LAGraph not vendored so "BFS = LAGraph" never run.

### T-025

**DONE** — Batch build (COO -> build/container) for import and load  
Definition used: PLAN.v4 I.2 T-025 (v5 unchanged); v1 added '10^7 edges load-time benchmark recorded' (not in force)

- met: Batch build for import  
  Evidence: crates/nodus/src/database.rs WriteTxn::add_edges_batch / add_hyperedges_batch; nodus-core/src/level.rs:1908 import_sorted_adds builds one iso-BOOL level directly from sorted COO; hyper_relation.rs:1003 import_role_memberships; test level.rs:2706 direct_sorted_import_matches_per_entry_recording
- met: Batch build for load (checkpoint load via container)  
  Evidence: nodus-store checkpoint streams into CsrArenaBuilder (docs/lane-notes/streaming-load.md); commit fca26af
- **NOT met**: (v1 criterion, not in force) 10^7-edge load-time benchmark  
  Evidence: Measured at 10^5/10^6 only (V0-SCAFFOLD-STATUS.md s34.3: 1.53x/2.28x; lane-notes/streaming-load.md: 1M-edge fill 231-356ms -> 20ms); no 10^7 run found

Commands run by the auditor:
- `cargo test --release -p nodus-core -p nodus-algo -p nodus --features graphblas-sys/system -> all test binaries ok (nodus-core 137 passed/1 ignored; nodus-algo suites ok; nodus suites ok); also debug run of nodus-core+nodus-algo+nodus-oracle+graphblas-sys ok (oracle differential 9 passed, maintenance 11 passed)`
- `batch_build_bench / import_bench not re-run; numbers are from docs`

Notes: v4 states no numeric acceptance. Identified relations do not use the direct import path (streaming-load.md 'Not done').

Verifier: Re-derived from plan text and code; re-ran cargo test --release (nodus-core 137 ok/1 ignored, nodus-algo, nodus-oracle 9+11, graphblas-sys all ok). Agree.

### T-026

**PARTIAL** — Gather operator  
Definition used: PLAN.v4 I.2 T-026 (v5 unchanged); v2 T-026 same intent

> Auditor said **DONE**; verifier set **PARTIAL**: Downgraded DONE->PARTIAL: plan text explicitly lists "vertex/edge properties, multi-edge expansion"; auditor itself admitted edge/multi-edge not verified, and code/docs show edge properties do not exist. Vertex gather + rows/s benchmark (separate from matrix time) are real.

- met: pattern -> ids by shift -> batched column gathers -> typed row batches  
  Evidence: crates/nodus-algo/src/gather.rs (RowBatch column-major, CompiledPredicate); design/04 s7; V0-SCAFFOLD-STATUS.md s37.4
- met: rows/s benchmark, reported separately from matrix time  
  Evidence: nodus-bench readpath prints gather_1col/gather_3col rows/s and a separate matrix-half column. Re-run (100k edges): gather_1col 26.1M -> 228.8M rows/s, gather_3col 11.6M -> 39.3M rows/s, matrix half 2.3us
- **NOT met**: batched column gathers for vertex AND edge properties, multi-edge expansion (v4 T-026 text)  
  Evidence: gather.rs gather_batch(snapshot, slots, columns) is vertex-slot only; analytics.rs:519, api-guide.md:1533, nodus/tests/golden_queries.rs:569 state there are no edge columns/edge properties; multi-edge expansion is not part of gather_batch

**Missing:** Edge-property gather and multi-edge expansion in the gather operator (no edge property store exists); vertex-property gather and rows/s benchmark are done.

Commands run by the auditor:
- `./target/release/nodus-bench readpath --edges 100000 --calls 64 --hops 3 -> reproduced gather table + expand_rows/small-frontier tables`
- `cargo test --release -p nodus-core -p nodus-algo -p nodus --features graphblas-sys/system -> all test binaries ok (nodus-core 137 passed/1 ignored; nodus-algo suites ok; nodus suites ok); also debug run of nodus-core+nodus-algo+nodus-oracle+graphblas-sys ok (oracle differential 9 passed, maintenance 11 passed)`

Notes: Known floor: Column::get clones strings (3 columns cost ~5.9x one) per s37.4; edge-property and multi-edge gather coverage not separately verified.

### T-027

**DONE** — Small-frontier fast path on the CSR view  
Definition used: PLAN.v4 I.2 T-027 (v5 unchanged); v2 text 'crossover measured'

- met: Fast path on CSR view  
  Evidence: nodus-algo/src/topology.rs:238 CsrView::row_slice (zero-copy), expand_rows.rs small-frontier expand (Rust arm + GraphBLAS vxm arm)
- met: (v2) crossover measured  
  Evidence: readpath re-run: vxm overtakes only at |I|>=1536 at 10^5 edges, never at 10^6; threshold deliberately none (V0-SCAFFOLD-STATUS.md s37.6, design/04 s6); oracle test read_path_oracle.rs 25 seeds x 6 shapes ok

Commands run by the auditor:
- `readpath re-run (see T-026) -> reproduced small-frontier table`
- `cargo test --release -p nodus-core -p nodus-algo -p nodus --features graphblas-sys/system -> all test binaries ok (nodus-core 137 passed/1 ignored; nodus-algo suites ok; nodus suites ok); also debug run of nodus-core+nodus-algo+nodus-oracle+graphblas-sys ok (oracle differential 9 passed, maintenance 11 passed)`

Verifier: Re-derived from plan text and code; re-ran cargo test --release (nodus-core 137 ok/1 ignored, nodus-algo, nodus-oracle 9+11, graphblas-sys all ok). Agree.

### T-028

**SUPERSEDED** — Sparsity control per object; snapshot publication forces D-32  
Definition used: PLAN.v3 T-028 (new); NOT carried into PLAN.v4 task list; v4 R3.1 rejects D-32 (NEVER_HYPER) and v5 D-32''/D-33'' replace it; sparsity controls folded into T-013 (v4 line 157) and publication into T-019''

- met: Sparsity control in the safe wrapper  
  Evidence: graphblas/src/lib.rs:703 Matrix::set_sparsity_control, sparsity_status; test lib.rs:1144 (delivered under T-013)
- not checkable: Snapshot publication forces D-32 (sparse, never hypersparse)  
  Evidence: Superseded: v4 R3.1 reverts to hypersparse; publish() pins HYPERSPARSE+SPARSE and disables hyper-hash (container.rs:1392; V0-SCAFFOLD-STATUS.md:337, T-019''/D-32'')

Commands run by the auditor:
- `grep T-028/HYPER_SWITCH/SPARSITY_CONTROL across crates and docs`

Notes: No T-028 ID appears in PLAN.v4/PLAN.md; v4 consolidated it into T-013 'sparsity controls'. Functionality exists; the D-32 behaviour it specified was explicitly dropped by v4 R3.1.

Verifier: Re-derived from plan text and code; re-ran cargo test --release (nodus-core 137 ok/1 ignored, nodus-algo, nodus-oracle 9+11, graphblas-sys all ok). Agree.

### T-029

**DONE** — ExpandRows: CSR-view slicing for morsels; GrB_extract above measured crossover; unroll to (row,nbr) pairs  
Definition used: PLAN.v4 I.2 T-029 (1 w; v5 unchanged); v3 T-029 added benchmark at |I| in {1,10^2,10^4,10^6}

- met: CSR-view slicing for morsels, unroll to (row,nbr)  
  Evidence: nodus-algo/src/topology.rs:340 CsrView::expand_rows; expand_rows.rs
- met: GrB_extract A(I,:) above the measured crossover  
  Evidence: GrB arm implemented, kept and swept; measured crossover = none (rust wins at every |I| to 65,536; re-run confirmed 'grb wins? no' for all rows). Oracle read_path_oracle.rs ok
- **NOT met**: (v3 criterion, superseded by v4) benchmark up to |I|=10^6  
  Evidence: Sweep stops at |I|=65,536 (V0-SCAFFOLD-STATUS.md s37.5; readpath rerun)

Commands run by the auditor:
- `readpath re-run -> expand_rows table reproduced`
- `cargo test --release -p nodus-core -p nodus-algo -p nodus --features graphblas-sys/system -> all test binaries ok (nodus-core 137 passed/1 ignored; nodus-algo suites ok; nodus suites ok); also debug run of nodus-core+nodus-algo+nodus-oracle+graphblas-sys ok (oracle differential 9 passed, maintenance 11 passed)`

Notes: Intent met; the 'above crossover' branch is vestigial by measurement.

Verifier: Re-derived from plan text and code; re-ran cargo test --release (nodus-core 137 ok/1 ignored, nodus-algo, nodus-oracle 9+11, graphblas-sys all ok). Agree.

### T-030

**PARTIAL** — Value, interner, chunked typed columns with validity bitmaps  
Definition used: PLAN.v4 section I.2 WS3 (latest restatement; v5 says 'unchanged'). Earlier text: v1 adds 'persisted interner' + vertex/edge/hyperedge families + proptest set/get/unset/delete-slot; v2 'chunked (2^16) typed columns with validity bitmaps; vertex/edge families'.

- met: `Value` type  
  Evidence: crates/nodus-core/src/columns.rs:51 enum Value {Null,Bool,I64,F64,String,Bytes,Timestamp}
- met: string interner  
  Evidence: columns.rs:162-181 StringInterner; one interner PER COLUMN (not shared, not a catalog-level interner); strings are persisted as values in col/<name>.col (docs/format.md section 11), the interner itself is rebuilt on load
- met: chunked (2^16) typed columns  
  Evidence: columns.rs:34-38 CHUNK_BITS=16, CHUNK_SIZE=1<<16; Vec<Option<Chunk>> lazy allocation (columns.rs:306-312); test writes_in_far_apart_chunks_do_not_allocate_everything_in_between passes
- met: validity bitmaps  
  Evidence: columns.rs:196 Bitset, 275-293 Chunk{validity,data}; tests unwritten_slot_is_none_not_a_zero_default, explicit_null_clears_a_previously_written_slot, false_and_empty_values_are_distinguishable_from_unset all pass
- met: (v1) proptest: set/get/unset/delete-slot round-trips  
  Evidence: columns.rs:813 property_random_writes_across_thousands_of_slots_read_back_correctly (5,000 slots, seeded LCG shuffled writes incl. Null clears vs an independent model; hand-rolled, no proptest crate) + iter_present_equals_iter_entries_on_random_sparse_and_dense_columns; both pass
- **NOT met**: (v1/v2) per-entity-kind column FAMILIES (vertex / edge / hyperedge)  
  Evidence: crates/nodus-core/src/snapshot.rs:158 Snapshot.columns: HashMap<String, Column> indexed by VERTEX slot only; docs/api-guide.md:1533 'No edge or hyperedge properties'; crates/nodus/src/hif.rs:58 'no per-hyperedge property store'; database.rs:1625 set_property(v: VertexId,...) is the only property setter. docs/design/02-data-model.md:150 ('Vertex and edge properties are both columns indexed by slot') over-claims relative to the code.

**Missing:** Edge and hyperedge property column families (v1/v2 text; v4's condensed one-liner omits them but no decision record drops them). Interner is per-column, not shared/catalog-level. If the owner accepts v4's one-line text as the whole definition, the task is DONE for vertex columns.

Commands run by the auditor:
- `cargo test -p nodus-core -p nodus-store -p nodus -p graphblas-sys --features graphblas-sys/system -> ALL PASS (nodus-core lib 137 passed/1 ignored; nodus-store lib 81 passed/2 ignored + checkpoint_fuzz 8 + log_fuzz 6 + log_tail_fuzz 6; nodus lib 24 passed/1 ignored + integration tests analytics 8, fork_process 1, golden_queries 25, interchange 14, kill_process 2, maintenance 4, no_graphblas_in_api`
- `cargo test -p nodus-core -p graphblas-sys --features graphblas-sys/system columns -> 13 passed, 1 ignored (bench)`

Notes: Conservative PARTIAL: core storage fully built and tested; the only gap is non-vertex families, which the repo's own api-guide lists as a known limitation.

Verifier: Agree PARTIAL. Verified Column derives Clone, snapshot columns are HashMap<String,Column> keyed by vertex slot only (snapshot.rs:158); no edge/hyperedge property store (api-guide.md:1533, nodus-gql write/mod.rs:69, hif.rs:58). v4's one-liner omits families but v4 T-026 (in force) requires edge-property gathers and no decision record drops them, so PARTIAL is the conservative call. Under a strictly literal v4 reading it would be DONE for vertex columns.

### T-031

**PARTIAL** — Predicate -> mask, vectorised  
Definition used: PLAN.v4 section I.2 WS3 ('Predicate -> mask, vectorised . 1.5 . T-030, T-013'); v1 text added: Expr with comparisons, boolean ops, IS NULL, IN, string prefix evaluated column-wise into GrB_Vector<bool>; acceptance 'equal to scalar-evaluated oracle; benchmark 10^7 rows' (v2-v4 drop the criteria).

- met: predicate evaluation over property columns (comparisons, IS NULL)  
  Evidence: crates/nodus-algo/src/ir.rs:29-48 Predicate {Eq,Ne,IsNull,IsNotNull,Lt,Le,Gt,Ge}; query.rs:282 filter_mask; gather.rs:167 CompiledPredicate
- met: equal to a scalar-evaluated oracle  
  Evidence: crates/nodus-algo/tests/read_path_oracle.rs:591 the_compiled_predicate_agrees_with_predicate_matches_on_every_column_type (7 value types x 16 predicates x 8 samples) and predicate_mask_matches_a_plain_filter_over_the_same_slots: pass; also nodus-gql tests/kernels_gql.rs
- **NOT met**: 'vectorised' column-wise evaluation producing a mask (GrB_Vector<bool>) without per-row Column::get  
  Evidence: query.rs:282-305: self.vertices.retain(|&v| ... compiled.matches(col.get(slot).as_ref())) - per-row Column::get + typed compare over a Rust vertex set; no GrB bool vector mask is built. docs/V0-SCAFFOLD-STATUS.md:7133-7154 (section 37.7) and docs/design/04-query-and-operators.md:183 say so plainly: 'it barely pays' (1.33-1.44x on I64/Bool, 0.99x = no gain on interned String) and 'A genuinely vectorised predicate mask needs nodus-core to expose a typed, slot-ranged column read'.
- **NOT met**: (v1) boolean combinators, IN, string prefix  
  Evidence: ir.rs header: no combinators beyond chained filter_mask; no In/Prefix variant in ir.rs:29-48; Intersect/Union (query.rs:~310) are set ops on vertex sets
- not checkable: (v1) benchmark at 10^7 rows  
  Evidence: only 10^5-row (V0-SCAFFOLD-STATUS 37.7) and 200k-row GQL (docs/measurements/gql/ordered-predicates.md) measurements found; no 10^7-row benchmark

**Missing:** A genuinely vectorised, column-wise mask (typed slot-range column read / interned-id compare / GrB bool vector output); boolean ops / IN / prefix as predicate forms; 10^7-row benchmark. What exists is a compiled scalar per-row evaluator with ordered comparisons added by the GQL lane.

Commands run by the auditor:
- `cargo test -p nodus-algo -p graphblas-sys --features graphblas-sys/system --test read_path_oracle -> 13 passed, 0 failed (includes the compiled-vs-interpreted predicate tests)`
- `cargo test -p nodus-core -p nodus-store -p nodus -p graphblas-sys --features graphblas-sys/system -> ALL PASS (nodus-core lib 137 passed/1 ignored; nodus-store lib 81 passed/2 ignored + checkpoint_fuzz 8 + log_fuzz 6 + log_tail_fuzz 6; nodus lib 24 passed/1 ignored + integration tests analytics 8, fork_process 1, golden_queries 25, interchange 14, kill_process 2, maintenance 4, no_graphblas_in_api`

Notes: The repo itself records that this task 'did not really pay' and was not taken further. Semantic correctness of predicates is DONE; the 'vectorised' word of the title is not.

Verifier: Agree PARTIAL. V0-SCAFFOLD-STATUS 37.7 confirms compiled scalar predicate only, 1.0-1.4x, 'did not really pay'; no 10^7 benchmark; no vectorised column mask.

### T-032

**NOT STARTED** — Indexes: hash equality index per (label,prop); optional BTree range index  
Definition used: PLAN.v4 section I.2 WS3 note: 'Indexes T-032 deferred to v1 unless v0 users need them'; v4 Part II 'WS8/WS9 ... indexes (T-032)'. Text: v1 'hash equality index per (label, prop); optional BTree range index; maintained under writer, rebuilt on recovery - oracle tests; lookup << scan in benchmark'; v2 'Hash / ordered indexes'. v5 lists T-030-T-033 under 'Everything else unchanged' but D-22 and design/08-phase-p.md:64 keep it deferred pending P-005 interview results.

- **NOT met**: hash equality index per (label, prop)  
  Evidence: grep -rniE 'IndexLookup|equality index|hash index' crates --include=*.rs -> no implementation (only unrelated BTreeMap uses); no IndexLookup operator in nodus-algo/ir.rs; label scan and filter_mask scan columns (query.rs:282)
- **NOT met**: optional BTree range index  
  Evidence: none
- **NOT met**: maintained under writer; rebuilt on recovery  
  Evidence: none; checkpoint load (checkpoint.rs:1675) has no index rebuild step
- **NOT met**: oracle tests; lookup << scan benchmark  
  Evidence: none

**Missing:** Everything. Deliberately deferred (decision-log.md:52 D-22 'T-032 deferred out of v0 unless P users need it'; REPOSITORY-STATUS.md 'API | Scoped planner/statistics and indexes ... Indexes remain deliberately deferred unless users need them'). The 'unless users need them' condition cannot be evaluated until P-005 (EXTERNAL) completes.

Commands run by the auditor:
- `grep -rniE 'IndexLookup|equality index|hash index|btree' crates --include=*.rs -> no index implementation`
- `git log --oneline | grep -iE 'index|T-032' -> only unrelated commit 'slot-indexed frontier'`

Notes: Not SUPERSEDED: it is deferred, not dropped or replaced; it stays in the plan as a conditional item. Ambiguity: v5's 'unchanged' list names T-030-T-033 as v0 tasks, but the v4 deferral it inherits says otherwise.

Verifier: Agree NOT_STARTED. grep finds no index implementation (no IndexLookup/create_index/equality index); D-22 defers it. Deferred, not superseded.

### T-033

**PARTIAL** — Catalog + schema rules (widening, Any, staged import)  
Definition used: PLAN.v4 section I.2 WS3 ('Catalog + schema rules (widening, Any, staged import) . 1 . T-030'); v2 T-033' added 'optional declarations'; v1 'labels, relation types, hyperedge types + roles, property columns + types; catalog versioning' + Q-05 strict-schema DDL (not carried forward); v5 R5 M-2 adds 'catalog caps types x roles (default 1 024) and reports counts'.

- met: widening  
  Evidence: columns.rs Column::widen_to, numeric_widen_target (I64->F64 only); tests widening_i64_then_f64_reads_back_both_old_and_new_values_correctly, widening_across_a_chunk_boundary_rewrites_every_chunk pass
- met: Any fallback  
  Evidence: columns.rs Column::convert_to_any; test incompatible_types_fall_back_to_any_and_preserve_prior_values passes
- met: staged import validation  
  Evidence: crates/nodus/src/io/mod.rs:11, csv.rs:26-34, matrix_market.rs, hif.rs: three stages schema -> ids -> commit, each to completion, a rejected document leaves the DB untouched; crates/nodus/tests/interchange.rs 14 passed. Applies to the importers only, not to a generic column-level batch API.
- **NOT met**: a catalog (labels, relation types, hyperedge types + roles, columns with types)  
  Evidence: No catalog type in nodus-core: snapshot.rs:149-151 doc 'No catalog/schema layer exists yet'; relations/hyper-relations/columns are plain HashMap<String,...>; WriteTxn keeps Vec<String> name lists (database.rs:1286-1290); the only 'Catalog' is private to nodus-store checkpoint.rs (V0-SCAFFOLD-STATUS.md:2802 'not a schema - no inferred column types, no constraints'). Labels are Bool columns '@label:L' (database.rs:38). declare_column(name) takes no type (database.rs:1543).
- **NOT met**: (v2) optional type declarations; (v5 M-2) types x roles cap default 1024 with counts reported  
  Evidence: no declared-type API except CsvOptions::types (csv.rs); grep for a relation/role cap -> none

**Missing:** A real schema catalog: declared/inferred column types visible and enforceable, label/relation/role registry as a first-class object with versioning, the 1,024 types x roles cap with reported counts, and staged validation as a column-level batch API (today only the CSV/MatrixMarket/HIF importers stage).

Commands run by the auditor:
- `cargo test -p nodus-core -p nodus-store -p nodus -p graphblas-sys --features graphblas-sys/system -> ALL PASS (nodus-core lib 137 passed/1 ignored; nodus-store lib 81 passed/2 ignored + checkpoint_fuzz 8 + log_fuzz 6 + log_tail_fuzz 6; nodus lib 24 passed/1 ignored + integration tests analytics 8, fork_process 1, golden_queries 25, interchange 14, kill_process 2, maintenance 4, no_graphblas_in_api`
- `grep -rniE 'catalog' crates --include=*.rs -l -> only checkpoint.rs, snapshot.rs/columns.rs/hyper_relation.rs (doc comments), query.rs`

Notes: The two schema RULES named in the task (widening, Any) and staged import are built; the catalog named in the title is not.

Verifier: Agree PARTIAL. widening (I64->F64) and Any fallback exist in columns.rs:151-408; CSV staged validation exists; no catalog (snapshot.rs:149 states none).

### T-040

**DONE** — Snapshot (immutable matrices, columns, generations), read()/write()  
Definition used: PLAN.v2 WS4 line 214 ('Snapshot (immutable matrices, columns, generations), read() / write() . 2 . T-021, T-023, T-030 . TSan-clean readers vs writer'); v3 'T-040 ... unchanged'; v1 criterion 'TSan-clean test: N readers hammering BFS while a writer commits'. v4/v5 place it in the unfunded v1 design (Part II WS4); built anyway under the owner override (V0-SCAFFOLD-STATUS.md section 0).

- met: immutable Arc Snapshot holding matrices, columns, generations  
  Evidence: crates/nodus-core/src/snapshot.rs:157-164 Snapshot{vertex_allocator, edge_allocator, structural/identified/hyper (published read-only levels), columns}; Snapshot is Sync by auto-trait (test snapshot_is_sync_by_construction_no_unsafe_impl_needed); facade crates/nodus/src/snapshot.rs
- met: read() returns a snapshot (O(1)); write() takes the writer slot  
  Evidence: snapshot.rs:693 Database::read() = Arc::clone; crates/nodus/src/database.rs:843 Database::write() -> WriteTxn; writer_busy mutex/condvar (database.rs:1300-1310)
- met: TSan-clean test: readers vs a committing writer  
  Evidence: snapshot.rs:1091 readers_share_one_arc_snapshot_concurrent_graphblas_accessors_are_correct (1 writer x 20 commits, 4 readers; shared Arc<Snapshot> cross-checked) - passes in the normal suite AND I re-ran it under TSan (nightly, -Zsanitizer=thread, Rust side instrumented against system GraphBLAS): 0 ThreadSanitizer reports, test ok. Fully instrumented (C included) macOS runs are recorded in docs/V0-SCAFFOLD-STATUS.md:6753-6792 (section 36.3, with a control that reproduces 5+2 races when the fix is reverted) and :7971 (section 44, post guard-removal tree): 0 reports. NOT re-run by me: the instrumented-C build (vendored GraphBLAS absent in this worktree; hours).
- not checkable: (v1) readers 'hammering BFS'  
  Evidence: the TSan'd test uses has_edge/degree_out/neighbours_out accessors, not a BFS; nodus/tests/maintenance.rs a_background_compactor_folds_levels_while_commits_continue adds concurrent compaction; no TSan run of nodus-algo BFS vs writer found

Commands run by the auditor:
- `cargo test -p nodus-core -p nodus-store -p nodus -p graphblas-sys --features graphblas-sys/system -> ALL PASS (nodus-core lib 137 passed/1 ignored; nodus-store lib 81 passed/2 ignored + checkpoint_fuzz 8 + log_fuzz 6 + log_tail_fuzz 6; nodus lib 24 passed/1 ignored + integration tests analytics 8, fork_process 1, golden_queries 25, interchange 14, kill_process 2, maintenance 4, no_graphblas_in_api`
- `TSan: env RUSTFLAGS='-Zsanitizer=thread -Cdebuginfo=1' RUSTC=<nightly> DYLD_INSERT_LIBRARIES=librustc-nightly_rt.tsan.dylib <nightly cargo> test -Zbuild-std --target aarch64-apple-darwin -p nodus-core --features graphblas-sys/system --lib -- --exact snapshot::tests::readers_share_one_arc_snapshot_concurrent_graphblas_accessors_are_correct -> 1 passed, 0 ThreadSanitizer lines (scratchpad plan-audit`

Notes: DONE on macOS evidence only. Linux TSan (.github/workflows/concurrency.yml) has never run (no remote/runner: REPOSITORY-STATUS.md). loom model checking (T-084, other partition) is absent. Snapshot internals differ from the plan's Base+Delta: per-relation levels (D-15') are used.

Verifier: Agree DONE. Independently confirmed the cited concurrent-reader test passes in nodus-core (137 passed) and the TSan re-run log (D-tsan.log) shows ok with 0 reports; docs 36.3 records fully instrumented macOS TSan with a revert control. Caveats: macOS only, Linux CI never run; v1 'BFS hammering' wording not literally tested (v2 wording 'readers vs writer' in force); loom is T-084, outside this partition.

### T-041

**DONE** — WriteTxn: mutation buffer, read-your-writes, constraints, commit/rollback  
Definition used: PLAN.v2 WS4 line 215 ('WriteTxn: mutation buffer, read-your-writes over Base (+) Delta, constraints, commit/rollback . 3 . T-040, S-04''); v3 'unchanged'; v1 adds 'constraint checks (dangling endpoints, type/role validity)'. v1-design (unfunded in v4/v5), built under the owner override.

- met: read-your-writes  
  Evidence: database.rs:1276 doc 'Reads inside the transaction see its own uncommitted writes'; get_property reads working state (database.rs:1638); crates/nodus/tests/no_graphblas_in_api.rs:140-150 txn.members(...)/contains_vertex after remove_hyperedge/remove_vertex inside one open txn; test passes
- met: constraints (dangling endpoints, type/role validity)  
  Evidence: no_graphblas_in_api.rs:140-148 asserts Error::StaleId, WrongRelationKind, UnknownName, UnknownRole, NameAlreadyExists, InvalidRoles; core tests stale_vertex_and_edge_ids_are_rejected (hyper_relation.rs:1201), structural_rejects_stale_vertex (relation.rs:2140)
- met: commit / rollback  
  Evidence: WriteTxn::commit (database.rs:1354), abort (database.rs:1487), Drop discards (database.rs:1301); no_graphblas_in_api.rs:155-159 abort leaves no ghost vertex; nodus-oracle harness random sequences with 12% aborts (nodus-oracle/src/lib.rs:223,486) verified against the model + check() after every step

Commands run by the auditor:
- `cargo test -p nodus-core -p nodus-store -p nodus -p graphblas-sys --features graphblas-sys/system -> ALL PASS (nodus-core lib 137 passed/1 ignored; nodus-store lib 81 passed/2 ignored + checkpoint_fuzz 8 + log_fuzz 6 + log_tail_fuzz 6; nodus lib 24 passed/1 ignored + integration tests analytics 8, fork_process 1, golden_queries 25, interchange 14, kill_process 2, maintenance 4, no_graphblas_in_api`
- `cargo test -p nodus-oracle -p graphblas-sys --features graphblas-sys/system --test maintenance -> 11 passed`

Notes: Dependency S-04' (fold-policy measurement) is a separate item. Aborted-txn id staleness covered by snapshot.rs:929,958 tests.

Verifier: Agree DONE (judged by intent: private working copy rather than Base+Delta). nodus 24 lib + no_graphblas_in_api 4 + nodus-oracle differential 9 + maintenance 11 all re-run and pass.

### T-042

**DONE** — Commit pipeline: log append+fsync -> apply -> fold per policy -> publish; failure leaves old snapshot; NeedsReopen  
Definition used: PLAN.v3 line 146 T-042'' ('Commit pipeline: log append + fsync (group commit optional) -> apply to writer copies -> fold per policy -> publish; NeedsReopen state on apply failure . 2 . T-041, T-050'''); v5 D-26 adds 'writer retries the durable-but-unapplied commit when snapshots drain; NeedsReopen only if retry also fails'. v1: 'failure at any step leaves the previous snapshot intact . crash-injection tests'.

- met: log append + fsync before publish (group commit optional)  
  Evidence: crates/nodus/src/database.rs:1431-1445 commit_working: encode ops -> enforce_log_bound -> wal.log.append_transaction (fsync/F_FULLFSYNC) -> publish_attempt -> db.install; group commit opt-in DurableOptions::group_commit with commit_grouped. Ordering nuance: mutations are applied to the writer's private working copy during the txn BEFORE the log append (not after, as the plan's arrow order reads); the observable property - durable before visible - holds and is tested.
- met: fold per policy -> publish  
  Evidence: publish_attempt(&db, working, policy, &mut stats) with CompactionPolicy (EveryCommit default, SizeTiered, Deferred); nodus-oracle sweeps all POLICIES (11 maintenance tests pass)
- met: failure leaves previous snapshot intact; NeedsReopen on apply failure after bounded retry  
  Evidence: database.rs:1448-1466 retry once after wait_for_readers(drain_wait) from base+ops, then mark_failed + Error::NeedsReopen; durable_tests.rs:371 a_failed_publish_after_a_durable_commit_retries_once_then_needs_reopen passes; log append failure poisons the handle and publishes nothing (database.rs:1436-1440)
- met: crash behaviour  
  Evidence: durable_tests.rs:306 torn_final_commit_is_all_or_nothing_at_every_byte_and_bit_position; :423 the_log_is_bounded_and_the_writer_waits_for_a_checkpoint; :793-845 group commit tests; crates/nodus/tests/kill_process.rs 2 passed in the default run (8 seeds, real SIGKILL, ~13 s). REPOSITORY-STATUS.md records a 300-seed release kill campaign (not re-run by me)

Commands run by the auditor:
- `cargo test -p nodus-core -p nodus-store -p nodus -p graphblas-sys --features graphblas-sys/system -> ALL PASS (nodus-core lib 137 passed/1 ignored; nodus-store lib 81 passed/2 ignored + checkpoint_fuzz 8 + log_fuzz 6 + log_tail_fuzz 6; nodus lib 24 passed/1 ignored + integration tests analytics 8, fork_process 1, golden_queries 25, interchange 14, kill_process 2, maintenance 4, no_graphblas_in_api`

Notes: Limits stated by the repo and not criteria of this task: power loss / lying fsync not demonstrated (SIGKILL keeps the page cache); group commit unproven under a failing flush. The '>= 30 fail points x 20 seeds' matrix belongs to T-081 (other partition).

Verifier: Agree DONE. durable_tests (incl. a_failed_publish_after_a_durable_commit_retries_once_then_needs_reopen) and kill_process re-run and pass; nodus-store 81 passed. No numeric criterion in the task text (the 30x20 matrix belongs to T-081).

### T-043

**NOT STARTED** — COW chunk versioning for columns  
Definition used: PLAN.v2 line 217 ('COW chunk versioning for columns . 2 . T-040 . 1 000 commits do not multiply column memory'); v3 'T-043 unchanged'; v1 'per-column versioned chunks so a snapshot does not copy all properties per commit . memory benchmark: 1000 commits do not multiply column memory'.

- **NOT met**: per-column versioned chunks so a commit does not copy all properties  
  Evidence: crates/nodus-core/src/snapshot.rs:227 Snapshot::to_working: `columns: self.columns.clone()` - a deep clone of every Column on every commit (Column derives Clone, columns.rs:306; chunks are owned Vec<Option<Chunk>> with owned typed Vecs, no Arc/versioning, columns.rs:276-312). snapshot.rs:701 doc admits 'plus a clone of the two slot allocators and the columns'.
- **NOT met**: memory benchmark: 1000 commits do not multiply column memory  
  Evidence: no such benchmark in nodus-bench, docs/memory-model.md or lane-notes (only single-commit column measurements); with N snapshots pinned, each holds a full column copy

**Missing:** Chunk-level copy-on-write (Arc'd chunks, clone-on-first-write) and the 1,000-commit memory benchmark. Note structural/identified/hyper relations DO have O(changes) persistent levels (V0-SCAFFOLD-STATUS.md sections 24-27); columns were not given the same treatment.

Commands run by the auditor:
- `grep -n columns crates/nodus-core/src/snapshot.rs -> :227 columns: self.columns.clone(); :701 doc comment`
- `columns.rs:306 struct Column{chunks: Vec<Option<Chunk>>,...} with #[derive(Debug, Clone)] -> deep clone`

Notes: Per-commit cost is O(total property bytes), and is paid even by a commit that touches no property.

Verifier: Agree NOT_STARTED. Verified Column is #[derive(Clone)] with Vec<Option<Chunk>> of owned Vecs and the snapshot-to-working conversion does columns: self.columns.clone() (snapshot.rs:227): a deep copy per write txn; no Arc'd chunks, no 1000-commit memory test.

### T-044

**PARTIAL** — Epoch-based slot reclamation  
Definition used: PLAN.v2 line 218 ('T-044 (new) Epoch-based slot reclamation: snapshot registry, oldest-live-epoch, retire queue drain . 1 . T-040, T-020' . proptest: no slot reused while an older snapshot is alive'); v3 'T-044 unchanged'; v4/v5 Part II 'epoch retirement' (unfunded v1), built under the owner override.

- met: snapshot registry  
  Evidence: crates/nodus-core/src/maintenance.rs:291 SnapshotRegistry (weak refs to every published snapshot); snapshot.rs:591,669 live_snapshots()
- met: oldest-live-epoch  
  Evidence: maintenance.rs:319 oldest_live_epoch(); snapshot.rs:661 and :751 begin_slot_retirement(slot_reuse, self.oldest_live_epoch())
- met: retire queue drain  
  Evidence: crates/nodus-core/src/id.rs:286-295 retired: Vec<(slot,epoch)>, :495 release_retired(oldest_live_epoch); checkpoint records retired slots as reusable (commit e59f1da)
- not checkable: proptest: no slot reused while an older snapshot is alive  
  Evidence: Deterministic test crates/nodus-oracle/tests/maintenance.rs:169 epoch_retirement_delays_slot_reuse_until_the_oldest_pin_is_released asserts exactly the property (Immediate reuses at once; EpochRetired does not while pinned, does after unpin) - passes. Randomised: 60-seed sweeps with random pins/unpins under SlotReusePolicy::EpochRetired (maintenance.rs:50,65) verify pinned snapshots equal their model and check() clean after every step, but do NOT directly assert 'no slot reuse while an older snapshot lives'; no proptest crate (hand-rolled SplitMix64, nodus-oracle/Cargo.toml:12).
- **NOT met**: enabled by default  
  Evidence: Opt-in only: SlotReusePolicy::Immediate remains the default (nodus/tests/maintenance.rs:49 defaults_are_unchanged; REPOSITORY-STATUS.md 'opt-in built; default unchanged'). The task text does not demand default.

**Missing:** A randomised property assertion of 'no slot reused while an older snapshot is alive' (only one deterministic scenario asserts it directly). Opt-in / default-off; 'EpochRetired + group_commit' documented as untested (database.rs group_commit doc).

Commands run by the auditor:
- `cargo test -p nodus-oracle -p graphblas-sys --features graphblas-sys/system --test maintenance -> 11 passed, incl. epoch_retirement_delays_slot_reuse_until_the_oldest_pin_is_released and deferred_policy_with_compaction_pins_and_epoch_retirement_matches_the_oracle`
- `cargo test -p nodus-core -p nodus-store -p nodus -p graphblas-sys --features graphblas-sys/system -> ALL PASS (nodus-core lib 137 passed/1 ignored; nodus-store lib 81 passed/2 ignored + checkpoint_fuzz 8 + log_fuzz 6 + log_tail_fuzz 6; nodus lib 24 passed/1 ignored + integration tests analytics 8, fork_process 1, golden_queries 25, interchange 14, kill_process 2, maintenance 4, no_graphblas_in_api`

Notes: Mechanism complete and tested; PARTIAL only because the literal acceptance criterion (randomised no-reuse property) is not directly asserted. If the owner treats the deterministic test plus pinned-reader sweeps as the 'proptest', it is DONE.

Verifier: Agree PARTIAL. Mechanism built; oracle maintenance suite (11 tests) re-run and passes; the randomised sweeps do not directly assert 'no slot reused while an older snapshot is alive' (only the deterministic test at maintenance.rs:169 does) and no proptest crate is used; opt-in, default Immediate.

### T-050

**DONE** — Append-only log: encoding, CRC32C, framing, torn-write detection, fsync/group commit; decoder fuzzed; prefix property  
Definition used: PLAN.v3 line 149 T-050'' ('record encoding, CRC32C, framing, torn-write detection, fsync/group commit; decoder fuzzed; property test: any prefix replays to a prefix of committed txns . 2.5 . T-030'); supersedes v2 T-050' (redb KV evaluation, dropped by v3 'own log, not KV') and v1 T-050 (cargo-fuzz).

- met: record encoding + CRC32C + Begin/Commit framing  
  Evidence: crates/nodus-store/src/record.rs:1-60 (len u32 | crc32c u32 | kind u8 | payload; Begin/Commit/Data), crc32c.rs (slice-by-8), segment.rs, log.rs
- met: torn-write detection; Log::open truncates to last Commit  
  Evidence: log.rs:77 Log::open, :348 replay; tests log::tests::replay_on_truncated_file_returns_only_the_valid_prefix, log_crash_tests (crash at every step incl. rollover, power-loss models; part of nodus-store 81 passed), TAIL manifest for deleted final segments (tail.rs; log_tail_fuzz.rs: 6 passed)
- met: fsync / group commit options  
  Evidence: fsync.rs:1-36 F_FULLFSYNC on macOS; Log::append_group (log.rs:249) one write + one fsync; DurableOptions::group_commit
- met: decoder fuzzed  
  Evidence: crates/nodus-store/tests/log_fuzz.rs deterministic seeded mutation harness (bit flips, splats, truncation, duplication, deleted/swapped segments; not cargo-fuzz - v1's cargo-fuzz wording is not in force): 6 passed in 154 s; no returned record with a bad CRC; seeded_mutation_sweep (:476)
- met: property: any prefix of a valid log replays to a prefix of committed txns  
  Evidence: log_fuzz.rs:342 truncating_the_last_segment_at_every_offset_exposes_exactly_the_committed_prefix and :309 every_single_bit_flip_exposes_exactly_the_transactions_before_the_damage (exhaustive over every offset, stronger than a sampled proptest); log::tests::property_many_records_across_segments_replay_in_order; durable_tests.rs:306 at database level

Commands run by the auditor:
- `cargo test -p nodus-core -p nodus-store -p nodus -p graphblas-sys --features graphblas-sys/system -> ALL PASS (nodus-core lib 137 passed/1 ignored; nodus-store lib 81 passed/2 ignored + checkpoint_fuzz 8 + log_fuzz 6 + log_tail_fuzz 6; nodus lib 24 passed/1 ignored + integration tests analytics 8, fork_process 1, golden_queries 25, interchange 14, kill_process 2, maintenance 4, no_graphblas_in_api`

Notes: No 24h fuzz run (that is T-083, other partition). Crashes are simulated + SIGKILL; not a real power cut (recorded limitation in REPOSITORY-STATUS.md).

Verifier: Agree DONE. nodus-store lib 81 passed, log_fuzz 6, log_tail_fuzz 6 re-run; log_fuzz has exhaustive bit-flip and every-offset truncation tests asserting the committed-prefix property. Fuzz is a deterministic seeded harness (not cargo-fuzz; the 24h run is T-083).

### T-051

**PARTIAL** — Streaming checkpoint writer (container views + columns + generations + catalog), MANIFEST, peak-memory test  
Definition used: PLAN.v4 section I.2 WS5 ('Streaming checkpoint writer from container views + columns + generations + catalog; MANIFEST; peak-memory test . 2.5 . T-014, T-030'; v5 'unchanged'); v3 T-051'' added numeric bound 'peak-memory test (<= container view + 64 MB)'; v2 T-051' 'peak memory bounded by the largest relation'; v1 T-051 'MANIFEST atomic rename; runs from a read snapshot'.

- met: streaming writer of relations, identified triples, columns, catalog, generations  
  Evidence: crates/nodus-store/src/checkpoint.rs (save streams BOOL CSR in two passes over level rows, 8 KiB output buffer, incremental CRC32C; lane-notes/checkpoint-streaming.md); format v2 (checkpoint.rs:158)
- met: MANIFEST by atomic rename (+ orphan GC)  
  Evidence: checkpoint.rs:1409 MANIFEST write, tmp+fsync+rename+dir fsync, GC of unreferenced snap/* (checkpoint.rs:1530); crash-at-every-step tests (checkpoint.rs:2857..) pass in nodus-store lib (81 passed)
- met: peak memory bounded (v3: <= container view + 64 MB)  
  Evidence: I RAN: target/release/nodus-bench checkpoint --kind structural --edges 1000000 --phase build-save -> save_peak_live_delta=9154 bytes, rss_after_save==rss_after_build; --edges 10000000 -> save_peak_live_delta=9176 bytes (flat in N), save 1.70 s, 92.4 MB file. Matches docs/measurements/consolidation/checkpoint-save-1m.jsonl (8,812 B). Caveat: the historical LiveJournal run (docs/measurements/real-datasets/checkpoint-lj.jsonl, save_peak_live_delta 2.2 GB) was the PRE-streaming writer.
- **NOT met**: a peak-memory TEST (automated, regression-guarded)  
  Evidence: No test in nodus-store/nodus-bench asserts a heap/RSS bound for save (grep GlobalAlloc/peak_live in crates/nodus-store -> none; nodus-bench/tests/metering.rs tests only the meter). Evidence is a manually run benchmark; lane-notes/checkpoint-streaming.md: 'No save-memory benchmark was rerun' at that commit, and 'crash-simulation memory cannot demonstrate production memory use'.
- not checkable: 'from container views'  
  Evidence: Plan wording describes streaming from GraphBLAS container views; implementation streams from Rust-owned immutable level rows (nodus-core level.rs), the post-D-33'' architecture - judged by intent, acceptable
- not checkable: identified relations / catalog streamed  
  Evidence: REPOSITORY-STATUS.md: catalog is still one buffered file; identified side tables ~179 B/edge on load; save of triples streams. Catalog is only a name/kind stand-in (see T-033)

**Missing:** An automated peak-memory test (regression guard) rather than a manually-run benchmark. Catalog content is a stand-in (T-033).

Commands run by the auditor:
- `target/release/nodus-bench checkpoint --kind structural --edges 1000000 --phase build-save -> save_peak_live_delta 9154 B, file 9.45 MB, rss unchanged by save`
- `target/release/nodus-bench checkpoint --kind structural --edges 10000000 --phase build-save -> save_peak_live_delta 9176 B, save 1.70 s, rss unchanged by save`
- `cargo test -p nodus-core -p nodus-store -p nodus -p graphblas-sys --features graphblas-sys/system -> ALL PASS (nodus-core lib 137 passed/1 ignored; nodus-store lib 81 passed/2 ignored + checkpoint_fuzz 8 + log_fuzz 6 + log_tail_fuzz 6; nodus lib 24 passed/1 ignored + integration tests analytics 8, fork_process 1, golden_queries 25, interchange 14, kill_process 2, maintenance 4, no_graphblas_in_api`

Notes: Functionally complete and measured; PARTIAL only on the literal word 'test'. If the owner accepts a recorded benchmark as the 'test', this is DONE.

Verifier: Agree PARTIAL. grep of crates/nodus-store and nodus-bench/tests finds no test asserting a save memory bound; evidence is a benchmark (checkpoint-save-1m.jsonl exists, rust_heap/rss flat). Plan text literally says 'peak-memory test'.

### T-052

**PARTIAL** — Load / recovery: container load + column chunks + index rebuild + invariant check; timed at 10^7 and 10^8 edges  
Definition used: PLAN.v4 section I.2 WS5 ('Load: container load + column chunks + index rebuild + invariant check; timed at 10^7 and 10^8 edges . 1.5 . T-051, T-025'; v5 'unchanged'). v3 T-052'' (v1 durable recovery): 'Recovery + replay strategy measurement (batched setElement+wait vs container append+rebuild) at 10^7 and 10^8 edges; open-time model published'; v1/v2: '10^7-edge recovery timed and recorded'.

- met: container load + column chunks  
  Evidence: checkpoint.rs:1675 load_with_limit; streaming 64 KiB-window load with CRC (REPOSITORY-STATUS.md; lane-notes/streaming-load.md); round-trip oracle tests in nodus-store (81 passed) and checkpoint_fuzz (8 passed)
- met: invariant check after load  
  Evidence: checkpoint.rs:1764 `let report = snapshot.check(); if !report.is_clean() -> CheckpointError::Corrupt`; the_unmutated_corpus_loads_and_checks_clean passes
- not checkable: index rebuild  
  Evidence: vacuous: no indexes exist (T-032 NOT_STARTED); nothing to rebuild
- met: timed at 10^7 edges  
  Evidence: I RAN on the current tree: nodus-bench checkpoint --kind structural --edges 10000000 --phase load (isolated process) -> load_ms=123.9, load heap delta 5.07 MB, rss_after_load 97 MB. Earlier recorded (pre-streaming-load revision): docs/V0-SCAFFOLD-STATUS.md:7723-7740 structural 10^7 7.49 s, identified 10^7 37.7 s (current identified/hyper 10^7 not re-run). Larger real data: LiveJournal 68,475,391 entries load 34.3 s (docs/measurements/real-datasets/checkpoint-lj.jsonl, pre-streaming-load).
- **NOT met**: timed at 10^8 edges  
  Evidence: docs/V0-SCAFFOLD-STATUS.md:7710 '10^8 was not attempted'; docs/design/05-persistence.md:133 'Load timing at 10^7/10^8 edges (T-052) is still not measured' (stale for 10^7); no 10^8 record in docs/measurements. I did not run 10^8 (about 12 GB build RSS on a shared 24 GB machine under load).
- **NOT met**: (v3) replay-strategy measurement (batched setElement+wait vs append+rebuild) and published open-time model  
  Evidence: grep -ri 'open-time|replay strategy' docs -> nothing; WAL replay is implemented (batched replay, durable_tests.rs:609) but there is no timing/model of log replay at 10^7/10^8

**Missing:** 10^8-edge load timing; current-revision timings for identified/hyper at 10^7 and for the real-data LJ run (pre-streaming-load); log-replay (open-time) measurement and model; docs/design/05-persistence.md:133 is stale and should be corrected. Index rebuild is vacuous until T-032.

Commands run by the auditor:
- `target/release/nodus-bench checkpoint --kind structural --edges 10000000 --phase load --dir <saved 10^7 checkpoint> -> load_ms 123.9, load_peak_live_delta 5,066,251 B, load_rss_isolated true`
- `target/release/nodus-bench checkpoint --kind structural --edges 1000000 --phase load -> load_ms 12.2, heap delta 566,245 B`
- `cargo test -p nodus-core -p nodus-store -p nodus -p graphblas-sys --features graphblas-sys/system -> ALL PASS (nodus-core lib 137 passed/1 ignored; nodus-store lib 81 passed/2 ignored + checkpoint_fuzz 8 + log_fuzz 6 + log_tail_fuzz 6; nodus lib 24 passed/1 ignored + integration tests analytics 8, fork_process 1, golden_queries 25, interchange 14, kill_process 2, maintenance 4, no_graphblas_in_api`

Notes: Load is fast and invariant-checked; the plan's 10^8 number is the missing piece.

Verifier: Agree PARTIAL. Confirmed no 10^8 load timing anywhere in docs/measurements (the t085 1e8 file is a memory-model build, not a load timing); V0-SCAFFOLD-STATUS 39.1 states '10^8 was not attempted'; no open-time/replay model.

### T-053

**DONE** — Checkpoint policy, log truncation, format-version fields  
Definition used: PLAN.v2 line 224 ('Checkpoint policy, log truncation, format-version fields . 0.5 . T-052''); v3 'T-053, T-054 unchanged'; v1 added 'MANIFEST versioning/format-version field; upgrade path stub'; v5 D-23 'log bound enforced: forced checkpoint + writer backpressure'.

- met: checkpoint policy  
  Evidence: crates/nodus/src/database.rs:~950 DurableOptions{log_bound_percent:10, min_log_bound_bytes:4 MiB, segment_size_bytes, group_commit}; enforce_log_bound forces a checkpoint and blocks the writer (durable_tests.rs:423 the_log_is_bounded_and_the_writer_waits_for_a_checkpoint passes, :668 group variant); explicit checkpoint()/checkpoint_concurrent()/spawn_checkpoint() (durable_tests.rs:982-992 pass)
- met: log truncation  
  Evidence: crates/nodus-store/src/log.rs:168 Log::reset (TAIL removed first, segments removed newest-first with dir fsync); watermark in MANIFEST (format.md section 9); durable_tests.rs:458 crash_between_checkpoint_publish_and_log_reset_does_not_double_apply passes
- met: format-version fields  
  Evidence: every checkpoint file and the MANIFEST carry magic + u32 version (checkpoint.rs:158 FORMAT_VERSION=2, :1409 MANIFEST header; UnsupportedVersion{found,max_known}; a_version_1_checkpoint_is_rejected_with_a_versioned_error passes); TAIL manifest has its own version ('NDLT'). Log segment files have no header/version.
- **NOT met**: (v1 only) upgrade path stub  
  Evidence: docs/format.md:529-534 'there is no migration path' (v1 checkpoints rejected); appears only in v1 text, not in force

Commands run by the auditor:
- `cargo test -p nodus-core -p nodus-store -p nodus -p graphblas-sys --features graphblas-sys/system -> ALL PASS (nodus-core lib 137 passed/1 ignored; nodus-store lib 81 passed/2 ignored + checkpoint_fuzz 8 + log_fuzz 6 + log_tail_fuzz 6; nodus lib 24 passed/1 ignored + integration tests analytics 8, fork_process 1, golden_queries 25, interchange 14, kill_process 2, maintenance 4, no_graphblas_in_api`

Notes: Gaps recorded by the repo beyond this task's text: default checkpoint() is synchronous on the writer slot; per-segment watermark truncation not built (log is discarded only if no commit landed during a concurrent save); log segments carry no version header.

Verifier: Agree DONE. No numeric criterion; checkpoint policy (log bound 10%), Log::reset truncation, version fields all tested (nodus-store and nodus durable tests pass). Note the concurrent-checkpoint path keeps the whole log if a commit landed during the save (REPOSITORY-STATUS.md line 83): truncation is correct but not per-segment.

### T-054

**PARTIAL** — docs/format.md - on-disk format documentation  
Definition used: PLAN.v4 section I.2 WS5 ('docs/format.md . 1 . T-051'); v2/v3 same text with dependency T-053; v1 wording 'all on-disk structures, byte-exact'. v4 (latest) scopes it to the v0 save/load checkpoint.

- met: docs/format.md exists and specifies the checkpoint format byte-exactly  
  Evidence: docs/format.md:204-693 sections 6-15: layout, primitives, header, MANIFEST (28 B), catalog, object files, write protocol/GC, compatibility rules, worked example with hexdump. I independently recomputed the example's CRC32C values with a reference implementation: MANIFEST 0xdac5ab2d and catalog trailer 0x550b28df match docs/format.md:571,597. FORMAT_VERSION=2 matches checkpoint.rs:158.
- met: interchange formats (MatrixMarket/CSV/HIF)  
  Evidence: docs/format.md:16-200 sections 1-5
- **NOT met**: (v1) ALL on-disk structures byte-exact: D-23 log segments/records, TAIL manifest, WAL operation payload encoding, lock files  
  Evidence: docs/format.md:516-522 says the D-23 log 'is not part of the checkpoint format' and only summarises its durability protocol; the record layout is documented only in code comments (crates/nodus-store/src/record.rs:1-30), TAIL in docs/design/05-persistence.md:315-325, and the facade's WAL op encoding (crates/nodus/src/wal.rs) is not documented outside code. No test pins the worked hexdump to the code (CRC values checked by hand only).

**Missing:** Byte-exact specification of the log (record/segment layout, TAIL manifest 'NDLT', WAL op payload encoding in wal.rs, .checkpoint.lock/lock files) in docs/format.md, if the v1 'all on-disk structures' wording is intended; a test that regenerates the worked-example bytes.

Commands run by the auditor:
- `python3 reference CRC32C (poly 0x82F63B78) over the MANIFEST first 24 bytes -> 0xdac5ab2d; over catalog first 57 bytes -> 0x550b28df (both equal docs/format.md)`
- `cargo test -p nodus-core -p nodus-store -p nodus -p graphblas-sys --features graphblas-sys/system -> ALL PASS (nodus-core lib 137 passed/1 ignored; nodus-store lib 81 passed/2 ignored + checkpoint_fuzz 8 + log_fuzz 6 + log_tail_fuzz 6; nodus lib 24 passed/1 ignored + integration tests analytics 8, fork_process 1, golden_queries 25, interchange 14, kill_process 2, maintenance 4, no_graphblas_in_api`

Notes: DONE under the v4 (checkpoint-only) reading; PARTIAL under v1/v2 intent because the T-050 log and facade WAL formats are specified only in source. Chosen conservatively because the task depends on T-053 in v2 (log/versions).

Verifier: Agree PARTIAL (conservative). format.md fully and verifiably specifies checkpoint + interchange formats, but explicitly excludes the D-23 log and WAL payload encoding (format.md:516-522) which now exists; v1 wording 'all on-disk structures' unmet; under a checkpoint-only v4 reading it would be DONE.

### T-060

**DONE** — Logical IR + typed builder + validation  
Definition used: PLAN.v2 WS6 (v3 'T-060 unchanged'; v4/v5 do not redefine; v1 text also adds 'types/roles exist, variables bound')

- met: Logical IR (D-27)  
  Evidence: crates/nodus-algo/src/ir.rs (PlanOp/RoleOp/Predicate); plan.rs Plan::build; facade explain() crates/nodus/src/query.rs:510
- met: typed Rust builder  
  Evidence: type-state Query<VertexSet>/Query<RowSet> crates/nodus-algo/src/query.rs:74-125; facade VertexQuery/RowQuery/QuerySpec crates/nodus/src/query.rs:26-354
- met: validation: types/roles exist  
  Evidence: QueryError::{UnknownRelation,UnknownHyperRelation,UnknownRole,UnknownColumn} crates/nodus-algo/src/error.rs:20-33; test unknown_relation_name_is_a_query_error_not_a_panic (crates/nodus-algo/tests/golden_queries.rs:184); UnknownRole tests crates/nodus/tests/no_graphblas_in_api.rs:147, crates/nodus-gql/tests/golden_gql.rs:260
- met: validation: variables bound  
  Evidence: Builder has no variables; GQL binder rejects unbound variables: crates/nodus-gql/src/binder.rs:519, tests golden_gql_pipeline.rs:135,568-569, golden_gql_shape.rs:790

Commands run by the auditor:
- `cargo test -p nodus-algo -p nodus-gql --features graphblas-sys/system -- --test-threads=1 -> algo golden_queries 14 passed; gql golden_gql* all passed`

Notes: Judgement on intent: validation is eager (performed as each builder call executes against a Snapshot), not a separate pass over a detached logical IR; 'variables bound' is only meaningful in the GQL layer (builder is a single linear chain). Builder-level unknown-role has no dedicated nodus-algo unit test (covered via facade/GQL tests). Dependency T-033' (catalog) was not built as a catalog; names are validated against snapshot relations/columns. Borderline DONE/PARTIAL; chosen DONE because every named validation has a test.

Verifier: Agreed (borderline). Re-ran no_graphblas_in_api (4 passed, incl. UnknownRole/UnknownName asserts) and algo golden_queries (14 passed). ir.rs confirms the IR is an inspectable record of the chain, not what the executor runs; validation is eager. Plan text (v2) is only the title, no numeric criterion, so DONE kept; downgrade to PARTIAL if a separate validate pass over a detached IR is wanted.

### T-061

**PARTIAL** — Physical operators / relational pipeline (morsel-driven executor)  
Definition used: PLAN.v3 T-061'' (overrides v2 T-061'; v1 T-061 earlier). v4/v5 do not redefine

- **NOT met**: morsel-driven vectorised executor (batches, selection vectors)  
  Evidence: No morsel executor/selection vectors: grep -i 'morsel|selection vector' crates/*/src only hits expand_rows/topology morsel unrolling (topology.rs:23,336) and docs. Batches exist only in gather (RowBatch, crates/nodus-algo/src/gather.rs) and ExpandRows
- met: LabelScan  
  Evidence: Query::label_scan crates/nodus-algo/src/query.rs:155 (generalised to any column; no separate label vector)
- **NOT met**: IndexLookup  
  Evidence: Deferred: crates/nodus-algo/src/ir.rs:12, algo lib.rs:46; no index type exists (T-032 deferred); docs/REPOSITORY-STATUS.md:91
- met: Filter  
  Evidence: Query::filter_mask query.rs:282, ordered predicates ir.rs; tests read_path_oracle.rs, ordered_predicate.rs
- met: ExpandRows (T-029)  
  Evidence: crates/nodus-algo/src/expand_rows.rs, topology.rs:336; tests read_path_oracle.rs 13 passed (run)
- met: HashJoin  
  Evidence: crates/nodus-algo/src/join.rs (inner/outer, build-side selection, V0-SCAFFOLD-STATUS s41); nodus-algo lib unit tests 14 passed (run)
- met: Project / Limit  
  Evidence: query.rs:383,398
- not checkable: Aggregate  
  Evidence: count only in nodus-algo (query.rs:374); SUM/AVG/MIN/MAX/COUNT grouping live in the nodus-gql binding-table evaluator (crates/nodus-gql/src/join.rs), not a nodus-algo physical operator
- met: Gather  
  Evidence: crates/nodus-algo/src/gather.rs (T-026), Query::gather query.rs:336

**Missing:** Morsel-driven vectorised executor with selection vectors; IndexLookup (no index type exists); Aggregate as a physical operator in the builder engine (only in GQL evaluator)

Commands run by the auditor:
- `cargo test -p nodus-algo --features graphblas-sys/system -- --test-threads=1 -> lib 14, analytics 16, golden_queries 14, identified_oracle 3, ordered_predicate 1, read_path_oracle 13, sssp 5 all passed`

Notes: Most individual operators exist and are oracle-tested, but the plan's executor architecture (morsel-driven/selection vectors) and IndexLookup are absent. The builder is eager and HashSet-based, plus a GQL binding-table evaluator.

Verifier: Agreed PARTIAL. Re-confirmed no morsel/selection-vector executor and IndexLookup deferred (ir.rs header).

### T-062

**PARTIAL** — Planner (filter-before-expand, start side, bound/unbound analysis, transpose, semiring)  
Definition used: PLAN.v3 T-062'' (overrides v2 T-062, v1 T-062 'rule-based lowering'); v4/v5 unchanged

- met: filter-before-expand (mandatory)  
  Evidence: Mechanical in the GQL layer only: crates/nodus-gql/src/binder.rs:62 verify_scopes; join.rs plan_clause; test filter_before_expand_is_mechanical crates/nodus-gql/tests/golden_gql.rs:193 (passed). NOT enforced in nodus-algo/facade builder (docs/REPOSITORY-STATUS.md:91 is stale for GQL; V0-SCAFFOLD-STATUS s23 says deferred for the builder)
- met: start-side selection  
  Evidence: crates/nodus-gql/src/join.rs:1-30, plan_clause: starts at variable with fewest candidates, may walk hops backwards
- **NOT met**: bound/unbound variable analysis deciding Collect/Bind placement  
  Evidence: Collect/Bind bridges exist (Query::collect query.rs:433, Gather=Bind, plan.rs BridgeKind) but placement is user-directed (WITH / explicit builder calls), not decided by an analysis; plan.rs is a straight-line classification with no reordering (PlanError uninhabited, plan.rs:131)
- not checkable: transpose use  
  Evidence: Reverse hops chosen by cost (join.rs flip/fan_out) using per-level cached transpose D-08 (V0-SCAFFOLD-STATUS s28); no explicit planner transpose decision beyond direction
- **NOT met**: semiring choice  
  Evidence: No planner semiring selection; set operators are fixed boolean and analytics pick semirings per kernel

**Missing:** Planner in nodus-algo/facade (filter-before-expand not enforced for builder users); automatic bound/unbound Collect/Bind placement analysis; semiring selection

Commands run by the auditor:
- `cargo test -p nodus-gql -p graphblas-sys --features graphblas-sys/system --no-fail-fast -- --test-threads=1 -> golden_gql 10, golden_gql_v2 12, pipeline 25, shape 19, paths 16, kernels 10, fuzz_* pass; conformance_matrix: 8 passed, 1 FAILED (refused_constructs_are_typed_errors_pointing_at_the_construct)`

Notes: Planner exists only inside nodus-gql. FINDING: crates/nodus-gql/tests/conformance_matrix.rs:214 fails on main HEAD 2ed76e4 (matrix lists ~14 constructs as refused that are now implemented: path vars, OR/NOT in WHERE, arithmetic, ORDER BY, SKIP/OFFSET, DISTINCT, UNION ALL, AS aliases). Test-hygiene issue, not an engine bug; the owner should know that the workspace is not fully green.

Verifier: Agreed PARTIAL. Independently re-ran conformance_matrix: refused_constructs_are_typed_errors_pointing_at_the_construct FAILS (8 other tests pass); ~20 rows (N02, E03, Q05, W03, W04, W07, R02, R04, R06-R08, S02, T02) now succeed instead of erroring -> stale matrix, workspace not fully green.

### T-063

**PARTIAL** — Variable-length reachability (*min..max, type alternation, WALK)  
Definition used: PLAN.v2 T-063' (v3 'T-063'' unchanged; v1 T-063 earlier)

- met: *min..max reachability  
  Evidence: Query::reach crates/nodus-algo/src/query.rs:221; nodus-core traversal::reach; tests traversal::tests::oracle_reach_bounded/unbounded across 60 seeds (run: 13 passed)
- **NOT met**: type alternation via cached structural unions  
  Evidence: Alternation supported (oracle_reach_multi_relation_union_matches_reference_across_50_seeds passed) but union computed per iteration at vector level (crates/nodus-core/src/traversal.rs:23-34), NOT a cached structural union matrix; no cache
- met: WALK semantics  
  Evidence: traversal tests unbounded_reach_preserves_walks_past_minimum, reach_dedup_per_endpoint_two_different_length_walks (passed); crates/nodus-algo/tests/golden_queries.rs:408; crates/nodus-gql/tests/golden_gql_paths.rs:135

**Missing:** Cached structural unions of relation matrices (alternation is computed uncached)

Commands run by the auditor:
- `cargo test -p nodus-core --features graphblas-sys/system -- --test-threads=1 traversal -> 13 passed`

Notes: Functional intent met; only the caching optimisation stated in the task text is absent. Conservative PARTIAL.

Verifier: Agreed PARTIAL. traversal.rs header confirms union is a vector-level HashSet union per relation, not a cached structural union; no cache found by grep.

### T-064

**PARTIAL** — Statistics at commit; planner uses them  
Definition used: PLAN.v2 T-064 (v3 unchanged; v1 T-064 listed nnz per relation, label cardinalities, column NDV)

- **NOT met**: statistics collected at commit  
  Evidence: No commit-time statistics: grep -i 'ndv|statistics|cardinalit' crates/*/src finds nothing in nodus-core / nodus commit path
- **NOT met**: nnz per relation / label cardinalities / column NDV (v1 detail)  
  Evidence: none stored; NDV absent
- met: planner uses stats for start-side/ordering  
  Evidence: crates/nodus-gql/src/join.rs:12-20,379: exact candidate-set sizes + sampled average degree (stride sample of ~64 vertices) computed per query

**Missing:** Commit-time collection and persistence of statistics (nnz per relation, label cardinalities, NDV); statistics available to builder/other planners

Notes: Per-query sampling inside nodus-gql substitutes for stored statistics.

Verifier: Agreed PARTIAL. grep finds no commit-time statistics/NDV/cardinality in crates; only per-query sampling in nodus-gql join.rs.

### T-065

**SUPERSEDED** — Result model (rows with typed columns)  
Definition used: PLAN.v1 T-065 (S), explicitly replaced in PLAN.v2 table row 3.1 (docs/PLAN.v2.md:33) and T-026 'new, replaces T-065' (docs/PLAN.v2.md:203)

- met: replaced by T-026 (batched gather operator, rows/s benchmark)  
  Evidence: docs/PLAN.v2.md:33,203; implementation crates/nodus-algo/src/gather.rs (RowBatch, typed rows); T-026's own status belongs to its auditor

Notes: Any status for the replacement belongs to T-026.

Verifier: Agreed SUPERSEDED (PLAN.v2.md:33 and :203 'new, replaces T-065').

### T-066

**PARTIAL** — Algebraic sub-plan operators (SetExpand, Reach, HyperExpand, CoMembership, MaskedMxM, Collect, Bind)  
Definition used: PLAN.v3 T-066'' (overrides v2 T-066 'binding-frontier operators')

- met: SetExpand  
  Evidence: Query::expand crates/nodus-algo/src/query.rs:203
- met: Reach  
  Evidence: query.rs:221
- met: HyperExpand  
  Evidence: query.rs:250; test hyper_expand_connects_buyers_to_sellers_of_their_edges (passed)
- met: CoMembership (frontier form + D-13'' guard)  
  Evidence: crates/nodus-algo/src/comembership.rs:64; tests comembership_frontier_and_matrix_forms_agree, comembership_matrix_form_cardinality_guard_refuses_with_an_estimate (passed)
- **NOT met**: MaskedMxM (set-valued cyclic patterns)  
  Evidence: No masked mxm query operator: comembership.rs:123 is an unmasked H.Hᵀ; cycles are evaluated by per-binding membership tests in Rust (crates/nodus-gql/src/join.rs Verify step); masked mxm only in triangle_count analytics (analytics.rs:391)
- met: Collect  
  Evidence: Query::collect query.rs:433; test collect_bridges_a_row_set_back_to_a_vertex_set... (passed)
- met: Bind  
  Evidence: Gather = Bind bridge, plan.rs BridgeKind::Bind
- met: v2 detail: row-explosion guard  
  Evidence: JOIN_ROW_BUDGET 2,000,000 crates/nodus-gql/src/join.rs:49,600; D-13'' guard in comembership

**Missing:** MaskedMxM operator for set-valued cyclic patterns

Commands run by the auditor:
- `cargo test -p nodus-algo ... golden_queries -> 14 passed`

Notes: Several 'Algebraic' steps are HashSet operations, not GraphBLAS calls (plan.rs doc, V0-SCAFFOLD-STATUS s23 'Honest gap').

Verifier: Agreed PARTIAL (no MaskedMxM query operator).

### T-067

**PARTIAL** — Shortest-path operators via positional semirings (parents, single path reconstruction)  
Definition used: PLAN.v2 T-067 (v3 unchanged)

- met: positional semirings / parents  
  Evidence: BFS parents via GxB_MIN_SECONDI_INT64, crates/nodus-algo/src/analytics.rs:41,85,109; oracle_bfs_levels_and_parents_across_seeds passed
- **NOT met**: single path reconstruction  
  Evidence: No API reconstructs a path from the parent map; weighted SSSP (analytics.rs:598, MIN_PLUS) returns distances only, no parents. GQL ANY SHORTEST paths (crates/nodus-gql/src/paths.rs) use a separate Rust enumerator, not semirings

**Missing:** Path reconstruction operator (BFS-parent chain or SSSP parents) in the algebraic engine; parents for weighted SSSP

Commands run by the auditor:
- `cargo test -p nodus-algo --features graphblas-sys/system --test analytics --test sssp -> 16 + 5 passed`

Notes: Shortest paths as a user feature exist via GQL paths.rs (golden_gql_paths.rs shortest_selectors_on_walks passed), but not through the planned operator.

Verifier: Agreed PARTIAL. BFS parents are exposed (facade Bfs.parent) so a caller could walk the chain, but no reconstruction operator exists and weighted Sssp returns distance+rounds only, no parents.

### T-068

**PARTIAL** — Golden semantics suite (30 patterns, hand-derived, both executors agree)  
Definition used: PLAN.v3 T-068 'new' (v4/v5 unchanged); related T-086 (20 golden queries) is outside this partition

- **NOT met**: 30 patterns with hand-derived answers  
  Evidence: No single enumerated 30-pattern suite. docs/golden-queries.md documents 24 facade queries (gq_01..gq_24, crates/nodus/tests/golden_queries.rs); crates/nodus-algo/tests/golden_queries.rs has 14 tests; nodus-gql golden_gql*.rs have 16+25+19+18+16 tests with hand-derived literals. Total hand-derived cases plausibly exceed 30 but are not one counted suite
- met: covers bound/unbound mixes, multi-edges, hyperedges, WALK reachability  
  Evidence: multi-edge: 'sent' identified relation (docs/golden-queries.md); hyperedges: role_intersection tests (algo golden_queries.rs; gql golden_gql.rs:117,152); WALK: algo golden_queries.rs:408, golden_gql_paths.rs:135; bound/unbound mixes: golden_gql_pipeline.rs WITH/multi-MATCH tests (all passed)
- **NOT met**: both executors must agree where both apply  
  Evidence: No test runs one query through both the set-valued chain and the binding-table evaluator and compares. Closest: nodus-gql fuzz_differential.rs vs naive evaluator (2 passed); read_path_oracle 'builder agrees with itself on both read paths' (fast vs slow set path, not set vs relational executor)

**Missing:** A single enumerated 30-pattern suite; a cross-executor (algebraic vs relational) agreement test

Commands run by the auditor:
- `cargo test -p nodus-algo -p nodus-gql ... -> golden suites all pass (counts above)`

Notes: Substantial golden coverage exists; the literal 30-pattern and executor-agreement criteria are not evidenced.

Verifier: Agreed PARTIAL. Re-ran: algo golden_queries 14 passed, facade golden_queries 25 passed. No test compares the set-valued builder with the binding-table GQL evaluator; fuzz_differential compares GQL with a naive evaluator only. A 30-pattern suite is not evidenced as one counted suite.

### T-070

**PARTIAL** — Core analytics (BFS, SSSP, CC, PageRank, TC, degree stats)  
Definition used: PLAN.v4 WS7 T-070 (v5 'unchanged'; v2 T-070' and v1 T-070 carry the '>= 5 graphs / SNAP' wording)

- met: BFS, SSSP (weights), CC, PageRank, TC, degree stats implemented  
  Evidence: crates/nodus-algo/src/analytics.rs (bfs :85, cc :233, pagerank :288, tc :391, degree_stats :472, sssp :598); 16 analytics + 5 sssp tests pass (run)
- **NOT met**: LAGraph on live-induced views, native where interface does not fit  
  Evidence: LAGraph not vendored (only vendor/GraphBLAS); native GraphBLAS implementations mirroring LAGraph formulations (docs/design/04-query-and-operators.md:221-226; V0-SCAFFOLD-STATUS s30). CC is min-label + pointer jump, not full FastSV
- **NOT met**: epsilon-equal to LAGraph (v2/v1: on >= 5 graphs / SNAP graphs)  
  Evidence: Checked against naive Rust oracles on >= 30 random databases per kernel (PageRank L1 < 1e-6), not LAGraph; no analytics run on 5 SNAP graphs (docs/lane-notes/real-datasets.md covers memory/split/readpath/checkpoint only)
- **NOT met**: within 2x runtime of LAGraph on the same view  
  Evidence: Unmeasured; no LAGraph. Absolute timings only: 1e6 edges PageRank 92 ms, BFS 11 ms, CC 24 ms (V0-SCAFFOLD-STATUS s30); timing_analytics_at_scale re-run passed

**Missing:** LAGraph comparison (correctness and 2x runtime); runs on >= 5 real graphs

Commands run by the auditor:
- `cargo test -p nodus-algo --features graphblas-sys/system --test analytics --test sssp -- --test-threads=1 -> 16 passed, 5 passed`

Notes: Functionally complete and oracle-verified; the literal comparison targets cannot be met in-repo without vendoring LAGraph (BSD-2). Repo docs record this plainly. No recorded decision dropping the LAGraph clause was found, so not SUPERSEDED.

Verifier: Agreed PARTIAL. docs/design/04-query-and-operators.md:221-224 records LAGraph is not vendored and the epsilon criterion is met against naive oracles; no record drops the clause, so not SUPERSEDED. Analytics tests re-run: 16 passed.

### T-071

**DONE** — Hypergraph analytics (hyperdegree, s-components, clustering)  
Definition used: PLAN.v4 WS7 T-071 (v5 unchanged; v1 acceptance: 'oracle = naive Rust; tests')

- met: hyperdegree  
  Evidence: crates/nodus-algo/src/hyper_analytics.rs; test oracle_hyperdegree_and_view_pattern_across_seeds (passed)
- met: s-components via H Hᵀ (with D-13'' guard)  
  Evidence: hyper_analytics.rs; oracle_s_components_both_sides_across_seeds s in {1,2,3} (passed); hyper_guard_refuses_with_an_estimate_and_frontier_size_bounds_it (passed)
- met: clustering coefficient  
  Evidence: 2-section clustering, oracle_two_section_clustering_across_seeds (passed); formula documented in module
- met: oracle = naive Rust, tests  
  Evidence: crates/nodus-algo/tests/analytics.rs, 40 random hypergraph databases, both compaction policies; exposed via facade crates/nodus/src/analytics.rs:246,269 and GQL CALL (crates/nodus-gql/src/call_hyper.rs)

Commands run by the auditor:
- `cargo test -p nodus-algo --features graphblas-sys/system --test analytics -- --test-threads=1 -> 16 passed`

Notes: Clustering coefficient is the 2-section (clique expansion) variant, documented as not the Aksoy/Estrada s-walk coefficient; the plan did not specify a variant.

Verifier: Agreed DONE. Re-ran analytics test binary (16 passed, includes hyper oracle tests). Plan text (v4) has no numeric criterion; 2-section clustering variant noted.

### T-072

**PARTIAL** — Live-induced view  
Definition used: PLAN.v4 T-072 (v5 unchanged; v2 'T-072 (new)' same idea; NOTE v1 T-072 meant crash-injection tests ('moved to WS8') and the ID was reused for a different task from v2)

- met: live-induced view over live slots  
  Evidence: crates/nodus-algo/src/live_view.rs LiveView::{structural,identified,hyper} :176-203, build :241; test live_view_pattern_matches_reference_across_seeds_and_policies (passed)
- **NOT met**: GrB_extract on live slots  
  Evidence: Built instead by Rust newest-wins merge + re-index + GrB_Matrix_build (V0-SCAFFOLD-STATUS s30); intent (dense compacted copy) met by a different mechanism
- met: structural BOOL copy  
  Evidence: owned Matrix<bool>; identified relation collapsed to structural pattern
- **NOT met**: cached until next mutation  
  Evidence: No cache: grep -i cache in live_view.rs and nodus/src/analytics.rs finds none; each live_view() call rebuilds (crates/nodus/src/analytics.rs:428); callers must hold a view themselves to share it
- met: result remap  
  Evidence: kernels return original slots / VertexIds (analytics.rs remap; facade ids)
- met: v1 job releases its snapshot (never pins epochs)  
  Evidence: live_view_holds_no_arc_snapshot_and_is_static_send (passed; Arc::strong_count unchanged; 'static + Send)

**Missing:** Per-snapshot/mutation-invalidated cache of the view (every request rebuilds)

Commands run by the auditor:
- `cargo test -p nodus-algo --features graphblas-sys/system --test analytics -> live_view tests 3 passed`

Notes: Hyper view's columns are only hyperedges with a live member in the listed roles (documented deviation).

Verifier: Agreed PARTIAL. live_view tests re-run and pass (incl. no-Arc-snapshot); no cache in live_view.rs or facade analytics.rs; plan text explicitly says 'cached until next mutation'.

### T-080

**DONE** — Oracle differential testing framework  
Definition used: PLAN.v4 WS8 (T-080 'Oracle differential framework (naive reference graph; shared proptest op sequences) - 2 - T-021'); PLAN.md v5 lists T-080 as 'unchanged'. Earlier text: v1 'runs in CI with >= 10^4 ops per seed, 50 seeds'; v2/v3 unchanged-numberless. The 50-seed figure survives only as a milestone exit criterion (v2/v3 M1 'Oracle tests (50 seeds)'; v4 v0 Exit 'oracle tests green on 50 seeds').

- met: naive reference graph (plain HashMap-style model) exercised with the same op sequences as the engine; compare after every op/commit  
  Evidence: crates/nodus-oracle/src/lib.rs (Model reference + Op enum at :117-157, Harness::verify compares whole read API and Database::check() after every transaction at :523-548; run_sequence at :957). crates/nodus-oracle/Cargo.toml says reference is plain std collections. Test: crates/nodus-oracle/tests/differential.rs 'every_commit_policy_matches_the_reference_over_100_sequences' etc.
- met: shared op sequences ('shared proptest op sequences')  
  Evidence: Same generator/Model is a dev-dependency of the facade (crates/nodus/Cargo.toml dev-dependencies nodus-oracle) and drives crates/nodus/src/durable_tests.rs and tests/kill_process.rs. DEVIATION: the generator is a hand-rolled SplitMix64 (Rng), not proptest; stated deliberately in crates/nodus-oracle/Cargo.toml. Intent (seeded random op sequences shared across suites) is met; no shrinking.
- met: milestone exit: oracle tests green on 50 seeds  
  Evidence: differential.rs:14 SEEDS=100 x 4 compaction policies (POLICIES) = 400 sequences, plus 60-seed oracle suites in maintenance.rs:23 and nodus-core unit tests (relation.rs:2391 50 seeds, hyper_relation.rs:1295 50 seeds, snapshot.rs 60 seeds). Ran: all pass.
- **NOT met**: v1 text only (superseded): >= 10^4 ops per seed, 50 seeds, in CI  
  Evidence: Each seed runs 14 txns x <=10 ops (differential.rs:15-16) = at most ~140 ops; 'deep' run 40 x 14 on 5 seeds per policy (differential.rs:143-146). 10^4 ops/seed is not met, but that number appears only in the superseded v1 definition. CI wiring cannot be shown: no remote, workflows never run (ci/README.md).

**Missing:** Nothing required by the in-force v4 text. Caveats for the owner: (1) not proptest-based (no shrinking); (2) v1's 10^4 ops/seed not reached (max ~140 ops/seed; 5 deeper seeds); (3) CI execution on a runner is unobserved (EXTERNAL part).

Commands run by the auditor:
- `cargo test -p nodus-oracle -p graphblas-sys --features graphblas-sys/system -> differential.rs 9 passed (1.53s), maintenance.rs 11 passed (25s)`

Notes: Introduced in commit 33a04bf 'T-080: add shared oracle-differential crate'; extended by 9be498f (epoch retirement/compaction). Plan wording says 'proptest'; code uses a hand-rolled generator. Judged by intent: DONE.

Verifier: Re-ran differential (9 passed, 100 seeds x 4 policies) and facade tests; 50-seed milestone met. v1 10^4-ops/seed superseded by v4 wording. Hand-rolled generator instead of proptest judged by intent. Agree DONE.

### T-081

**PARTIAL** — Crash injection (commit/log + checkpoint)  
Definition used: PLAN.v3 WS8 T-081'' ('Crash injection at log append/fsync, checkpoint file writes, MANIFEST rename - 2-3 - T-042'', T-052''') is the latest full definition; PLAN.v4 Part II coarse line 'crash-injection at every fsync/rename (2-3)' and PLAN.md v5 Part II ('D-23 unchanged') keep it as v1 (unfunded) work. Only numeric acceptance in any version is v1: 'matrix of >= 30 fail points x 20 seeds green'; v2'/v3'' drop numbers; milestone M3 exit 'Crash-injection matrix green'.

- met: fail point at each log append / fsync  
  Evidence: crates/nodus-store/src/log_crash_tests.rs:272-300 six scenarios crash at EVERY mutating I/O step (log_io.rs fault layer: Mkdir/Create/SyncDir/Write/Fsync/Rename/Truncate/Remove). Counted by a temporary eprintln patch (reverted): fresh=15 steps/84 cases, torn=13/66, multi-record=15/84, group=15/66, torn-rolled=21/96, rollover=51/246 -> 642 cases; each under 3 power models (process crash, power-loss truncate, power-loss lost) and 3 tear modes at write steps.
- met: fail point at checkpoint file writes and MANIFEST rename  
  Evidence: crates/nodus-store/src/checkpoint.rs:2921-3065 crash_matrix(with_baseline): '[crash] baseline=false: 29 steps, 141 cases, old=0 new=1' and 'baseline=true: 29 steps, 141 cases, old=140 new=1' (ran). Asserts crash before the MANIFEST rename loads the old checkpoint and after loads the new one.
- met: after each crash reopen and assert DB opens, state equals oracle/committed prefix, invariants hold  
  Evidence: log_crash_tests.rs check_case:196-250 (whole-txn prefix, acked txns survive, reopen idempotent, retry works). Facade level: crates/nodus/src/durable_tests.rs (torn final commit at every byte/bit :306; concurrent-checkpoint crash points :982; group-commit torn sweep :811) compare against nodus-oracle model; tests/kill_process.rs real SIGKILL harness (default 8 seeds ran: 2 passed; recorded 300-seed macOS run, 0 failures, docs/REPOSITORY-STATUS.md 'Real process kill').
- not checkable: v1 acceptance: matrix of >= 30 fail points x 20 seeds green  
  Evidence: Fail points: >= 30 is met in aggregate (rollover scenario alone has 51 steps; checkpoint 29; log scenarios 13-51). Seeds: the injection matrices are exhaustive deterministic enumerations (crash_at x tear x power), there is no seed dimension, so '20 seeds' has no literal counterpart; seeded workloads exist only at the facade level (kill_process 8 default seeds / 300 recorded; durable_tests oracle seeds). This number appears only in v1, superseded by numberless v2'/v3'' text, so treated as unmet-in-letter.
- **NOT met**: power loss / lying disk actually exercised  
  Evidence: log_crash_tests.rs:1-6 and docs/design/05-persistence.md:131-132, docs/REPOSITORY-STATUS.md 'Still not demonstrated: power loss (un-synced data actually lost or reordered), a disk that lies about flush'. SIGKILL leaves the page cache intact. Group-commit flush-error not fault-injected (REPOSITORY-STATUS 'Durable facade: remaining gaps').

**Missing:** (1) Literal '>= 30 fail points x 20 seeds' (v1 number) not demonstrable as such: fail points yes, seed dimension absent in the exhaustive matrices. (2) Evidence is SIMULATED crash (injected error + post-hoc file mutation) and SIGKILL; real power-cut / fsync-lie testing is not done and cannot be done locally (EXTERNAL/UNVERIFIABLE). (3) Facade-level fail points are less exhaustive than store-level (publish failpoints, concurrent checkpoint points). (4) Linux unobserved. (5) Group-commit flush failure not injected.

Commands run by the auditor:
- `cargo test --no-fail-fast -p nodus-store -p graphblas-sys --features graphblas-sys/system --tests -- --nocapture -> lib 81 passed/2 ignored (163s, 140s), checkpoint_fuzz 8 passed/1 ignored, log_fuzz 6 passed, log_tail_fuzz 6 passed. NOTE: one earlier run (machine load average 35) failed a_corrupted_length_field_is_refused_before_it_allocates on its 500 ms wall-clock assertion (checkpoint_fuzz.rs:8`
- `cargo test -p nodus-store ... --lib -- crash_at_every_step --nocapture (with temporary counting patch, reverted with git checkout) -> [matrix] fresh steps=15 cases=84; torn 13/66; multi 15/84; group 15/66; torn-rolled 21/96; rollover 51/246; 11 passed (132s)`
- `cargo test --no-fail-fast -p nodus -p nodus-algo -p graphblas-sys --features graphblas-sys/system -> nodus lib 24 passed/1 ignored; golden_queries 25 passed; interchange 14 passed; kill_process 2 passed/1 ignored; no_graphblas_in_api 4 passed; fork_process 1; maintenance 4; analytics 8; sssp_joins 3; nodus-algo lib 14, analytics 16, golden_queries 14, identified_oracle 3, read_path_oracle 13, sssp`

Notes: Plan v4/v5 place this in Part II (v1, unfunded) but the lane was built under the owner override (V0-SCAFFOLD-STATUS section 0). If the owner reads 'DONE' as 'crash safety proven', that is NOT established: only simulated crashes. A reasonable relabel is PARTIAL (simulated matrix + SIGKILL done; power-loss EXTERNAL).

Verifier: Re-ran nodus-store crash tests: checkpoint matrix 29 steps/141 cases reproduced exactly. Fail points >=30 aggregate met; no seed dimension; power loss never exercised. Agree PARTIAL.

### T-082

**DONE** — Database::check() invariant checker  
Definition used: PLAN.v4 WS8 ('Database::check() invariants (matrix <-> id maps <-> side tables <-> columns; no pending work; generations) - 1.5 - T-021, T-023, T-030'); v5 'unchanged'. v1 added 'used by T-080/T-081 and nodus-cli check'; v2 added 'multi-edge tables <-> matrices'.

- met: matrix <-> id maps (generations, free list, live-slot references)  
  Evidence: crates/nodus-core/src/check.rs:225 Database::check -> Snapshot::check:232; check_allocator:323, check_slots_live:739, check_csr:559, check_level_list:420. Negative tests: check.rs tests a_live_even_slot_on_the_free_list..., an_odd_slot..., freeing_a_vertex_slot_without_cascading_a_relation_is_reported, a_duplicated_free_list_entry... (13 check:: tests ran, all pass).
- met: matrix <-> side tables (identified relations / multi-edge tables)  
  Evidence: check.rs:792 check_identified_side_tables (MatrixSideTableMismatch, SideTableDirectionsDisagree, StaleEdgeIdInSideTable). Exercised positively after every commit by the oracle harness (nodus-oracle lib.rs:542-548) over 400+ sequences; NO dedicated injected-fault test for these kinds (only DeadSlotReferenced, GenerationParity, FreeList* have negative tests in check.rs tests).
- met: columns  
  Evidence: check.rs:901 check_column, :928 value_matches_kind; negative test a_property_column_entry_on_a_freed_slot_is_reported.
- met: no pending work in snapshot objects  
  Evidence: check.rs:952 check_published asserts GxB_IS_READONLY, GxB_WILL_WAIT==0, sparsity status; check_hyper_hash_policy:1015. Module doc item 9.
- met: used by T-080/T-081 (v1 text)  
  Evidence: nodus-oracle lib.rs:542 'T-082 hook: Database::check() must be clean after every commit'; nodus-store checkpoint.rs:1756-1767 loader ends in snapshot.check() and the fuzz suite asserts it (checkpoint_fuzz.rs header).
- **NOT met**: used by nodus-cli check (v1/v2 text)  
  Evidence: No CLI exists (see T-092). Also the public facade (crates/nodus) does not expose check(); grep of crates/nodus/src and crates/nodus-py/src finds no check()/CheckReport. check() is reachable only through nodus-core.

**Missing:** Nothing against the in-force v4 text. Caveats: facade/Python users cannot call check(); the 'nodus-cli check' consumer does not exist; negative (fault-injection) tests exist for only some ViolationKinds (parity, free-list, dead slot, column), not for side-table/CSR/publication kinds.

Commands run by the auditor:
- `cargo test -p nodus-core -p graphblas-sys --features graphblas-sys/system --lib -- check:: -> 13 passed`
- `cargo test -p nodus-oracle -p graphblas-sys --features graphblas-sys/system -> differential.rs 9 passed (1.53s), maintenance.rs 11 passed (25s)`

Notes: Implemented in nodus-core (the plan names 'Database::check()'; that is nodus_core::snapshot::Database, not the facade nodus::Database).

Verifier: Re-ran nodus-core check:: (13 passed). check_identified_side_tables is real code (check.rs:792) and exercised positively by the oracle over identified relations after every commit, but has NO negative (fault-injection) test for side-table kinds; kept DONE because v4 text requires the invariants, not mutation tests; owner should know. Facade does not expose check(); no CLI. Agree DONE (weak side: side-table negative tests).

### T-083

**DONE** — Fuzz the checkpoint loader (and log decoder)  
Definition used: PLAN.v4 WS8 ('Fuzz the checkpoint loader (mutated files must error, never crash) - 1 - T-051'); v5 'unchanged'. v3 T-083'' had also log decoder + container-view files; v1 added '24h fuzz run clean before each release'.

- met: mutated checkpoint files must error, never crash (no panic, no hang, no unbounded alloc, typed error, and if it loads it passes check())  
  Evidence: crates/nodus-store/tests/checkpoint_fuzz.rs (deterministic seeded mutation harness; every case under catch_unwind + time bound + MemoryLimit); header lines 1-50. Ran: '[t-083] cases=3000 ... loaded and check()-clean 387, BadMagic 369, ChecksumMismatch 886, Corrupt 616, Io 388, UnsupportedVersion 337, slowest 21.6ms', 8 passed 1 ignored. every_single_bit_flip_is_detected passes (CRC32C trailer on every file).
- met: larger run recorded  
  Evidence: Ignored test the_full_100k_mutation_sweep (checkpoint_fuzz.rs:663). Recorded result: docs/design/05-persistence.md:67 'Run: 100 000 cases (4 corpora x 25 000 ...; --ignored, release, ~285 s)' and V0-SCAFFOLD-STATUS.md:7440,7644. I did NOT re-run the 100k sweep; it was recorded against an older loader revision (the loader was since rewritten to stream, commit fca26af); the always-on 3000-case sweep passes on the current tree.
- met: log decoder also fuzzed (v3 scope)  
  Evidence: crates/nodus-store/tests/log_fuzz.rs 6 passed, log_tail_fuzz.rs 6 passed (ran).
- **NOT met**: v1 text: 24 h fuzz run clean before each release  
  Evidence: Not in v4 text. No 24 h or libFuzzer campaign exists: checkpoint_fuzz.rs header explains cargo-fuzz was NOT used (libfuzzer-sys NCSA licence not on deny.toml allow-list). Longest recorded run is the 100k-case sweep (~285 s).

**Missing:** Nothing required by v4. Caveats: seeded mutation harness, not coverage-guided fuzzing; the 100k sweep was not re-run on the current streaming loader; no 24 h campaign (v1 only); mutated GraphBLAS blobs are covered via the loader's CRC/bounded-reader path, not by a libFuzzer corpus.

Commands run by the auditor:
- `cargo test --no-fail-fast -p nodus-store -p graphblas-sys --features graphblas-sys/system --tests -- --nocapture -> lib 81 passed/2 ignored (163s, 140s), checkpoint_fuzz 8 passed/1 ignored, log_fuzz 6 passed, log_tail_fuzz 6 passed. NOTE: one earlier run (machine load average 35) failed a_corrupted_length_field_is_refused_before_it_allocates on its 500 ms wall-clock assertion (checkpoint_fuzz.rs:8`

Notes: Plan says 'fuzz'; implementation is a deterministic mutation sweep by deliberate licence decision. Judged by intent (mutated files error, never crash): DONE.

Verifier: Re-ran checkpoint_fuzz: 3000 cases, no panics, typed errors. 100k sweep recorded only (not re-run). 24h fuzz is v1-only text, not in v4. Agree DONE.

### T-084

**PARTIAL** — Concurrency tests: TSan + loom  
Definition used: PLAN.v2 WS8 ('Concurrency: TSan + loom on snapshot swap, epoch registry, context budget - 1.5 - T-040, T-044'); v3 'T-084 unchanged'; v4/v5 carry it only as Part II coarse item 'WS4 ... TSan/loom' (v1, unfunded). v1: 'Concurrency tests under TSan + loom for the snapshot swap/refcount logic'. Milestone M2 exit: 'Readers/writer TSan-clean'.

- met: TSan on snapshot swap / reader paths  
  Evidence: Recorded, not re-run by me: docs/V0-SCAFFOLD-STATUS.md section 36.3 (macOS arm64 nightly, vendored C instrumented): TSan OpenMP-OFF/ON, 4 hazard probes + 2 nodus-core concurrency tests, 0 reports after fix of a real race (F1, container.rs); control run reproduced the race with the fix reverted. Runner: ci/sanitizers.sh. Tests: crates/graphblas/tests/openmp_hazard.rs, nodus-core snapshot.rs:1091 readers_share_one_arc_snapshot..., :5115 concurrent_first_column_reads...; facade concurrency in nodus durable_tests.rs (not under TSan).
- **NOT met**: loom model checking of snapshot swap / epoch registry / context budget  
  Evidence: No loom anywhere: grep -rIl -i loom over crates ci scripts .github Cargo.toml finds nothing. docs/design/06-concurrency-v1.md:233 says 'Verified with TSan and loom (WS4)' as a plan statement only.
- not checkable: epoch registry / slot-reuse concurrency  
  Evidence: Behavioural oracle tests with pinned readers and a concurrent compactor pass (nodus-oracle tests/maintenance.rs: a_background_compactor_running_alongside_commits_never_changes_a_read etc., 11 passed), but not under TSan or loom.
- not checkable: TSan on Linux x86-64/aarch64 (CI matrix)  
  Evidence: EXTERNAL: concurrency.yml/ci.yml never run on a runner; no remote (ci/README.md 'None of the workflows has been run on a GitHub runner').

**Missing:** loom is not used at all; TSan evidence is historical (macOS only), covers GraphBLAS reader paths + two core tests, not the facade durable/group-commit/compactor concurrency; no Linux run (EXTERNAL).

Commands run by the auditor:
- `grep -rIl -i loom crates ci scripts .github Cargo.toml -> no files`
- `TSan not re-run (needs sanitizer-instrumented vendored GraphBLAS build, 40 min-3 h per config per V0-SCAFFOLD-STATUS 36.3; vendor submodule absent in this worktree)`
- `cargo test -p nodus-oracle -p graphblas-sys --features graphblas-sys/system -> differential.rs 9 passed (1.53s), maintenance.rs 11 passed (25s)`

Notes: Status could be argued UNVERIFIABLE for the TSan half; labelled PARTIAL because the loom half is verifiably missing.

Verifier: No loom anywhere (re-grepped); TSan recorded not re-run. Agree PARTIAL.

### T-085

**PARTIAL** — Benchmarks + published memory model + traversal/gather split  
Definition used: PLAN.v4 WS8 ('Benchmarks + published memory model (B/vertex, B/edge per relation kind, with/without transposes, at 10^6-10^8) + traversal/gather split per query class - 2 - T-070, T-026'); v5 'unchanged'. v3 T-085'' enumerated classes: 1-hop+props, 3-hop, variable-length, co-membership, PageRank. v1/v2 added 'regression gates ... CI perf job with +-10% alert' (dropped in v4 wording).

- met: B/vertex and B/edge per relation kind, with/without transposes  
  Evidence: docs/memory-model.md section 3 headline tables (Structural, Identified, 2-role incidence, HyperRelation; transpose on/off) with raw JSONL in docs/measurements/t085/ (memory-1e6.jsonl, memory-1e7.jsonl, memory-1e8-structural.jsonl, levels-1e6.jsonl, column-*.jsonl); section 4 derived constants checked byte-exact; real-dataset confirmation docs/lane-notes/real-datasets.md and docs/measurements/real-datasets/.
- **NOT met**: at 10^6-10^8 scales  
  Evidence: memory-model.md:132-160 and section 9 (line 481): 10^8 measured for Structural ONLY (and swapping); Identified/incidence/HyperRelation measured at 10^6 and 10^7 only; transpose at 10^8, level-count sensitivity at 10^8 not measured; Identified at 10^8 is a labelled prediction (memory-model.md:152-160). Measured at engine v0-engine=18dfe8d, not the current tree (REPOSITORY-STATUS: 'Historical timings describe their recorded engine revision, not this tree').
- not checkable: traversal/gather split per query class  
  Evidence: memory-model.md section 7 (1-hop, reverse, 3-hop BFS, property gather, co-membership at 1 and 5 levels) and 7a (post-fix 3-hop, unbounded reach, property gather); real-data splits in docs/measurements/real-datasets/agg-split-*.tsv. PageRank and bounded variable-length classes (named in v3 T-085'') have no split row; unbounded reach appears only as a before/after speed-up row.
- **NOT met**: benchmarks as regression gates / CI perf job +-10% alert (v1/v2 text)  
  Evidence: grep -n -i 'bench|perf' .github/workflows/*.yml -> no match. nodus-bench has a 'quick' sweep (crates/nodus-bench/src/main.rs USAGE) but no workflow runs it and no threshold exists. Absent from v4 wording; reported for completeness.
- not checkable: recovery time / commit latency (v1/v2 text)  
  Evidence: Checkpoint save/load timing at 10^6-10^7 recorded (docs/measurements/real-datasets/checkpoint-*.jsonl, consolidation/); maintenance commit latency in docs/measurements/maintenance/. Recovery of 10^7-10^8 edges NOT timed (memory-model.md:497-499 defers T-051/T-052 timing at 10^7-10^8; REPOSITORY-STATUS lists quiet-machine/Linux repeats as not run).

**Missing:** (1) 10^8-edge measurements for Identified, incidence and HyperRelation (and transposed Structural); (2) split rows for PageRank and bounded variable-length reach; (3) no CI regression gate (v1/v2 only); (4) figures predate current engine revisions; (5) timing numbers taken on a loaded shared machine, Linux unrun.

Commands run by the auditor:
- `Inspected docs/memory-model.md and docs/measurements/t085/README.md; did not re-run the multi-minute release benchmarks (no quiet machine: load average 7-35 during this audit). Byte figures are exact counters per the document; checked formula consistency only.`

Notes: T-085 is partially a documentation deliverable and that part is strong and honest about its limits. 10^8 coverage is the literal numeric gap.

Verifier: 10^8 only for Structural; PageRank/var-length split missing; no CI gate. Agree PARTIAL.

### T-086

**PARTIAL** — Validation datasets + 20 golden queries  
Definition used: PLAN.v4 WS8 ('Validation: LDBC SNB SF0.1-1; DBLP co-authorship hypergraph (HIF); 20 golden queries via the builder - 2 - T-025, T-024'); PLAN.md v5 delta T-086'': 'golden queries include the role-intersection query and a co-membership guard test'.

- met: 20 golden queries via the builder (checked answers)  
  Evidence: docs/golden-queries.md (24 queries GQ-01..24); crates/nodus/tests/golden_queries.rs 25 passed (ran); crates/nodus-py/tests/test_golden_queries.py passes in the 108-test Python run; save/load survival test every_golden_answer_survives_save_and_load:694.
- met: v5 delta: includes the role-intersection query  
  Evidence: golden_queries.rs:425 gq_16_role_intersection_on_a_hyper_relation.
- met: v5 delta: includes a co-membership guard test  
  Evidence: golden_queries.rs:473 gq_19_comembership_matrix_form_refuses_over_budget_and_reports_its_estimate.
- **NOT met**: LDBC SNB scale factor 0.1-1 loaded  
  Evidence: docs/lane-notes/real-datasets.md:5,154 'Nothing here is LDBC SNB: LDBC was not run'; docs/golden-queries.md section 0 (not on machine, nothing downloaded); REPOSITORY-STATUS 'Validation | LDBC SNB and remaining real-data probes' remaining. No LDBC loader/generator code in repo (grep).
- **NOT met**: DBLP co-authorship hypergraph via HIF  
  Evidence: Real HIF hypergraphs ran (contacts-high-school, email-Enron, publications, stack-overflow tags/threads: docs/lane-notes/real-datasets.md, docs/measurements/real-datasets/memory-hif-*.jsonl, hyperpath-*.jsonl) but none is DBLP; 'publications' provenance 'not verified'. Intent (a real hypergraph loaded natively) is met; the named dataset is not.
- **NOT met**: CLI check passes on validation datasets (v1/v2 milestone M4)  
  Evidence: No CLI (T-092); Snapshot::check() is asserted on loaded checkpoints in tests only.

**Missing:** LDBC SNB SF0.1-1 never loaded; DBLP co-authorship specifically not used (other real HIF hypergraphs are); golden queries run on a hand-built 14-vertex fixture, not on a validation dataset; no dataset-level check() gate.

Commands run by the auditor:
- `cargo test --no-fail-fast -p nodus -p nodus-algo -p graphblas-sys --features graphblas-sys/system -> nodus lib 24 passed/1 ignored; golden_queries 25 passed; interchange 14 passed; kill_process 2 passed/1 ignored; no_graphblas_in_api 4 passed; fork_process 1; maintenance 4; analytics 8; sssp_joins 3; nodus-algo lib 14, analytics 16, golden_queries 14, identified_oracle 3, read_path_oracle 13, sssp`
- `pytest crates/nodus-py/tests (venv numpy/scipy/pytest, extension built via cargo build -p nodus-py, copied as nodus.abi3.so) -> 107 passed, 1 failed (test_gql_errors, stale; see T-094)`

Notes: The 20-golden-query half is comfortably DONE (24 queries, both languages).

Verifier: Re-ran golden_queries (25 passed). LDBC never run; DBLP not used. Agree PARTIAL.

### T-087

**PARTIAL** — unsafe audit, ASan/Miri, cargo geiger  
Definition used: PLAN.v4 WS8 ('unsafe audit (FFI, CSR view), ASan/Miri, cargo geiger - 1 - T-019'); v5 'unchanged'. v1: 'Memory-safety review of all unsafe (FFI crate + any raw pointer in snapshot machinery); ASan/Miri clean; cargo geiger report'. T-003 (ASan/UBSan for the C build; Miri for pure-Rust crates; Linux+macOS CI) is the CI half.

- met: unsafe audit of FFI and CSR view  
  Evidence: docs/unsafe-audit.md (528 lines): tally section 1, soundness classes C1-C8 (C3 is the Rust-owned CSR arena / read-only container), individually audited sites 3.1-3.8, findings F1-F6 with F1-F5 resolved (section 5). Refreshed 2026-10-04 (commit dece727). Facade has #![forbid(unsafe_code)] and geiger baseline gate (ci/geiger.sh, ci/geiger-baseline.json).
- not checkable: Miri clean  
  Evidence: Recorded: unsafe-audit.md section 8.2 and update note: 70 tests (nodus-core 48, nodus-store 22), 0 failures, 0 UB; REPOSITORY-STATUS 'Miri passed 6 CRC32C tests and 20 log/record/segment/fsync tests'. My partial re-run: 11 selected nodus-store tests passed under Miri with no UB report before a time limit killed the run; the full 22-test nodus-store and 48-test nodus-core sets were not re-run by me. Scope limit stated by the audit itself (section 6): Miri cannot execute any FFI, so none of the 168 graphblas unsafe blocks, the container boundary or nodus-py is Miri-covered; a long id test is excluded.
- not checkable: ASan clean  
  Evidence: V0-SCAFFOLD-STATUS.md 36.3: ASan OpenMP ON/OFF 0 reports, but C-instrumented ONLY, Rust uninstrumented on macOS (32.1 item 2). Linux ASan (ci.yml asan, aarch64) never run: ci/README.md 'No Linux execution has yet verified this'. UBSan job likewise unrun. Not re-run by me (needs vendored GraphBLAS rebuild with sanitizer).
- met: cargo geiger report  
  Evidence: unsafe-audit.md section 8.3 transcript (original run; 'no fresh geiger run was performed for this refresh'); baseline ci/geiger-baseline.json (nodus 0 unsafe, nodus-algo 9 exprs) enforced by ci/geiger.sh. cargo-geiger is not installed here (which cargo-geiger -> not found) so I could not re-run it.
- **NOT met**: CI/Linux gating (T-003 half)  
  Evidence: EXTERNAL: ci.yml miri/asan/ubsan/geiger jobs exist but no runner/remote; never executed.

**Missing:** ASan covers vendored C only on macOS (Rust side uninstrumented); Linux ASan/UBSan and all CI jobs unrun (EXTERNAL); Miri covers only pure-Rust subset by construction; geiger numbers not refreshed after the audit refresh; the audit itself is a human-style document whose completeness I cannot machine-verify.

Commands run by the auditor:
- `which cargo-miri cargo-geiger -> cargo-miri on nightly toolchain only; cargo-geiger not installed`
- `env PATH=<nightly bin> cargo-miri miri test -p nodus-store -p graphblas-sys --features graphblas-sys/system --lib -- crc32c:: record:: segment:: log:: fsync:: -> 11 tests passed with 0 UB reports (crc32c x6, fsync x1, log::tests x4), then the run hit my 10-minute limit inside log::tests::property_many_records_across_segments_replay_in_order (Miri is slow) and was killed; NOT a complete re-run`

Notes: Plan v1 wording 'ASan/Miri clean' is satisfied only in the weak, documented sense above; labelled PARTIAL rather than DONE for that reason.

Verifier: Miri/ASan/geiger evidence recorded, not fully re-run; Linux CI unrun. Agree PARTIAL.

### T-090

**DONE** — nodus facade (no GraphBLAS types in public API)  
Definition used: PLAN.v4 WS9 ('nodus facade (no GraphBLAS types in the public API; compile-time check) - 2 - T-024, T-030, T-070'); v5 'unchanged'. v1 detail: Database open/create, read(), write(), CRUD builders, property get/set, query builder entry, algorithm entry; 'compile-time check: graphblas is not a public dependency'.

- met: no GraphBLAS types in the public API  
  Evidence: crates/nodus/Cargo.toml depends only on nodus-core, nodus-algo, nodus-store, serde_json; crates/nodus/tests/no_graphblas_in_api.rs (cargo_toml_has_no_direct_graphblas_dependency, cargo_metadata_shows_no_direct_graphblas_dependency, every_public_type_is_usable_without_graphblas) -> 4 passed (ran). Facade has #![forbid(unsafe_code)] (geiger gate).
- met: compile-time check  
  Evidence: The check is a test that (a) parses the manifest and cargo metadata for a direct graphblas edge and (b) compiles/uses every public type from a crate that cannot name graphblas types. Not a trybuild compile-fail test, but equivalent in effect (a type from an undeclared crate cannot appear in a signature).
- met: open/create, read, write, CRUD, property get/set, query builder, algorithm entry  
  Evidence: crates/nodus/src/database.rs: open_in_memory:355, load:367, save:388, open:411, snapshot:823, write:843, commit:887, add_vertex:1560, set_property:1625/get_property:1638, add_edge:1649, add_hyperedge:1811, members:1892; query.rs QuerySpec/RowQuery/HyperEdgeQuery; analytics.rs; golden_queries.rs 25 passed, analytics.rs 8 passed.

Commands run by the auditor:
- `cargo test --no-fail-fast -p nodus -p nodus-algo -p graphblas-sys --features graphblas-sys/system -> nodus lib 24 passed/1 ignored; golden_queries 25 passed; interchange 14 passed; kill_process 2 passed/1 ignored; no_graphblas_in_api 4 passed; fork_process 1; maintenance 4; analytics 8; sssp_joins 3; nodus-algo lib 14, analytics 16, golden_queries 14, identified_oracle 3, read_path_oracle 13, sssp`

Notes: Caveat: the facade does not expose Database::check() (see T-082). 'create' is open_in_memory/open/load rather than a literal Database::create.

Verifier: Re-ran no_graphblas_in_api (4 passed) and golden_queries (25 passed). Check is a manifest/metadata + usage test rather than trybuild; equivalent. Agree DONE.

### T-091

**PARTIAL** — Import/export: CSV, Parquet, MatrixMarket, HIF; staged validation  
Definition used: PLAN.v4 WS9 ('Import/export: CSV, Parquet, MatrixMarket, HIF; staged validation - 1.5 - T-025, T-090'); v5 'unchanged'. (v1 listed Parquet too.)

- met: CSV import/export  
  Evidence: crates/nodus/src/io/csv.rs; tests/interchange.rs csv_round_trips_over_25_seeds etc. (14 passed, ran).
- met: MatrixMarket import/export  
  Evidence: crates/nodus/src/io/matrix_market.rs; matrix_market_round_trips_over_25_seeds (ran).
- met: HIF import/export  
  Evidence: crates/nodus/src/hif.rs; hif_import_export_import_is_structurally_equal_over_25_seeds, hif_malformed_inputs_error_and_never_panic (ran). HIF export skips edge attributes (REPOSITORY-STATUS 'Interchange' row).
- met: staged validation (rejected file leaves DB untouched)  
  Evidence: crates/nodus/src/io/mod.rs:9-38 schema/ids/commit stages; malformed-input tests for each format assert no panic.
- **NOT met**: Parquet  
  Evidence: No Parquet code anywhere (grep); crates/nodus/src/io/mod.rs 'Not built: Parquet'; docs/V0-SCAFFOLD-STATUS.md 34.5 and docs/REPOSITORY-STATUS.md ('Evaluated Arrow tree conflicts with the licence allowlist': tiny-keccak CC0-1.0). Deferred, not dropped by any plan version or decision record.

**Missing:** Parquet import/export (blocked by a licence-policy decision: deny.toml exception or a different dependency). Also CSV/MatrixMarket structural-only; HIF export drops edge attributes.

Commands run by the auditor:
- `cargo test --no-fail-fast -p nodus -p nodus-algo -p graphblas-sys --features graphblas-sys/system -> nodus lib 24 passed/1 ignored; golden_queries 25 passed; interchange 14 passed; kill_process 2 passed/1 ignored; no_graphblas_in_api 4 passed; fork_process 1; maintenance 4; analytics 8; sssp_joins 3; nodus-algo lib 14, analytics 16, golden_queries 14, identified_oracle 3, read_path_oracle 13, sssp`

Notes: Not SUPERSEDED: no plan version or decision record removes Parquet; it is deferred in design/05-persistence.md:242.

Verifier: Parquet absent (re-verified: no code, deferred on licence). Agree PARTIAL.

### T-092

**NOT STARTED** — nodus-cli: create, import, export, stats, check, bench  
Definition used: PLAN.v2 WS9 T-092' ('CLI: create, import, export, stats, check, bench. No JSON query DSL. query arrives with the v2 language - 1 - T-090'); v3 'T-092' unchanged'; v1 original had 'query (builder DSL in JSON)'. v4 moves the CLI to Part II ('WS8/WS9 Extended verification, indexes (T-032), CLI, full docs'), absent from v4 Part I; v5 lists T-090-T-094 as 'unchanged' (ambiguous whether v0 or v1).

- **NOT met**: a CLI binary exposing create/import/export/stats/check/bench  
  Evidence: Workspace members (Cargo.toml) are graphblas-sys, graphblas, nodus-core, nodus-oracle, nodus-store, nodus-algo, nodus, nodus-gql, nodus-py, nodus-bench. No nodus-cli crate; only [[bin]] is nodus-bench (crates/nodus-bench/Cargo.toml:20) whose commands are memory/split/readpath/gen/load/checkpoint/quick (main.rs USAGE:24-37). grep 'nodus-cli' in docs finds only plan text.
- not checkable: 'bench' command  
  Evidence: Only as a separate measurement harness (nodus-bench), not a subcommand of a nodus CLI and not operating on a user database; arguably partial coverage of the 'bench' item, none of the other five.

**Missing:** Entire CLI: create, import, export, stats, check. Library functions it would wrap exist (T-091 import/export, Snapshot stats, core check()). Note T-001's v2 crate list included nodus-cli, which was not created.

Commands run by the auditor:
- `grep over Cargo.toml/crates for [[bin]] and nodus-cli -> only nodus-bench; ls crates -> no CLI crate`

Notes: Labelled NOT_STARTED rather than PARTIAL because nodus-bench is a separate T-005/T-085 harness, not T-092 work. v4 defers it to v1, so absence is consistent with the plan's own scope, but 'unchanged' in v5 makes this ambiguous; owner decision.

Verifier: Re-verified no CLI crate/binary except nodus-bench; v4 Part II defers CLI (not dropped). Agree NOT_STARTED.

### T-093

**DONE** — Docs: architecture, data model, memory model, format, API guide, threading/fork  
Definition used: PLAN.v4 WS9 ('Docs: architecture, data model, memory model, format, API guide, threading/fork guidance - 1.5 - T-090'); v5 'unchanged'. v2 also listed 'transaction guarantees'; v1: 'API guide with the guidelines' example rewritten to the real API'.

- met: architecture  
  Evidence: docs/design/01-architecture-overview.md (+ facade layer section :80).
- met: data model (incl. hypergraph roles)  
  Evidence: docs/design/02-data-model.md (sections 3-4 relations and role-typed hypergraph; section 7 check invariants).
- met: memory model  
  Evidence: docs/memory-model.md (512 lines); api-guide.md section 13 summary.
- met: format  
  Evidence: docs/format.md (693 lines; normative D-24 checkpoint spec sections 6-14 + interchange formats). Not independently re-verified byte-by-byte against code; checkpoint tests pass.
- met: API guide  
  Evidence: docs/api-guide.md (1550 lines, 14 sections, Rust and Python). python3 scripts/check-api-guide.py -> 'api-guide: 26 rust and 27 python blocks match their example files' (ran). Rust example is compiled; Python example run by pytest/maturin (not re-run as a script here).
- met: threading/fork guidance  
  Evidence: docs/api-guide.md section 11 'Threads, processes, fork, and OpenMP' (:1320-1418); real fork(2) tests crates/nodus/tests/fork_process.rs (ran, 1 passed).
- met: transactions guarantees (v2 text)  
  Evidence: docs/api-guide.md section 10 'Snapshots and transactions' (:1211); docs/design/06-concurrency-v1.md.

Commands run by the auditor:
- `python3 scripts/check-api-guide.py -> api-guide: 26 rust and 27 python blocks match their example files`
- `wc -l docs/*.md (api-guide 1550, format 693, memory-model 512)`

Notes: Existence plus mechanical sample checking is verified; prose accuracy against the current tree is not exhaustively verified (several docs state measurements at older revisions). v1's 'guidelines example rewritten' not specifically located (not in v4 text).

Verifier: Re-ran scripts/check-api-guide.py (26 rust/27 python blocks match). All v4-listed docs exist incl. threading/fork section and fork tests. Prose accuracy vs current tree not exhaustively verified. Agree DONE.

### T-094

**PARTIAL** — Python package (PyO3/maturin)  
Definition used: PLAN.v4 WS9 ('Python package (PyO3/maturin): open/save/load, CRUD, builder, analytics, zero-copy SciPy CSR export of relation/incidence matrices, HIF/HyperNetX import; wheels for the T-003 targets - 3-4 - T-090, T-017'); PLAN.md v5 'unchanged' and Q-08 'Python first'. T-003 targets: Linux gcc/clang x86-64, Linux aarch64, macOS arm64 (PLAN.v4:148).

- met: open/save/load, CRUD, builder, analytics  
  Evidence: crates/nodus-py/src/lib.rs (Database.open/save/load/checkpoint, write txn CRUD, query builder, analytics, GQL, joins, SSSP); pytest crates/nodus-py/tests -> 107 passed, 1 failed (see below) using the extension I built with cargo build -p nodus-py --features graphblas-sys/system and installed as nodus.abi3.so in a scratch venv (numpy, scipy, pytest, Python 3.14).
- met: zero-copy SciPy CSR export of relation/incidence matrices  
  Evidence: lib.rs:1005-1112 csr()/incidence_csr(), PyCsrMatrix:1615-1705 to_scipy; tests test_nodus.py:181 test_csr_export_is_zero_copy_under_every_commit (pointer-equality proof), :243 test_to_scipy -> pass. Caveat (documented lib.rs:16-21,1671,1686): zero-copy only when the relation is a single level; a multi-level relation triggers a Rust merge (csr.zero_copy False, test_nodus.py:235); SciPy may cast/copy the uint64 index arrays.
- met: HIF import  
  Evidence: nodus.import_hif / export_hif: tests test_nodus.py:262 test_import_hif, test_analytics_io.py:315 test_hif_export_round_trip pass; fixture tests/fixtures/small.hif.json.
- **NOT met**: HyperNetX import  
  Evidence: grep -rn -i hypernetx crates/nodus-py docs/api-guide.md -> no matches. Only the HIF JSON interchange (which HyperNetX can produce) is supported; no HyperNetX object/API path.
- not checkable: wheels for the T-003 targets (Linux x86-64/aarch64, macOS arm64)  
  Evidence: EXTERNAL/UNVERIFIABLE: .github/workflows/wheels.yml defines linux x86_64+aarch64 (manylinux_2_28, OpenMP on/off) and macos-14 arm64 OpenMP-off jobs plus scripts/build-wheel.sh, manylinux-build.sh, ci/wheel-smoke.sh, but no remote/runner exists (git remote -v empty; ci/README.md 'None of the workflows has been run'; REPOSITORY-STATUS 'Run Linux x86-64/aarch64 and macOS wheel workflows'). I could not build a wheel locally (no vendored GraphBLAS submodule, no maturin build with system lib). ON-wheel macOS not covered by design.
- not checkable: T-017 packaging dependency (NumPy+PyTorch coexistence test)  
  Evidence: ci/wheel-smoke.sh CHECK_TORCH exists but never executed (EXTERNAL).

**Missing at current HEAD:** HyperNetX import; wheels for any T-003 target
remain unbuilt/unverified here (EXTERNAL: runners/remote). The stale Python
expectation below was corrected in `170700e`; ordered predicates and shaping now
have passing assertions.

Commands run by the auditor:
- `cargo build -p nodus-py -p graphblas-sys --features graphblas-sys/system -> ok (33s)`
- `venv/bin/python -m pytest -q crates/nodus-py/tests -> 1 failed, 107 passed in 30.6s; failure test_durable_gql.py::test_gql_errors line 139: expects `WHERE x.age > 3` to raise GqlError, but ordered predicates became supported in commit 399c78e (engine: additive ordered predicates); the test is stale, not an engine bug`
- `pytest -k 'scipy or csr or zero' -> 10 passed`
- `python3 scripts/check-api-guide.py -> ok`

Notes from the `2ed76e4` audit: REPOSITORY-STATUS claimed 97 Python tests
passing at its time; this audit found 108 with one stale expectation. That dated
result
is retained to show why the audit was PARTIAL. Commit `170700e` updated the
expectation and added the
shaping test.

Verifier at the audited revision: HyperNetX: no code references (re-grepped
crates);
wheels EXTERNAL; v3/v4 text names HyperNetX import. One stale Python test. Agree
PARTIAL. The test observation is superseded at HEAD, while the other gaps
remain.

### T-100

**PARTIAL** — Grammar spec incl. hyperedge patterns (v2 language)  
Definition used: PLAN.v2 v2 section ('T-100 GQL-subset grammar + hyperedge extension spec'); PLAN.v3 'T-100-T-105 unchanged'; v1 original 'Grammar spec incl. hyperedge patterns (Q-06)'. v4/v5 do not list T-100; they carry the language as Part II decision D-31 ('documented GQL-flavoured subset + hyperedge pattern extension; no compatibility claim') and open decision Q-06. In force = v2/v3 text + D-31.

- not checkable: GQL-subset grammar documented  
  Evidence: docs/design/09-v2-language.md section 2 (:41-57) gives an EBNF-style grammar but labels itself 'illustrative, not a formal spec'; section 7 (:143+) lists deviations in prose (multi-relation hops, var-length forms, IS NULL, ordered predicates, LIMIT, hyper variable, USING MATRIX BUDGET) and later lanes added WITH/UNION/path modes/writes (design 09 section 7.1; gql-conformance.md). No single current normative grammar: grep '::=' finds only the original sketch.
- met: hyperedge pattern extension specified  
  Evidence: 09-v2-language.md section 3 (:68-108) HyperHop `=[:Type {role: var}]=` with compile-to-API mapping; section 7 refinements; implemented and golden-tested: crates/nodus-gql/tests/golden_gql.rs (Sale example) and golden_gql_v2.rs.
- met: conformance/non-claim stated and machine-checked  
  Evidence: docs/design/gql-conformance.md, checked by crates/nodus-gql/tests/conformance_matrix.rs (every named test must exist, refusals must stay refused).
- not checkable: open question Q-06 (language surface) decided  
  Evidence: PLAN.md v5 Q: 'Q-06 v2 language ... unchanged assumptions'; no
  recorded owner decision closing Q-06. The stale design-09 header found by the
  audit has since been corrected.

**Missing at current HEAD:** A single up-to-date normative grammar (the only
EBNF is the
original illustrative sketch, now out of date) and a recorded Q-06 decision.
Implementation (T-101–T-105) exists in `crates/nodus-gql`; the design header now
says so.

Commands run by the auditor:
- `grep -n '::=' docs/design/*.md crates/nodus-gql/src -> only 09-v2-language.md:44-57`
- `git log: 7cfa54e 'gql: add nodus-gql crate' ; da85dcb 'design: D-31 v2 query language sketch'`

Notes: v4/v5 treat the language as unfunded; the work exists under the owner override. The grammar the parser actually accepts is defined by crates/nodus-gql/src/parser*.rs rather than by a spec document.

Verifier: Only EBNF is labelled illustrative and stale; Q-06 still Open in decision-log.md:98. Implementation exists. Agree PARTIAL.
