# Nodus execution plan — prioritized work and dependencies

Prepared 2026-11-10 against `170700eb6b2cd91a69f8b1c55a0fbb9718242fef`.

This is a proposed execution backlog derived from the current code and
repository Markdown. It does not change existing architecture decisions, the
owner override, funding, or release policy. Its task IDs (`EP-*`) distinguish
new work packages from historical `T-*` and `P-*` requirements. No
implementation is authorized merely by appearing here.

## 1. Recommended direction

First establish an accurate baseline and run the existing release machinery on
the platforms it claims to support. In parallel, close the product
evidence gaps. Then harden combinations of durability, compaction, and slot
retirement before expanding the public surface. Improve property storage and
measurement before choosing indexes, a larger executor rewrite, or additional
language features.

The near-term deliverable should be a verifiable developer preview with a
precise support matrix. A durable-database support claim should be a separate
milestone with stronger recovery and concurrency evidence. Compression, richer
schema, edge properties, and broad language composition should not all become
prerequisites for that first preview.

### What already exists

| Area | Current evidence | Planning consequence |
|----|----|----|
| Workspace | Ten crates in root `Cargo.toml`: FFI, safe GraphBLAS, core, oracle, store, algorithms, facade, GQL, Python, benchmarks | Extend the existing layers; do not schedule a new engine scaffold. |
| Topology and snapshots | Immutable levels, structural/identified/hyper relations, generation IDs, snapshot publication and oracle tests | Preserve the current design and its read-only publication safeguards. |
| Persistence | Checkpoint v2 with CRC32C, streaming save/load, filesystem protections; WAL, replay, group commit and concurrent checkpoint in the facade | Harden remaining contracts and combinations rather than implement durability from scratch. |
| Queries | Builders, joins, analytics and a substantial `nodus-gql` implementation, including writes, path values and pattern extensions | Grammar, cross-executor behavior and composition limits are the immediate language work. |
| Python | PyO3 bindings, SciPy CSR export, query/builders/analytics, durable open/checkpoint and tests | Verify distributable wheels and selectively expose supported Rust functionality. |
| Release infrastructure | CI, sanitizers, hazard probes, license/NOTICE checks, wheel build/repair/smoke scripts | Execution evidence is missing; YAML existence is not a passing platform result. |

### Reconciliations applied before using older documents as a backlog

The active documentation entry points were reconciled with this plan on
2026-11-10. Historical measurements and audit command output remain intact and
continue to describe only the revisions named in their headers.

- `README.md`, `CONTRIBUTING.md`, and the design index now describe the
  implemented durable facade: open/replay, group commit, concurrent checkpoint,
  and maintenance APIs. Supported durable-release qualification remains separate
  work under EP-12–EP-19 and EP-44.
- `docs/PLAN-STATUS.md` now labels itself as a historical audit and labels its
  totals with the audited revision. Later pattern/conformance work and HEAD are
  deliberately not folded into those historical counts; EP-01 owns a fresh
  revision-specific report.
- The audit now records that its Python ordered-predicate failure was fixed by
  `170700e`: `test_durable_gql.py` checks ordered predicates and shaping instead
  of expecting ordered comparisons to fail.
- `REPOSITORY-STATUS.md` no longer lists the pending-retirement checkpoint leak
  as open. `SlotAllocator::free_list_for_checkpoint()` and
  `save_with_pending_retired_slots_reloads_them_reusable` remain the
  implementation and regression protection. EP-12 covers the narrower
  recovery/allocation-order interaction.
- Existing streaming save/load, `TAIL` suffix-loss detection, direct
  structural/hyper batch imports, and reader-guard removal remain recorded as
  completed work. Their narrower limitations are represented by EP-15, EP-16,
  EP-19, and EP-41.
- The topology and language entry points now point at immutable levels and the
  implemented `nodus-gql` subset. Historical storage/HPC critiques carry scope
  notices because they analyze superseded `Base + delta`, iterator/extract,
  lock-fallback, and `redb` proposals.

## 2. Priorities, ownership and dependency rules

| Priority | Meaning |
|----|----|
| P0 | Start now: baseline, support/release evidence, recovery contract risks, external work with long lead time. |
| P1 | Required for a supported durable preview or a credible performance baseline; can follow P0 decisions. |
| P2 | Complete missing planned capabilities once the supported scope and workload justify them. |
| P3 | Conditional expansion; keep deferred until evidence or an explicit scope decision promotes it. |

One person can fill several roles. Independent tasks can proceed concurrently when staffing
permits; this plan assumes no particular team size.

Effort sizes are rough focused engineering estimates: **S = 1–3 days**, **M =
4–8 days**, **L = 9–15 days**, **XL = split/design before estimating**,
**external = elapsed time unknown**. They exclude review, unavailable runners,
large-data execution and third-party turnaround. They are planning hypotheses,
not delivery commitments.

Dependencies below are prerequisites to completing a task. A task may be
investigated earlier. `conditional` work is activated only if the relevant scope
decision selects it. Historical IDs in parentheses are traceability, not
prerequisites.

## 3. Task backlog

### A. Baseline, scope and external evidence

**Execution status at 2026-11-10:**

- EP-01: local baseline package complete at `5f34ed3`; engine gates pass and a
  clean Python development import has a recorded EP-07 linkage failure. See
  `docs/evidence/BASELINE-5f34ed3.md`.
- EP-02: current profiles, exclusions, compatibility, owners, and source
  precedence are published in `docs/PREVIEW-SCOPE.md` and linked from the entry
  points.
- EP-03: protocol, consent levels, script, workload schema, rubric, and empty
  five-user register are ready in
  `docs/evidence/EP03-USER-VALIDATION.md`. External recruitment remains zero of
  five and cannot be simulated.
- EP-04: the historical synthetic value split was replayed and all five exit
  criteria were reassessed in `docs/evidence/EP04-PHASE-P-REFRESH.md`. The final
  weighted workload remains dependent on EP-03.

#### EP-01 — Establish a current, reproducible verification baseline

