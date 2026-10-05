# Repository status — 2026-10-04

The swarm consolidated the documentation lineage and all engine/follow-up lanes into `main`.
This is an embedded engine with checkpoint save/load and, via `Database::open`, an opt-in
write-ahead log wired into the facade's commit path (see "Durable facade" below for exactly
what is and is not demonstrated). `Database::open_in_memory`/`load`/`save` are unchanged.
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

Checkpoint load now streams end to end (lane note `lane-notes/streaming-load.md`, raw runs in
`measurements/streaming-load/`). Every file is read through a fixed 64 KiB window with an
incremental CRC32C verified before any result is returned (a corrupt file still reports
`ChecksumMismatch`); BOOL matrices are decoded straight into GraphBLAS-allocated `Ap`/`Ai`
arrays and adopted without a copy; identified relations stream into their side tables and derive
the representative level from them, skipping the mutable matrix and the two write-set copies;
generations validate with a bitmap instead of a hash set; and the final `Snapshot::check()` no
longer materializes every arena pair or copies both side-table directions. A running
`LoadBudget` bounds the total (not just each file) against the existing `MemoryLimit`. Release
runs at 1M entries / 100k vertices, fresh process, same files: structural transient Rust heap
18,498,223 -> 566,287 B, hyper 19,301,749 -> 1,466,319 B, identified 537.9 MB -> 178.6 MB; peak RSS
39.7 -> 13.2 MB (structural). Checkpoint v2 bytes are unchanged. Timings in those runs were taken
under load average ~20 from other lanes; a quiet earlier pair read structural 17.7 -> 11.7 ms and
identified 1,945 -> 959 ms, but only heap numbers are claimed as stable.

`WriteTxn::add_edges_batch` and `add_hyperedges_batch` now import directly: a sorted,
deduplicated COO batch becomes one immutable level (dense `Ap`/`Ai` filled in place in GraphBLAS
memory) instead of per-entry `BTreeMap`/`BTreeSet` insertions, for an empty relation or a batch of
at least 4,096 into a relation without pending writes; other cases keep the per-entry path.
Hypergraph frontier operators (`hyper_expand`, frontier co-membership, `HyperEdgeQuery::members`)
dedup on raw slots (sort + dedup, ids minted once) rather than `HashSet<EdgeId>`/`HashSet<VertexId>`.
1M-edge structural import fill 231-356 ms -> 20 ms; 200k-hyperedge batch 255-271 -> 23 ms; frontier
k=1/16/256 per call 3.1/46/803 us -> 2.5/36/556 us, with identical result checksums (loaded machine;
`measurements/streaming-load/import-*.jsonl`).

Checkpoint save/load and garbage collection now use cross-process file locks. Metadata
preflight rejects unsafe names and filename collisions; files are created without truncating
existing data. Load rejects inode aliases and symlink traversal, including the snapshot root.
Concurrency, crash sweeps and malformed metadata fixtures cover these protections.

Independent review also fixed empty-state recovery dropping transaction zero; checkpoint
watermark zero still correctly skips transaction zero. Inherited WriteTxn mutation/schema,
commit, abort/drop now refuse use before accessing inherited locks; child-only refusal leaks
the inherited working state/Inner rather than destroying GraphBLAS objects in the child.
The opt-out is tested in isolation; real-fork tests cover Database and WriteTxn, and acquired Snapshots are documented unguarded/unsupported across fork.

## Important remaining work

