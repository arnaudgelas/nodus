# Repository status — 2026-10-04

The swarm consolidated the documentation lineage and all engine/follow-up lanes into `main`.
This is an embedded in-memory engine with checkpoint save/load. Its log/recovery primitives
are not yet connected to the public facade's commit path; it is not a durable v1 database.
The explicit owner override of the Phase P engineering gate remains in `V0-SCAFFOLD-STATUS.md` §0.

## Completed in this consolidation

- Integrated all 22 previously pending commits from benchmark, scratch, log-crash,
  UBSan/Clippy, and CI follow-up lanes, plus subsequent swarm fixes.
- Fixed exact unbounded WALK reachability for minimum lengths above zero in the reference
  and slot paths. Independent literal WALK tests cover cycles, self-loops, longer alternative
  paths and minimum lengths beyond the graph diameter.
- Rejected duplicate/reordered committed log transactions, invalid framing and missing
  leading/interior segments before replay or mutation. Preserved interleaving, ID gaps and
  retry of the latest uncommitted transaction. Invalid append groups write no prefix.
- Removed obsolete benchmark guard arguments; integrated pooled scratch and identified
  relation probes. Historical timings describe their recorded engine revision, not this tree.
- Replaced sparse label scans and invariant checks with `Column::iter_present`, preserving
  the independent simple property oracle. Join plans now record the actual join kind.
- Resolved safety-audit findings F2–F5; refreshed source counts and the algorithm FFI boundary.
- Added strict Clippy, UBSan jobs, action SHA maintenance, wheel-name and default-wheel
  PyTorch coexistence checks; reviewed Linux sanitizer toolchain/runtime configuration.
- Preserved benchmark inputs at ignored `data/real/`; archived detached verification heads
  with `archive/reader-gates` and `archive/checkpoint-audit` tags. Integrated commits remain
  reachable in main history. The throwaway prototype remains on `phase-p-prototype`.

Checkpoint save now streams structural/hyper CSR, identified triples, sparse columns, catalog,
and generation vectors with incremental CRC32C; v2 bytes are unchanged. The independently
measured production 1M-entry structural save added 8,812 bytes of Rust heap. Direct validated
CSR restoration bypasses mutable matrices/write-map rebuilds for structural/hyper relations.
Three isolated release runs reduced structural transient heap from 79.25 MB to 18.50 MB,
and hypergraph heap from 80.08 MB to 19.30 MB. See `lane-notes/checkpoint-direct-load.md` and
raw measurements. A parent rerun measured 18,497,711 bytes and 24.6 ms load at 1M structural
entries; timing differs under machine load. These are measurements of the recorded revisions,
not a claim of end-to-end streaming load or a fixed throughput guarantee.

Checkpoint save/load and garbage collection now use cross-process file locks. Metadata
preflight rejects unsafe names and filename collisions; files are created without truncating
existing data. Load rejects inode aliases and symlink traversal, including the snapshot root.
Concurrency, crash sweeps and malformed metadata fixtures cover these protections.

Independent review also fixed empty-state recovery dropping transaction zero; checkpoint
watermark zero still correctly skips transaction zero. Inherited WriteTxn mutation/schema,
commit, abort/drop now refuse use before accessing inherited locks; child-only refusal leaks
the inherited working state/Inner rather than destroying GraphBLAS objects in the child.
The opt-out is tested in isolation; real-fork and acquired Snapshot behavior remain unverified.

## Important remaining work