**P0 · maintainer · M · Depends on: none.** Historical: T-001, T-003, T-093.

- Record engine SHA, lockfile, GraphBLAS SHA/version, compiler/Python versions,
  host, linkage mode, OpenMP mode and commands. Run current Rust/Python suites,
  strict Clippy, Rustdoc, API example checks and available policy checks; record
  skips and environmental failures separately.
- Reconcile `PLAN-STATUS.md` against HEAD, including post-audit GQL changes and
  the two already-fixed issues above. Preserve the old evidence as history
  rather than overwriting its meaning.
- **Done when:** a revision-specific report distinguishes passing, failing,
  unexecuted and external criteria, with links to logs. Every remaining failure
  has a reproduction and owner; no historical test count is substituted for a
  fresh result.

#### EP-02 — Define preview scope and correct the document entry points

**P0 · maintainer/product · M · Depends on: EP-01.** Historical: T-004, T-093,
T-100; Q-06–Q-08.

- Define two support profiles: developer preview and supported durable preview.
  Identify default/experimental options, platform/Python matrix, format
  compatibility, set/bag semantics and explicit exclusions. Decide which
  historical acceptance criteria remain requirements and which need a recorded
  supersession.
- Update README, CONTRIBUTING, design index, decision-log status and stale
  module headers. Correct the “no Rust yet,” “v1 design only,” “language not
  implemented,” publication O(1), and obsolete persistence statements. Preserve
  historical plans and their audit trail.
- **Done when:** one current scope table points to code/tests, open decisions
  have owners, and source-of-truth precedence is explicit. The draft CLA is not treated as adopted policy.

#### EP-03 — Validate the role model and mutation workload with external users

**P0 · product · external · Depends on: none.** Historical: P-005; Q-02, Q-08.

- Prepare reproducible examples, interview questions and a workload capture
  template covering query shape, hyperedge roles, mutation rates/batch sizes,
  data size, durability, latency and concurrent readers.
- Recruit at least five external practitioners; capture their actual data/use
  cases with permission. Record whether at least three identify value they
  cannot obtain today, as the original criterion requires.
- **Done when:** a report records the result, including negative outcomes, and
  ranks supported user needs. Development preferences or simulated interviews do
  not satisfy this task.

#### EP-04 — Re-run the GraphBLAS value experiment and update the Phase P report

**P1 · performance/product · L · Depends on: EP-01; EP-03 for final workload
selection.** Historical: P-003, P-004, P-006, S-02/S-03/S-05, T-015-P.

- Attribute end-to-end time separately to Rust work, FFI overhead, `vxm`, masked
  operations, `mxm` and analytics. Include representative queries and analytics,
  and a clearly defined total-wall-time denominator. Preserve raw data and
  prototype branch provenance/version differences.
- Correct the outdated WALK description using the current exact minimum-length
  implementation. Reconcile experiment decisions and later instrumented
  sanitizer evidence with the early prototype reports.
- **Done when:** a revised go/no-go assessment evaluates all five original
  criteria, explicitly addresses the ≥30% criterion with its actual denominator,
  and records any proposed architecture/scope change for owner decision. Do not
  infer success from the old 43.6% figure alone.

### B. Platform, packaging and FFI confidence

**Execution status at 2026-11-11:**

- EP-06: local macOS arm64 OpenMP-on and OpenMP-off checks now exercise
  isolated targets, serial and parallel Rust suites, policy checks, and a
  controlled negative licence fixture. Workflow pins and architecture checks
  make the intended runner contract explicit. Remote Linux and runner evidence
  remain absent, so this is partial only.
- EP-07: one repaired macOS arm64 OpenMP-off wheel has a recorded hash, bundled
  GraphBLAS linkage, clean-install test run, and example run. It does not
  establish Linux, the Python matrix, or PyTorch coexistence.
- EP-08: one-iteration process-isolated hazard probes pass locally for both
  OpenMP modes. Miri, sanitizers, leak checks, and remote matrix evidence remain
  unexecuted.
- EP-11: process-isolated Python tests now cover spawn reopening, inherited
  handle/transaction refusal after fork, and pre-open fork behavior locally.
  Linux/libgomp coverage and an inherited-snapshot contract remain open.

#### EP-06 — Make the existing CI matrix executable and collect runner evidence

**P0 · Python/release · M plus runner access · Depends on: EP-01.** Historical:
T-002, T-003, T-010, T-017.

- Confirm the intended repository remote and runner access, then execute Linux
  x86-64 GCC/Clang, Linux aarch64 and macOS arm64 with OpenMP on/off as defined
  by the workflows. Check submodule initialization and its pinned v10.5.1
  commit.
- Use separate target/build directories for C compiler, OpenMP and sanitizer
  configurations. Verify parallel and serial test runs, bindings drift, Clippy,
  license/advisory/NOTICE gates, and a controlled negative license-policy
  fixture.
- **Done when:** every claimed supported leg has passing logs/artifacts for the
  candidate SHA, or is explicitly excluded from that release. Current checkout
  has no Git remote; choosing a destination is an external prerequisite, not
  something to invent.

#### EP-07 — Verify repaired wheels and clean-environment imports

**P0 · Python/release · M · Depends on: EP-02, EP-06.** Historical: T-017,
T-094.

- Build and repair wheels using existing scripts/workflows. Validate actual
  shared-library dependencies, wheel names/tags, native artifacts and
  installation on clean target machines/containers across the declared Python
  matrix.
- Run the Python suite and examples from installed wheels. Exercise NumPy/SciPy
  and both PyTorch import orders for every configuration claiming coexistence.
  Treat OpenMP-off as the current default artifact; document opt-in OpenMP-on
  support separately.
- **Done when:** each published-candidate configuration has an artifact hash and
  passing clean-install evidence; no dependency on a developer build-tree rpath
  remains. A failed configuration is fixed or removed from the support claim.

#### EP-08 — Complete sanitizer, leak and unsafe-boundary evidence