| Priority | Work | What is missing / what can unblock it |
|---|---|---|
| Release | Run Linux x86-64/aarch64 and macOS wheel workflows | No remote or runner is configured here. Static validation cannot establish successful builds, repaired wheels, artifact layouts, or runtime coexistence. |
| Product | P-005 user validation and mutation interviews | At least 3 of 5 external users validating the role model and actual workload evidence. Engineering is already authorized by override; funding/product validation is still incomplete. |
| v1 | Durable facade: remaining gaps | The default `checkpoint()` and the log-bound checkpoint still run synchronously on the writer slot. `checkpoint_concurrent()` / `spawn_checkpoint()` do not block writers, but the design's per-segment watermark is not built: the log is discarded only if no commit landed during the save (else kept whole, replay skips covered IDs), because dropping just the covered prefix needs the log to accept missing leading segments (a log-format change owned by another lane). Group commit is opt-in (`DurableOptions::group_commit`) and unproven under a failing flush (a flush error is not fault-injected). Crash evidence is simulated (log-step injection in `nodus-store`, torn-tail/bit-flip/torn-group sweeps, checkpoint-phase crash copies and publish failpoints in `nodus`), plus real `SIGKILL` of a child process (`crates/nodus/tests/kill_process.rs`); never a power cut. Replay is batched but `Snapshot::epoch` is not preserved (epochs restart at load and count replay batches; preserving them would need the epoch in the log or checkpoint). Read-only open does not follow a later writer, and the checkpoint store's own open still garbage-collects orphan snapshot directories. Replay uses the default `SlotReusePolicy` and compaction policy regardless of what the original run used (not persisted). Python bindings expose `open`/`checkpoint` (not the concurrent checkpoint, group commit or read-only open). |
| v1 | Epoch retirement and background compaction (opt-in built; default unchanged) | Built as opt-in only: `CompactionPolicy::Deferred`, `Database::compact*`, background `Compactor`, `SlotReusePolicy::EpochRetired` plus a reader-pinning snapshot ledger, in core and the facade; oracle-differential tests cover pinned readers, stale plans and a concurrent compactor. Default stays EveryCommit/Immediate until workload evidence justifies OLTP tiering. Measured on this tree (release, Apple M-series, 1M-edge relation, 400 single-edge commits; `docs/measurements/maintenance/`): EveryCommit p50 7.3 ms; foreground tiered:4:4 p50 0.21 ms / p99 4.1 ms at 5 levels (1-hop read 99 -> 360 ns); Deferred(8)+background compactor p50 0.21 ms and, as first built, p99 24-54 ms (diagnosed: backpressure rewrote the 1M-entry base on every 8th commit and raced the compactor over the same inputs, 37-42 of ~63 merges stale). A later pass (`measurements/maintenance/deferred-compaction-lane.md`) made backpressure leave a dominant base to the compactor, pinned compaction inputs, gated commit vs compaction swap, added `spawn_compactor_on_commit`, and skipped empty rows in `merge_levels`: Deferred p99 0.6-0.8 ms with 0 stale merges, foreground tiered p99 4.3 -> 0.9 ms (loaded machine, indicative); epoch retirement cost 1.1x slots with no reader pinned and 6x (60,000 vs 10,000) with one reader pinned across 50 churn rounds. One quiet-machine repeat varied p99 by 2x; treat as indicative. Remaining: checkpoint save drops slots pending retirement (they become dead-forever; checkpoint lane), the facade (`nodus::Database`) compaction pins inputs but has no commit gate and no wake-on-commit, no multi-process or WAL interaction, Python binding exposes only the `deferred` policy name. |
| Persistence | Compression | Zstd framing, decoder limits, compatibility/versioning and measurements; no new dependency was introduced here. |
| Persistence | End-to-end streaming load and bounded recovery memory | Done for BOOL matrices, identified relations, columns and generations (see the streaming-load paragraph above). Remaining: the catalog is still one buffered file; identified side tables are still nested `BTreeMap`/`Vec` structures (about 179 B/edge); column and identified budget charges are documented estimates; zstd and dense-`Ap`-on-disk are unchanged. Linux and quiet-machine timing repeats are not run. |
| Persistence | Detect missing final log segments | Built: a versioned, CRC'd `TAIL` manifest (`nodus-store/src/tail.rs`) records the last durably created segment index and the last sealed commit ID; it is published (tmp + fsync + rename + dir fsync) after a segment is created and before any record lands in it. `open`/`replay` reject a missing suffix with `InvalidData` ("log tail truncated"). Segment format unchanged; manifest-less (legacy) logs are accepted and upgraded by `open`. Tested by crash injection at every step of rollover/group/reset, suffix-deletion sweeps and manifest bit-flip/truncation/version tests. Remaining: deleting `TAIL` itself, or a log that never rolled (single segment, no manifest), is undetectable; a duplicated data-only uncommitted tail is still indistinguishable from an ordinary one; earlier torn segments are still rejected without a repair path. |
| Validation | LDBC SNB and remaining real-data probes | Multi-role/multi-level hypergraphs, full LiveJournal identified relations on a larger-memory host, concurrent-read scaling, SSSP/join performance and repeat measurements on a quiet machine. |
| API | Forked inherited snapshots | Done: real `fork(2)` tests (`crates/nodus/tests/fork_process.rs`, Unix) cover Database and inherited WriteTxn refusal. Already-acquired `Snapshot`s are deliberately unguarded (no owner pid; ~80 mostly infallible methods plus derived views) and documented as unsupported across a fork; the test pins current behaviour only. |
| Performance | Hypergraph slot dedup and direct sorted-COO imports | Both are engine paths now (see the paragraph above). Remaining: identified-relation and incremental (small-batch) imports still use the per-entry write-set; role AND/OR still use `HashSet<EdgeId>`; `levels_col` transpose building still dominates frontier time on hubs. |
| API | Scoped planner/statistics and indexes | Filter-before-expand is not mechanically enforced. Indexes remain deliberately deferred unless users need them. |
| Interchange | Parquet and richer edge-property interchange | The evaluated Arrow tree conflicts with the licence allowlist. Reevaluate dependencies or explicitly change policy; CSV/MatrixMarket remain structural and HIF skips edge attrs. |
| Data | Dataset provenance | Some benchmark source terms/provenance are unverified; inputs are preserved locally, not redistributed. |

## Durable facade (v1 WAL, this lane)

`Database::open(path)` / `open_with(path, DurableOptions)` load the latest checkpoint, replay
every committed log transaction above the checkpoint watermark into the loaded state, and
install the log. Implemented and tested:

- **Operation encoding / apply target** (`crates/nodus/src/wal.rs`): one `Data` record per
  committed transaction holding the ordered facade mutations; replay re-executes them through
  the ordinary `WriteTxn` methods. Id-minting ops carry the id they minted and replay fails
  with `Error::Recovery` if it mints a different one. Decoding is bounds-checked (truncation
  and bit-flip sweeps, no panics). A transaction in which an engine fault (`Error::Internal`)
  hit a mutating call is refused on a durable database rather than logged inexactly.
- **Durable-before-publish**: the record is appended and flushed before the new snapshot is
  swapped in. A log append failure leaves the previous snapshot published and puts the
  database in `NeedsReopen`.
- **Snapshot-drain retry and failure state**: if building the snapshot fails after the commit
  is durable, the apply is retried once from the base snapshot after waiting (bounded by
  `DurableOptions::drain_wait`) for readers of the current snapshot; a second failure gives
  `Error::NeedsReopen` (reads continue on the last snapshot, writes refused, reopen replays).
- **Watermark**: checkpoints record the last committed transaction ID; replay skips IDs at or
  below it. A crash between the checkpoint's `MANIFEST` publish and the log reset replays
  nothing twice (test).
- **Bounded log / backpressure**: a commit that would push the log past
  `max(min_log_bound_bytes, log_bound_percent of the checkpoint size)` first checkpoints and
  discards the log (`Log::reset`, segments removed newest-first with a directory fsync each,
  crash-tested at every step); that writer waits. A single transaction larger than the bound is
  still accepted.
- Guards: one opener per directory (lock file); `load` refuses a directory holding a log;
  `save` to a log directory other than the open database's own is refused; a CRC-valid record
  with a garbage body is `Error::Recovery`.
- Tests against `nodus-oracle`'s model and generator: clean reopen after random commits,
  checkpoint-plus-log recovery, torn final commit cut at every byte and flipped at sampled
  bits (state is exactly pre- or post-commit), publish failpoints, bound/backpressure.

- **Real process kill** (`crates/nodus/tests/kill_process.rs`, Unix): a child process (this test
  binary re-executed) runs seeded oracle transactions against a durable directory with a tiny
  log bound (frequent automatic checkpoints) plus explicit checkpoints, reporting `@B n` (about
  to commit) and `@C n` (acknowledged) over a pipe. The parent `SIGKILL`s it at a randomised
  point (random delay, inside a commit's fsync window, or inside an explicit checkpoint),
  reopens and requires: recovery succeeds; the state equals the oracle after exactly `k`
  commits with `acked <= k <= started` (no acknowledged commit lost, no partial commit); read
  API, vertex/edge counts match; a second reopen is identical; further commits and checkpoints
  on the recovered database match the oracle and survive another reopen. Default run: 8 seeds
  (~20 s debug). Long run: `cargo test -p nodus --release --test kill_process -- --ignored
  --nocapture long_kill_campaign` (`NODUS_KILL_SEEDS`, `NODUS_KILL_START`). Recorded result on
  macOS (release, 2026-10): 300 seeds, all killed by SIGKILL (142 while an explicit checkpoint
  was in progress), 0 failures; the single in-flight commit was recovered present in 12 and
  absent in 145 of the runs where one was in flight. No engine bug was found.
  What it does not prove: `SIGKILL` leaves the OS page cache intact, so it cannot detect a
  missing `fsync`/`F_FULLFSYNC` or a lying disk; kill timing is randomised but not
  reproducible from the seed (the seed fixes the workload and kill plan, not the schedule);
  single process, single writer.

Still not demonstrated: power loss (un-synced data actually lost or reordered), a disk that
lies about flush, and crash coverage for the Python bindings. (Missing-final-segment deletion is now detected by the log `TAIL` manifest.)

Added in the hardening lane (all tested in `durable_tests.rs` / `tests/fork_process.rs`):

- **Read-only open** (`Database::open_read_only`, `DurableOptions::read_only`): checkpoint load plus
  in-memory replay of the committed log tail; the log is neither truncated, appended nor reset
  (byte-identical files after open, torn tail ignored in memory), writes/checkpoints return
  `Error::ReadOnly`, a shared directory lock excludes a read-write opener.
- **Batched replay**: up to 256 transactions (or 16 MiB of log bodies) per publish; final state
  equals per-transaction replay (oracle), `Snapshot::epoch` is not preserved.
- **Group commit** (`DurableOptions::group_commit`, off by default): a committer enqueues its built
  snapshot, releases the writer slot, and a leader writes every queued record with one write and
  one fsync (`Log::append_group`); readers see only durable states and `commit` returns after
  the flush and publish. Tests: gated deterministic batching, torn-group sweep at every byte (a
  growing prefix of whole transactions), 8-thread stress with reopen, oracle runs with
  checkpoints and the log bound.
- **Concurrent checkpoint** (`checkpoint_concurrent`, `spawn_checkpoint`): the save runs with no
  writer slot and no log lock. Tests park the checkpoint mid-flight, prove writers proceed, and
  recover byte copies taken before the save, after the save, and after finishing, against the
  oracle; racing checkpoint threads against committing threads (plain and group) lose nothing.
- **Fork**: an inherited durable handle (and an inherited open transaction) refuses every
  log/checkpoint path in a real forked child, cannot reopen the directory, and leaves the log
  untouched (plain and group commit).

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