| Priority | Work | What is missing / what can unblock it |
|---|---|---|
| Release | Run Linux x86-64/aarch64 and macOS wheel workflows | No remote or runner is configured here. Static validation cannot establish successful builds, repaired wheels, artifact layouts, or runtime coexistence. |
| Product | P-005 user validation and mutation interviews | At least 3 of 5 external users validating the role model and actual workload evidence. Engineering is already authorized by override; funding/product validation is still incomplete. |
| v1 | Connect WAL/recovery to facade commits | Operation encoding/apply target, durable-before-publish lifecycle, real replay into loaded state, log/checkpoint watermark, bounded log/backpressure, snapshot-drain retry and failure state. Do not expose durability claims until these are implemented and crash-verified together. |
| v1 | Epoch retirement and background compaction (opt-in built; default unchanged) | Built as opt-in only: `CompactionPolicy::Deferred`, `Database::compact*`, background `Compactor`, `SlotReusePolicy::EpochRetired` plus a reader-pinning snapshot ledger, in core and the facade; oracle-differential tests cover pinned readers, stale plans and a concurrent compactor. Default stays EveryCommit/Immediate until workload evidence justifies OLTP tiering. Measured on this tree (release, Apple M-series, 1M-edge relation, 400 single-edge commits; `docs/measurements/maintenance/`): EveryCommit p50 7.3 ms; foreground tiered:4:4 p50 0.21 ms / p99 4.1 ms at 5 levels (1-hop read 99 -> 360 ns); Deferred(8)+background compactor p50 0.21 ms but p99 24-54 ms (backpressure merges plus compactor contention; 37-42 of ~63 full-compaction merges went stale), so it did not beat foreground tiering on tail latency; epoch retirement cost 1.1x slots with no reader pinned and 6x (60,000 vs 10,000) with one reader pinned across 50 churn rounds. One quiet-machine repeat varied p99 by 2x; treat as indicative. Remaining: checkpoint save drops slots pending retirement (they become dead-forever; checkpoint lane), no wake-on-commit trigger, no multi-process or WAL interaction, Python binding exposes only the `deferred` policy name. |
| Persistence | Compression | Zstd framing, decoder limits, compatibility/versioning and measurements; no new dependency was introduced here. |
| Persistence | End-to-end streaming load and bounded recovery memory | Direct CSR reconstruction reduces rebuilding, but per-file buffering, allocator/column validation, total budget accounting and identified side-table memory still need attention. |
| Persistence | Detect missing final log segments | The current segment format has no durable expected-tail manifest/header chain, so deletion of a suffix cannot always be detected. Earlier torn segments are rejected without a repair path. |
| Validation | LDBC SNB and remaining real-data probes | Multi-role/multi-level hypergraphs, full LiveJournal identified relations on a larger-memory host, concurrent-read scaling, SSSP/join performance and repeat measurements on a quiet machine. |
| Performance | Hypergraph slot dedup and direct sorted-COO imports | Benchmark-local slot dedup is not yet an engine path. Imports still pay per-entry write-map overhead. |
| API | Forked inherited snapshots | Database and inherited transaction entry guards exist. Already-acquired snapshots remain explicitly unguarded; add real-fork process tests and settle that contract. |
| API | Scoped planner/statistics and indexes | Filter-before-expand is not mechanically enforced. Indexes remain deliberately deferred unless users need them. |
| Interchange | Parquet and richer edge-property interchange | The evaluated Arrow tree conflicts with the licence allowlist. Reevaluate dependencies or explicitly change policy; CSV/MatrixMarket remain structural and HIF skips edge attrs. |
| Data | Dataset provenance | Some benchmark source terms/provenance are unverified; inputs are preserved locally, not redistributed. |

## Validation and cleanup

Final local validation on macOS using system SuiteSparse:GraphBLAS 10.5.1:

- Workspace build and all 440 Rust tests passed; 9 deliberate/manual helpers were ignored.
- All 97 Python tests and the Python guide example passed against the built extension.
- Strict workspace Clippy and public Rustdoc passed. Actionlint, guide checks, cargo-deny
  advisories/bans/licenses/sources, NOTICE verification and whitespace checks passed.
- Miri passed all 6 selected CRC32C tests and all 20 selected log/record/segment/fsync tests.
  The first combined run stopped at an unsupported macOS `fclonefileat` fixture operation;
  replacing that test-only copy with read/write allowed the remaining 20 tests to pass.
  This is pure-Rust coverage, not GraphBLAS FFI or checkpoint-lock Miri coverage.
- The inherited-transaction fork opt-out test passed in an isolated environment.
- Production checkpoint measurements are retained in `measurements/consolidation/`.

Cleanup leaves **2 branches** (`main`, `phase-p-prototype`) and **1 worktree**. Starting
inventory was 47 branches and 21 worktrees; the consolidation created 4 temporary branches
and 3 temporary worktrees. All 49 removed branch refs and 23 removed worktrees were
integrated or superseded; detached review heads have archive tags. The prototype retains
unique historical experiments. `lane-notes/worktree-cleanup.json` records removed branch
tips. Ignored real datasets remain in `data/real/`. No Git remote is configured, so these
changes are committed locally.
Historical gate records in `V0-SCAFFOLD-STATUS.md` remain evidence of those revisions, not a
claim that every gate ran again on this consolidation. CI/runner, Linux and power-cut tests
must not be represented as executed locally.