**P0 · runtime/FFI · L · Depends on: EP-06.** Historical: T-012, T-014, T-015,
T-015-P, T-084, T-087.

- Run instrumented Rust+C ASan where supported, C UBSan, TSan/hazard probes with
  OpenMP on/off, the documented Miri subset and a refreshed geiger baseline. Add
  targeted Linux leak/lifetime checks and randomized container load/unload round
  trips for 32/64-bit indices and sparse/hypersparse inputs.
- Exercise publication lifetime, ownership/drop order, mutation refusal,
  lazy-cache state, parallel readers and writer publication. Make the
  instrumentation boundary and runtime-only suppressions visible in reports.
- **Done when:** the supported matrix passes without unexplained engine reports;
  exclusions are explicit. Preserve the `nvec_nonempty` publication fix and
  process-per-test probes; Miri results do not stand in for FFI coverage.

#### EP-09 — Enforce GraphBLAS thread budgets at engine entry points

**P1 · runtime/FFI · L · Depends on: EP-02, EP-06.** Historical: T-016; D-18.

- Integrate the existing `GxbContext` wrapper into calling threads for
  queries/analytics and define a process-level budget policy. Specify nested
  engagement, cleanup on errors and interaction with Python thread/GIL behavior
  and concurrent calls.
- Test actual kernel concurrency/oversubscription on an OpenMP-on build, not
  merely `NTHREADS` set/get round trips.
- **Done when:** configured limits are honored at supported execution
  boundaries, multithreaded results remain correct and throughput/latency
  evidence explains the chosen default.

#### EP-10 — Close FFI contract and JIT-off acceptance gaps

**P1 · runtime/FFI · M/L · Depends on: EP-01, EP-08.** Historical: T-010, T-012,
T-013, T-018, T-019''.

- Inventory exposed operations against direct tests; cover the missing
  vector/mixed/reduction paths actually used. Decide whether additional
  primitive markers, removeElement/eWiseUnion, `GrB_ALL`, COMPLETE waits and
  detailed GraphBLAS errors belong to the supported surface.
- Record the intentional process-lifetime initialization/finalization contract
  rather than adding global finalization solely to satisfy obsolete wording.
  Reproduce the JIT-off audit with raw measurements; resolve \>2× operators by
  PreJIT, scope reduction or an explicit recorded exception.
- Benchmark publication over varying row-vector counts and nnz, and correct the
  O(1) claim to the measured implementation cost.
- **Done when:** each retained acceptance item has a test/measurement or an
  approved supersession, and the JIT-off operator allowlist matches the
  evidence.

#### EP-11 — Automate Python process-model validation

**P1 · Python/runtime · M · Depends on: EP-07, EP-08.** Historical: S-01.

- Add process-isolated Python fork/spawn scenarios on Linux/libgomp and macOS
  for open handles, inherited transactions, new child opens and the documented
  unsupported inherited-snapshot behavior. Enforce timeouts to catch deadlocks.
- **Done when:** supported spawn/reopen paths pass and inherited-handle refusals
  occur before inherited locks/runtime access. Do not turn the documented
  unguarded-snapshot behavior into a support guarantee.

### C. Durability, recovery and maintenance

#### EP-12 — Specify and verify identity and policy behavior across recovery

**P0 · storage/runtime · L · Depends on: EP-01, EP-02.** Historical: T-044,
T-052; D-05, D-26.

- Build minimal reproductions combining `EpochRetired`, pinned readers,
  frees/reallocations, checkpoints, group commit and batched replay. WAL replay
  re-executes minting operations and checks expected IDs, while recovery
  currently uses default policies: establish precisely which combinations replay
  successfully.
- Specify whether epochs are process-local or durable and how
  slot-reuse/compaction options are restored or safely normalized. Reclaiming
  pending slots in a standalone checkpoint is already implemented; verify its
  interaction with subsequent WAL allocation order rather than reopening the
  fixed leak.
- **Done when:** every supported combination reopens with the same IDs and
  logical contents. Either implement the necessary metadata/replay semantics
  with compatibility handling or explicitly reject unsupported combinations
  before accepting writes. Potential replay drift is a hypothesis to test, not a
  confirmed defect from this planning inspection.

#### EP-13 — Inject actual group-flush failures at the facade boundary

**P0 · storage · L · Depends on: EP-01.** Historical: T-042, T-050, T-081.

- Extend the fault-injection path to fail writes/flushes in
  `flush_group`/`append_group`, including groups with queued later writers,
  log-bound checkpoint activity and checkpoint/reset failures. The existing
  facade flush hook controls timing, not an I/O failure result.
- Verify all waiters wake, no unflushed state is visible, no commit falsely
  returns success, later writes receive the documented failure, and reopening
  recovers an allowed prefix containing all acknowledged commits.
- **Done when:** deterministic error-path tests cover these properties without
  deadlocks and preserve normal batching performance.

#### EP-14 — Bring facade compaction coordination up to the core implementation

**P1 · storage/runtime · L · Depends on: EP-01, EP-12, EP-13.** Historical:
T-044, T-084.

- Compare core commit gating/wake-on-commit with facade `compact_inner` and
  timer/wake worker. Add suitable coordination to avoid repeated stale merges
  and unnecessary duplicate work while preserving reader independence.
- Exercise durable/plain/group commit, concurrent checkpoint, pinned snapshots,
  epoch retirement, cancellation/shutdown and worker errors. Compaction must
  change physical layout without inventing logical commits or losing newer
  state.
- **Done when:** deterministic race tests and a sustained-write benchmark show
  logical equivalence, worker shutdown, bounded backlog and measured
  stale-merge/p99 behavior.

#### EP-15 — Introduce safe WAL prefix reclamation during concurrent checkpoints

**P1 · storage · XL · Depends on: EP-12, EP-13, EP-14.** Historical:
T-051–T-054; D-23/D-24.

- Design a versioned retained-prefix/start-watermark contract alongside `TAIL`,
  segment sequence checks and checkpoint publication. Current replay
  deliberately rejects missing leading segments; deleting covered segments
  without changing that contract is unsafe.
