# Lane: D-23 log crash injection and fuzzing

Branch `lane/log-crash` (from `lane/durability`). Scope: `crates/nodus-store`, `docs/design/05-persistence.md` (new s3a), `docs/format.md` (one paragraph in s12).

## Built
- `src/log_io.rs`: injectable seam for the log's I/O (mkdir, create, append, fsync, truncate, dir fsync); cfg(test) fault layer separate from `ckpt_io` (tracks durable length per file, unsynced creations, unsynced truncations).
- `Log::append_group` (group commit), torn-tail truncation in `Log::open`, poisoned handle, segment dir fsync.
- `src/log_crash_tests.rs`: crash matrices, trace shapes, replay-crash tests, regressions.
- `tests/log_fuzz.rs`: mutation harness.

## Bugs found and fixed (each has a regression test)
1. `Log::open` did not truncate a torn tail: appends after a crash landed behind the torn bytes and replay stopped before them (committed data lost). `regression_append_after_torn_tail_is_not_lost`, `crash_at_every_step_torn_tail_*`.
2. New segment's directory entry never fsynced: power loss could drop a segment with fsynced records. `crash_at_every_step_fresh_log_append` (power=Lost); verified to fail with the dir fsync removed.
3. Failed append left the handle usable: later appends landed behind a partial record. `regression_failed_append_poisons_the_handle`.
4. Failed rollover advanced `current_index` anyway (skipped an index). `regression_failed_roll_does_not_skip_a_segment_index`.
5. `TornSegment::valid_records_in_segment` was cumulative across segments, not per segment. `regression_valid_records_in_segment_is_per_segment`.

## Behaviour change
`RecoveryPlan::torn_segment` is None when the log came through `Log::open` (it already truncated). One existing recovery test was adjusted to damage the log after open.

## Open
- A missing final segment remains undetectable without a durable segment manifest; there is no segment pruning protocol.
- Logical corruption is now rejected: gaps in segment filenames, repeated/decreasing committed IDs, invalid Begin ordering (with restart of the latest uncommitted transaction preserved), and orphan Data/Commit. Interleaving and ID gaps remain supported. Group mutation fuzz now explicitly requires duplicate, reordered and missing leading/interior group segments to fail. Writer validation rejects invalid input before writing.
- Torn earlier segment makes `open` fail (no repair path).
- Simulated crashes only; the crash matrices take ~40 s in debug on a loaded box (real F_FULLFSYNC per step).
