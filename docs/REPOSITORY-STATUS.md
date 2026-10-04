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

Checkpoint save/load improvements and final validation are recorded below when integrated.

## Important remaining work

| Priority | Work | What is missing / what can unblock it |
|---|---|---|
| Release | Run Linux x86-64/aarch64 and macOS wheel workflows | No remote or runner is configured here. Static validation cannot establish successful builds, repaired wheels, artifact layouts, or runtime coexistence. |
| Product | P-005 user validation and mutation interviews | At least 3 of 5 external users validating the role model and actual workload evidence. Engineering is already authorized by override; funding/product validation is still incomplete. |
| v1 | Connect WAL/recovery to facade commits | Operation encoding/apply target, durable-before-publish lifecycle, real replay into loaded state, log/checkpoint watermark, bounded log/backpressure, snapshot-drain retry and failure state. Do not expose durability claims until these are implemented and crash-verified together. |
| v1 | Epoch retirement and background compaction | Default EveryCommit policy remains deliberate until workload evidence justifies OLTP tiering. |
| Persistence | Compression | Zstd framing, decoder limits, compatibility/versioning and measurements; no new dependency was introduced here. |
| Persistence | End-to-end streaming load and bounded recovery memory | Direct CSR reconstruction reduces rebuilding, but per-file buffering, allocator/column validation, total budget accounting and identified side-table memory still need attention. |
| Persistence | Detect missing final log segments | The current segment format has no durable expected-tail manifest/header chain, so deletion of a suffix cannot always be detected. Earlier torn segments are rejected without a repair path. |
| Validation | LDBC SNB and remaining real-data probes | Multi-role/multi-level hypergraphs, full LiveJournal identified relations on a larger-memory host, concurrent-read scaling, SSSP/join performance and repeat measurements on a quiet machine. |
| Performance | Hypergraph slot dedup and direct sorted-COO imports | Benchmark-local slot dedup is not yet an engine path. Imports still pay per-entry write-map overhead. |
| API | Forked inherited snapshots/transactions | Database entry guards exist, but already-acquired Rust handles are not independently guarded; add real-fork process tests and settle the contract. |
| API | Scoped planner/statistics and indexes | Filter-before-expand is not mechanically enforced. Indexes remain deliberately deferred unless users need them. |
| Interchange | Parquet and richer edge-property interchange | The evaluated Arrow tree conflicts with the licence allowlist. Reevaluate dependencies or explicitly change policy; CSV/MatrixMarket remain structural and HIF skips edge attrs. |
| Data | Dataset provenance | Some benchmark source terms/provenance are unverified; inputs are preserved locally, not redistributed. |

## Validation and cleanup

Final local checks, checkpoint measurements, and branch/worktree counts will be recorded here.
Historical gate records in `V0-SCAFFOLD-STATUS.md` remain evidence of those revisions, not a
claim that every gate ran again on this consolidation. CI/runner, Linux and power-cut tests
must not be represented as executed locally.