- Implement atomic publication/reclamation order, compatibility/refusal
  behavior, interruption recovery and log-bound backpressure for sustained
  writes. Specify oversize-transaction and checkpoint-in-flight exceptions.
- **Done when:** crashes at every publication/deletion step recover correctly,
  unexpected missing segments remain detectable, and the log shrinks while
  writers continue. Existing synchronous fallback remains until this is
  demonstrated.

#### EP-16 — Close read-only filesystem and WAL integrity contract gaps

**P1 · storage · M/L · Depends on: EP-02, EP-12.** Historical: T-050, T-052,
T-053.

- Separate checkpoint inspection from orphan GC for read-only open. Check all
  filesystem effects, including lock files and orphan directories; document
  exactly what read-only means and the existing exclusion of a concurrent
  read-write opener.
- Decide whether newly created logs require integrity metadata from the first
  segment. Define what can be detected if `TAIL` itself is deleted and how
  legacy logs differ; assess strict-mode/versioning rather than promising
  impossible detection without an independent anchor.
- **Done when:** fixtures demonstrate the advertised read-only behavior and
  missing/truncated metadata outcomes. Retain explicit refusals for corrupt
  earlier segments; automatic repair needs a separate design.

#### EP-17 — Publish a complete versioned persistence specification and fixtures

**P1 · storage · M · Depends on: EP-12, EP-16; EP-15 for the prefix-reclamation
revision.** Historical: T-054.

- Document byte layouts for record/segment framing, CRCs, `TAIL`/`NDLT`, facade
  WAL bodies, checkpoint files, watermarks and lock files. Separate current
  formats from proposed extensions.
- Commit generated worked examples and compatibility/corruption fixtures. Record
  whether old versions are supported, migrated or rejected, including current
  checkpoint-v1 rejection.
- **Done when:** examples are regenerated/checked against encoders and decoder
  tests cover truncation, invalid lengths, CRC-valid semantic corruption and
  unsupported versions.

#### EP-18 — Model durability transitions and expand crash campaigns

**P1 · storage/runtime · L · Depends on: EP-12, EP-13, EP-14, EP-16.**
Historical: T-081, T-084.

- Build a small model of writer/group leader/publication/checkpoint/compactor
  interactions using Loom or another explicitly justified exploration method.
  Keep GraphBLAS outside the pure-Rust model; pair it with instrumented
  integration tests.
- Extend the existing SIGKILL/oracle campaigns to supported feature combinations
  on Linux and macOS, with reproducible workload seeds and acknowledged/started
  boundaries. Add failing flush and recovery-memory cases.
- **Done when:** modeled safety/liveness invariants and integration campaigns
  pass with retained logs. Report simulation, SIGKILL and actual power-loss
  evidence as different categories; real power-cut/fsync-lie testing remains an
  external lab task if required by the support promise.

#### EP-19 — Make checkpoint/recovery memory a regression gate

**P1 · storage/performance · L · Depends on: EP-01, EP-12.** Historical: T-051,
T-052, T-083.

- Add process-isolated allocation/peak-memory checks for streaming save/load,
  properties, identified edges and recovery. Measure peak RSS separately from
  transient Rust heap and test a total budget, not just per-file limits.
- Benchmark catalog buffering and calibrate estimated column/identified charges.
  Run the mutation corpus against the current streaming loader. Measure
  open-time replay across transaction sizes and tail lengths; identify
  materialization outside the advertised bound.
- **Done when:** regression thresholds have measured justification and low
  flakiness, controlled over-budget cases fail cleanly, and timings/memory
  include realistic identified/hyper/property-heavy cases. Assign large-host
  10^7–10^8 runs to EP-39.

#### EP-20 — Design and implement checkpoint compression

**P2 · storage · L/XL · Depends on: EP-02, EP-17, EP-19.** Historical: D-24;
T-051/T-052.

- Evaluate zstd dependency policy and streaming framing; specify
  decoded-size/total-memory limits, CRC coverage, codec selection and format
  compatibility before adding a codec.
- **Done when:** compressed/uncompressed fixtures,
  corruption/decompression-limit tests and representative CPU/time/size
  measurements pass. Adopt compression only with an explicit format version and
  an evidenced default.

### D. Properties, schema and data interchange

#### EP-21 — Implement chunk-level copy-on-write property storage

**P1 · storage · L · Depends on: EP-01.** Historical: T-030, T-043.

- Replace deep-cloned populated chunks with shared immutable chunks and
  copy-on-first-write. Handle validity, strings/interner ownership, Bytes/Any,
  widening, rollback and deletion; do not leave a whole-interner clone as an
  unmeasured hidden cost.
- Preserve checkpoint compatibility if the change is only in-memory. Benchmark
  one-cell updates and 1,000 commits with short- and long-lived readers over
  large property columns.
- **Done when:** snapshot isolation tests pass for each value family and
  widening path, and allocation/write cost tracks touched chunks rather than the
  full populated column in the intended workload.

#### EP-22 — Build a versioned schema/catalog layer

**P2 · storage/query · L/XL · Depends on: EP-02, EP-21.** Historical: T-030,
T-033.

- Specify declared versus inferred types, widening/Any rules,
  relation/role/label identity, namespaces and schema errors. Enforce/report the
  planned types×roles cap, with backward-compatible handling of existing files.
- Add a staged batch-validation API so imports can validate schema and values
  before mutation. Replace the checkpoint catalog stand-in through a documented
  format transition where needed.
- **Done when:** invalid batches leave the graph unchanged, schema survives
  reopen, and Rust/Python introspection and resource-limit errors agree.

#### EP-23 — Add edge and hyperedge property families end to end

**P2 · storage/query · XL · Depends on: EP-12, EP-17, EP-21, EP-22.**
Historical: T-026, T-030, T-091.

- Define property ownership for identified edges/hyperedges versus identity-free
  structural pairs, then implement column families keyed by the appropriate
  generation-tagged IDs.
- Wire transactional mutation, delete cleanup, WAL, checkpoint/recovery,
  invariant checking, gather, query projection and Python APIs together. Define
  defaults/migration for older data.
- **Done when:** create/update/delete/reuse/reopen preserves edge properties
  with no stale-slot aliasing, and multi-edge gather returns the correct value
  per edge. Treat this as a capability expansion, not a small gather patch.

#### EP-24 — Implement typed column predicates and measure their crossover

**P2 · query/performance · L · Depends on: EP-21; EP-22 for schema-aware
dispatch.** Historical: T-031.

- Add typed slot-range reads and bitmap/selection processing for large
  frontiers, with interned-ID comparison where valid. Retain the small-frontier
  path and define AND/OR/NOT, IN/prefix, null and mixed-number behavior
  consistently.
- **Done when:** scalar-reference differential tests agree and a 10^7-row
  benchmark establishes when the vectorized path wins. Update planner decisions
  using measured thresholds rather than assuming all column scans should
  vectorize.

#### EP-25 — Define configurable hyperedge deletion/cascade behavior

**P2 · storage/API · M · Depends on: EP-02, EP-22.** Historical: T-022.

- Specify per-type handling when a member is removed or a hyperedge becomes
  empty. Preserve the existing keep-hyperedge/drop-membership behavior as the
  compatibility default unless a recorded decision changes it.
- **Done when:** selected policies work across direct API and GQL writes, are
  persisted/replayed consistently, and have deletion/oracle tests including
  edge-property cleanup when EP-23 is enabled.

#### EP-26 — Make HIF round trips preserve supported edge attributes

**P2 · storage/Python · M · Depends on: EP-23, EP-25.** Historical: T-091.

- Map HIF edge attributes to the new property families and report
  unrepresentable values explicitly. Preserve IDs, roles, memberships and node
  properties through import/export/import.
- **Done when:** a fixture with node and edge attributes round-trips with an
  explicit report of any unsupported fields; no supported edge attribute
  disappears silently.

#### EP-27 — Resolve Parquet dependency policy and add staged interchange

**P2 · maintainer/storage · L · Depends on: EP-02, EP-22; dependency decision
required.** Historical: T-091.

- Reevaluate the actual proposed dependency tree against `deny.toml`; select a
  compatible implementation or record an approved narrow policy exception. The
  previously evaluated Arrow dependency tree was deferred for a license
  conflict.
- Define tables/types/IDs/roles/nulls and supported property families; implement
  bounded staged import/export with useful diagnostics. EP-23 is additionally
  required if edge properties are included.
- **Done when:** dependency gates pass and malformed-input/round-trip tests
  demonstrate the declared mapping. Do not weaken the entire allowlist to add
  one format.

#### EP-28 — Add a direct HyperNetX adapter

**P2 · Python · M · Depends on: EP-03, EP-07, EP-22.** Historical: T-094.

- Confirm direct object import is useful beyond HIF. Define mapping for edge
  identity, role-free memberships, node/edge attributes and unsupported values;
  keep HyperNetX optional.
- **Done when:** fixtures import through supported HyperNetX versions with
  documented conversion semantics. Add EP-23/EP-26 as prerequisites if full
  edge-attribute preservation is promised.

### E. Query execution and language

#### EP-29 — Publish the implemented grammar and language support contract

**P1 · query · M · Depends on: EP-01, EP-02.** Historical: T-100–T-105; D-31,
Q-06.

- Write a current grammar covering MATCH/patterns, expressions/shaping,
  WITH/UNION, hyperedges, paths/selectors, CALL and writes. Document precedence,
  scope, set versus bag behavior, nulls, budgets and explicit refusals.
- Reconcile parser routing and `gql-conformance.md`; identify Q-06 decisions
  rather than implying ISO GQL/openCypher compatibility. Existing conformance
  coverage should remain the starting point.
- **Done when:** supported syntax and examples map to tests; documented refusals
  point at the offending construct; no design header still calls the whole
  language unimplemented.

#### EP-30 — Unify semantics verification across executors

**P1 · query · L · Depends on: EP-29.** Historical: T-024, T-063, T-068, T-080.

- Enumerate at least 30 representative semantic patterns and evaluate equivalent
  supported cases through builder/set, binding-table/staged, Rust/Python and an
  independent small-graph oracle. Test routing boundaries, WALK minimum
  lengths/cycles, parallel edges, OPTIONAL/nulls, role intersections, writes and
  atomic failure.
- Cover unsupported path/pattern/shaping/write combinations and typed budget
  errors; verify budgets refuse excess work rather than silently truncate
  results. Expand deeper seeded mutation sequences and preserve failing seeds.
- **Done when:** the suite names its intended semantics and all applicable
  executor pairs agree. Reference Python prototype reachability is not an oracle
  until its known minimum-length error is addressed.

#### EP-31 — Share planner invariants and make expensive plans observable

**P2 · query · L · Depends on: EP-24, EP-29, EP-30.** Historical: T-060–T-062.

- Bring filter-before-expand, bound/unbound analysis and Collect/Bind placement
  guarantees to builder plans. Decide which existing traversal abstractions
  should implement the intended `TopologyRead` contract; avoid renaming working
  code solely to match old text.
- Expose explain output for selected executor, join kind/start side, filters,
  gathers and algebraic bridges. Preserve measured small-frontier choices.
- **Done when:** plan-validation tests prevent late-filter regressions and
  explain reflects actual execution for equivalent builder/GQL cases.

#### EP-32 — Introduce reusable statistics and snapshot-scoped caches

**P2 · query/performance · L · Depends on: EP-21, EP-22, EP-30.** Historical:
T-063, T-064, T-072.

- Define incremental relation/label cardinalities and NDV estimates, cost/error
  bounds and persistence or rebuild rules. Make them available to the builder
  and GQL planners.
- Add bounded snapshot-scoped caches for structural relation unions and
  live-induced analytics views, with version-aware invalidation and
  reader-memory accounting.
- **Done when:** updates/deletes/reopen produce valid statistics and caches
  cannot cross snapshot boundaries or grow without a budget; representative
  plans show measurable benefit.

#### EP-33 — Decide and implement workload-justified indexes

**P3 · query/storage · XL · Depends on: EP-03, EP-22, EP-24, EP-31, EP-32.**
Historical: T-032; D-22.

- Use selectivity and observed user queries to choose whether equality indexes
  are worthwhile; range indexes are a separate optional decision. Specify
  mutation maintenance, snapshot isolation, memory and reopen/rebuild cost.
- **Done when:** selected indexes survive differential mutation/recovery tests
  and improve representative total query latency enough to justify write/memory
  cost. If evidence does not justify them, record continued deferral.

#### EP-34 — Complete relational and algebraic operators selected for support

**P2 · query · XL · Depends on: EP-03, EP-30, EP-31, EP-32.** Historical: T-061,
T-066, T-067.

- Split into reviewable packages: morsel/selection-vector executor and builder
  aggregation; guarded MaskedMxM for cyclic set patterns; algebraic path
  reconstruction and weighted SSSP parents. Existing GQL path enumeration does
  not automatically fulfill the algebraic parent/reconstruction contract.
- Choose packages by workload and value attribution. Add IndexLookup only after
  EP-33 if an index is selected.
- **Done when:** each promoted package agrees with an independent oracle and has
  memory/latency comparisons against the current executor. Do not rewrite all
  execution paths before a benchmark establishes the bottleneck.

#### EP-35 — Extend language composition in explicit increments

**P3 · query · XL · Depends on: EP-03, EP-29, EP-30; EP-23 for edge-property
syntax.** Historical: T-100–T-105.

- Rank the current conformance limits: shaping with paths/hyperedges, WITH
  ordering/expressions, UNION-branch shaping, richer write prefixes/expressions
  and query parameters. Design and implement one coherent increment at a time.
- **Done when:** each accepted feature updates grammar, conformance matrix,
  budget rules, refusals and differential tests together. Leave unsupported
  combinations explicit; full GQL/Cypher compatibility remains outside the
  current claim.

### F. Public API, validation and performance

#### EP-36 — Expose invariant diagnostics through the facade and Python

**P1 · API/Python · M · Depends on: EP-02, EP-08.** Historical: T-082, T-090.

- Wrap the existing core `Snapshot::check()` report without leaking GraphBLAS
  types. Define stable diagnostic fields and cost expectations, and expose the
  same report to Python.
- Add targeted invalid-state tests for side tables, CSR/publication and other
  uncovered violation kinds using internal test fixtures.
- **Done when:** users can inspect a loaded graph through public Rust/Python
  APIs, diagnostics identify the offending structure, and the facade's
  unsafe/GraphBLAS boundary checks continue to pass.

#### EP-37 — Expose supported durability and maintenance controls in Python

**P2 · Python · M/L · Depends on: EP-07, EP-11, EP-12, EP-13, EP-14, EP-16.**
Historical: T-094.

- Bind read-only open, selected durable options, concurrent checkpoint and
  compaction controls only after their Rust contracts are verified. Specify
  worker ownership, close/join behavior, exceptions, cancellation and GIL
  release around blocking work.
- **Done when:** wheel-installed tests cover success/failure/lifetime cases and
  docs identify experimental combinations. Existing synchronous open/checkpoint
  support stays compatible.

#### EP-38 — Build a minimal operational CLI

**P2 · API/release · L · Depends on: EP-02, EP-17, EP-36.** Historical: T-092.

- Add `nodus-cli` create/import/export/stats/check commands using the facade.
  Decide how `bench` delegates to the existing benchmark harness; define paths,
  read-only behavior, error/exit codes and machine-readable diagnostics.
- CSV/MatrixMarket/HIF can be the initial formats. Add Parquet only after EP-27.
  Any text query command should follow EP-29 and the scope decision; do not
  revive the superseded JSON query DSL.
- **Done when:** end-to-end fixtures create a database, import, inspect/check,
  reopen and export without direct core/FFI exposure; invalid inputs produce
  useful nonzero exits.

#### EP-39 — Make real datasets reproducible and run missing scale validation

**P1 · performance · L plus data/host access · Depends on: EP-01, EP-03,
EP-36.** Historical: T-005, T-052, T-070, T-085, T-086.

- Record source, terms, checksum, schema/counts and preprocessing for every
  dataset. Add missing LDBC Graphalytics fetch/load support and LDBC SNB
  SF0.1–1/DBLP co-authorship validation, or record an explicit substitution
  decision rather than marking named datasets complete.
- Run invariant checks and query correctness on loaded data. Include
  multi-role/multi-level hypergraphs and ≥5 real graph analytics cases. Run full
  identified LiveJournal and 10^7–10^8-edge
  structural/identified/incidence/hyper/transposed cases on adequately sized
  hosts.
- **Done when:** reproducible manifests and raw output identify successes,
  resource-limit failures and unexecuted sizes separately. Local preserved
  inputs with unverified provenance do not become redistributable fixtures by
  assumption.

#### EP-40 — Build independent analytics and performance baselines

**P1 · performance/query · L · Depends on: EP-06, EP-09, EP-19, EP-39.**
Historical: T-024, T-052, T-070, T-085.

- Compare analytics correctness and runtime against LAGraph where required, with
  aligned graph semantics and configuration; retain independent small-graph
  oracles. Measure SSSP/joins, PageRank, bounded reachability, concurrent-reader
  scaling, load/recovery, property gather and large imports.
- Use quiet machines, fresh processes where needed, repeated runs and host/load
  metadata. Report p50/p95/p99, memory, throughput, input checksums and
  correctness checks; revisit the historical ≤2× analytics target explicitly.
- **Done when:** all figures identify the tested SHA and configuration and
  include the previously missing split rows. Old loaded-machine numbers remain
  historical rather than release guarantees.

#### EP-41 — Optimize identified and hypergraph hot paths from profiles

**P2 · performance/storage · L/XL · Depends on: EP-19, EP-40.** Historical:
T-025, T-026, T-027, T-029.

- Prioritize measured costs: identified nested-map side-table memory,
  identified/small-batch imports, role AND/OR dedup and hub-heavy `levels_col`
  transpose creation. Evaluate compact side tables, bulk paths, slot-based dedup
  and bounded transpose caching independently.
- **Done when:** selected changes preserve edge identity/multiplicity and
  newest-wins semantics, pass oracle/recovery tests and improve measured
  end-to-end latency or memory. Direct structural/hyper batch imports are
  already done and serve as the baseline.

#### EP-42 — Add stable performance regression gates

**P2 · performance/release · M · Depends on: EP-19, EP-40.** Historical: T-051,
T-085.

- Separate deterministic correctness/allocation gates from noisy wall-clock
  performance. Preserve process isolation for global allocator metering. Use
  controlled periodic/dedicated-runner benchmarks for throughput and tail
  latency with evidence-based tolerances.
- **Done when:** an intentional regression is detected, ordinary runner noise
  does not dominate the signal, and trend artifacts retain candidate/base SHAs.
  Do not solve failures by repeatedly widening thresholds.

### G. Release and longer-term decisions

#### EP-43 — Produce a verifiable developer-preview candidate

**P1 · maintainer/Python-release · M · Depends on: EP-02, EP-06, EP-07,
EP-08, EP-11, EP-29, EP-30, EP-36.**

- Select an actual preview version; reconcile root `0.0.0`, `publish = false`,
  Python metadata, names/tags and supported distribution channels. Prepare
  source/wheel artifacts, hashes, NOTICE/licenses, release notes, examples and
  reproducible build instructions.
- Exclude or explicitly reject unsupported durable combinations discovered by
  EP-12/EP-13 before distributing APIs that accept them. Any unresolved baseline
  failures within supported scope block the candidate.
- **Done when:** a clean environment can install/use the candidate and its
  support/experimental limits match demonstrated behavior. Publishing
  credentials/destination and publication itself are a separate explicit release
  action; this planning task performs none.

#### EP-44 — Qualify a supported durable preview

**P1 · maintainer/storage · M after prerequisites · Depends on: EP-12, EP-13,
EP-14, EP-16, EP-17, EP-18, EP-19, EP-40, EP-43.**

- Publish recovery, acknowledgement, read-only, memory, checkpoint/backpressure
  and feature-combination contracts backed by the candidate's evidence. Retain a
  documented log-bound stall limitation if prefix reclamation is not included.
- **Done when:** recovery and concurrency acceptance criteria pass across the
  supported matrix and users can distinguish durability guarantees from untested
  hardware power-loss claims. Add EP-15 as a prerequisite only if concurrent
  prefix reclamation is promised; add EP-37 for Python parity if promised.

#### EP-45 — Decide post-preview investment and deferrals

**P3 · product/maintainer · S decision, implementation separate · Depends on:
EP-03, EP-04, EP-40, EP-43.**

- Rank compression, schema/property expansion, indexes, executor work and
  language composition against observed needs. Preserve EveryCommit/Immediate
  defaults until a recorded decision uses validated workload and maintenance
  evidence to change them.
- Keep Node bindings conditional on demand, WASM as a separate pure-Rust effort,
  Windows/macOS OpenMP-on wheels outside current coverage, and
  metagraph/nested-edge support exploratory unless Q-09 gains a concrete use
  case. Revisit membership weights/ordinals (Q-04) only with specified
  semantics.
- **Done when:** every promoted investment has a user need, owner, acceptance
  criteria and dependencies; deferred work has an explicit revisit trigger.

## 4. Milestones and dependency structure

These are completion gates, not promised calendar dates. They allow preparation
on independent streams while keeping release claims tied to evidence.

| Milestone | Required outputs | Main dependency/bottleneck |
|----|----|----|
| M0 — Accurate baseline | EP-01, EP-02 | Current test/build evidence and scope decisions. |
| M1 — Platform confidence | EP-06, EP-07, EP-08, EP-11 | Remote/runner access, native builds and clean-wheel validation. |
| M2 — Durable contract | EP-12, EP-13, EP-14, EP-16, EP-17, EP-18, EP-19 | Identity/replay semantics and deterministic failure/concurrency coverage. |
| M3 — Useful validated workload | EP-03, EP-04, EP-36, EP-39, EP-40 | External users, provenance, reference tooling and large/quiet hosts. |
| M4 — Developer preview | EP-43 plus resolved supported-scope baseline failures | M0/M1, contribution/release decisions, documented language semantics. |
| M5 — Supported durable preview | EP-44 | M2, M4 and relevant M3 performance evidence. |
| M6 — Workload-selected expansion | EP-45 and selected P2/P3 packages | Product evidence and benchmarked bottlenecks. |

Principal chains:

1.  **Distribution:** EP-01 → EP-02/EP-06 → EP-07/EP-08 → EP-11 → EP-43.
2.  **Durability:** EP-01/EP-02 → EP-12; EP-01 → EP-13; these converge on EP-14
    → EP-18 → EP-44. EP-16/EP-17 and EP-19 are additional required inputs.
    Prefix reclamation EP-15 is a separate format branch.
3.  **Property capability:** EP-21 → EP-22 → EP-23 → EP-26. EP-24 supplies the
    predicate path; EP-27/EP-28 add selected interchange independently where
    their property scope permits.
4.  **Query optimization:** EP-29 → EP-30 → EP-31, with EP-24/EP-32 feeding the
    planner; user evidence EP-03 gates EP-33/EP-34/EP-35 investment.
5.  **Evidence:** EP-03/EP-36 → EP-39, then EP-06/EP-09/EP-19/EP-39 → EP-40 →
    EP-41/EP-42/EP-45. EP-04 uses the selected user workload to reassess the
    architecture's value.

No precise elapsed schedule is credible until runner access, staffing, user
recruitment and supported scope are known. Re-estimate after M0 and after the
first successful native wheel matrix. Do not reuse the original greenfield
65–85-week estimate for this substantially implemented codebase.

## 5. Recommended starting queue

1.  **Start EP-01 immediately:** produce the revision-specific baseline and a
    current open-issue inventory.
3.  **Complete EP-02:** agree on preview scope and documentation precedence from
    the baseline.
4.  **Activate EP-06:** obtain the actual remote/runner destination and run
    existing workflows; use failures to refine EP-07/EP-08.
5.  **Start EP-12 and EP-13:** establish whether current optional combinations
    have recovery or failure-path defects before expanding exposure.
6.  **Follow with EP-21, EP-29 and EP-36:** property COW, language contract and
    public invariant diagnostics are useful independent implementation packages
    once baseline findings are understood.

For a small team, limit active implementation to one package per responsible
owner; complete and verify changes before opening another large storage/query
branch. Run cheap local checks continuously and reserve expensive platform/scale
runs for relevant candidate changes.

## 6. Coverage of the historical backlog

The mapping below preserves requirement provenance. A mapped task may close a
missing acceptance item through implementation, fresh evidence or an explicit
supersession; it does not mean the original task must be rebuilt.

| Historical requirements | Execution packages |
|----|----|
| P-001, P-005, P-006 | EP-03, EP-04 |
| P-002/P-003/P-004, S-02/S-03/S-05, T-015-P | Keep existing results; reconcile/version in EP-01/EP-04; current safety evidence in EP-08 |
| S-01 | EP-11 |
| T-001/T-002/T-003/T-004/T-005/T-006 | EP-01/EP-02/EP-06, EP-39 |
| T-010 through T-018 | EP-06 through EP-11; binding regeneration remains an existing gate |
| T-019'' | EP-08/EP-10; retain the read-only arena implementation |
| T-020/T-021/T-023/T-025/T-027/T-029 | Existing implementation; preserve through EP-08/EP-12/EP-30/EP-41 |
| T-022/T-024/T-026 | EP-25; EP-30/EP-31/EP-40; EP-23 |
| T-030/T-031/T-032/T-033 | EP-21/EP-22/EP-23; EP-24; EP-33; EP-22 |
| T-040/T-041/T-042/T-043/T-044 | Existing transaction/snapshot path; EP-12/EP-13/EP-14/EP-18/EP-21 |
| T-050 through T-054 | Existing WAL/checkpoint path; EP-12 through EP-20 |
| T-060 through T-064, T-066/T-067/T-068 | EP-29 through EP-34 |
| T-070/T-071/T-072 | Existing analytics; EP-32/EP-39/EP-40 |
| T-080 through T-087 | EP-08/EP-18/EP-19/EP-30/EP-36/EP-39/EP-40/EP-42 |
| T-090/T-091/T-092/T-093/T-094 | EP-02/EP-07/EP-11/EP-26/EP-27/EP-28/EP-36/EP-37/EP-38 |
| T-100 through T-105 | EP-29/EP-30/EP-35; language implementation already exists |
| Superseded S-04, T-019 iterator shim, T-028, T-065 and old Base+delta decisions | Retain historical records; no new implementation solely to match withdrawn definitions |

## 7. Evidence, limitations and maintenance of this plan

Primary repository sources:

- [Current plan](PLAN.md), [historical task audit](PLAN-STATUS.md),
  [consolidation status](REPOSITORY-STATUS.md), [owner override and
  implementation history](V0-SCAFFOLD-STATUS.md).
- [Decision log](design/decision-log.md),
  [topology](design/03-topology-storage.md),
  [persistence](design/05-persistence.md),
  [concurrency](design/06-concurrency-v1.md),
  [build](design/07-build-packaging.md).
- [GQL implementation sketch/history](design/09-v2-language.md),
  [machine-checked conformance matrix](design/gql-conformance.md),
  [format](format.md), [memory model](memory-model.md), [unsafe
  audit](unsafe-audit.md), [API guide](api-guide.md).
- [CI coverage and limitations](../ci/README.md), [checkpoint
  streaming](lane-notes/streaming-load.md), [maintenance
  follow-up](measurements/maintenance/deferred-compaction-lane.md), [Phase P
  decision report](phase-p-decision-records/P006-GO-NO-GO-REPORT.md).
- Code inspected includes [facade
  database/recovery/maintenance](../crates/nodus/src/database.rs), [WAL
  payloads](../crates/nodus/src/wal.rs), [checkpoint
  encoder/loader](../crates/nodus-store/src/checkpoint.rs),
  [allocator](../crates/nodus-core/src/id.rs),
  [columns](../crates/nodus-core/src/columns.rs), [thread
  contexts](../crates/graphblas/src/context_thread.rs), [GQL
  surface](../crates/nodus-gql/src/lib.rs) and [current Python GQL
  regression](../crates/nodus-py/tests/test_durable_gql.py).

Planning-pass checks:

- Starting worktree was clean; HEAD and submodule state were inspected. No
  remote is configured. The submodule reports GraphBLAS v10.5.1 at
  `afbe9aaefe5df7632ca82b478d65d0f6c1e14db0`.
- `python3 scripts/check-api-guide.py` passed: 26 Rust and 27 Python blocks
  match their example files.
- The selected checkpoint regression passed. Other tests in this invocation
  were filtered out:

  ``` sh
  cargo test --offline -p nodus-store -p graphblas-sys \
    --features graphblas-sys/system \
    save_with_pending_retired_slots_reloads_them_reusable -- --nocapture
  ```
- The full Rust/Python suites, remote CI, native wheels, sanitizers and
  performance campaigns were not rerun for this planning task. Existing reports
  are historical evidence. EP-01/EP-06 establish the fresh baseline.
- No external research was used: this is a repository-derived engineering plan,
  not a fresh dependency-security or external-dataset assessment.

For each promoted package, create a tracking record containing its EP ID, owner,
chosen scope, prerequisites, acceptance checks, implementation/test references
and completion SHA. Update this plan when evidence changes priority or
dependencies; preserve historical reports as historical reports.
