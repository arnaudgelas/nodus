# Deferred compaction: why p99 was 24-54 ms and what changed

Release build, Apple M-series, 1M-edge / 100k-vertex relation, 400 single-edge commits, other lanes
running (load average 3-5; treat as indicative, not a quiet-machine run). Raw output:
`before-deferred-run{1,2,3}.txt` (main at 641fff0, same harness minus the new
`fg-merge-commits` column) and `after-deferred-run{1,2,3}.txt`.

## Diagnosis (measured, not guessed)

Instrumenting per-commit `CommitStats` showed the p99 was not "compactor contention":

1. **Backpressure rewrote the whole relation on the commit path.** `Deferred(8)` merged the
   *entire* level list (`0..len`, including the 1M-entry base) when a commit pushed a list past
   8 levels. At ~200 us per commit that happens every 8th commit: 50 of 400 commits paid a
   ~25 ms full merge (`fg-merge-commits` 50, 50 x 25 ms = the 1.25 s total). The compactor never
   got ahead because one full merge (25 ms) is ~125 commits' worth of levels.
2. **Staleness came from the foreground racing the compactor over the same inputs.** The
   compactor plans a full merge of `[x1..x8, base]`; any backpressure merge that consumed one of
   those levels made the whole plan stale (35-40 of ~70 merges). A second loss: the compactor's
   compare-and-swap could land inside a commit's read-to-swap window, and the commit's
   unconditional swap then silently discarded the compaction ("applied" but gone).
3. **A hidden fixed cost.** Even a merge of ~10 entries cost 1.5-4 ms because `merge_levels`
   did k cursor setups for each of the 100k rows. This set the ~4 ms p99 floor of every tiered
   configuration (including foreground `tiered:4:4`).

## Changes (all opt-in paths; `EveryCommit`/`Immediate` defaults untouched)

- `Deferred` backpressure merges the two newest levels plus any following level that is at most
  2x the run so far, repeating until the list is back at `max_levels`; a dominant base is left to
  the compactor (full merge only if nothing else restores the bound).
- **Merge-input pinning:** a compaction pins every level of its plan (`Level::is_pinned`, a
  counter) and `Deferred` backpressure never touches the pinned tail while it is pinned.
- **Commit gate:** a commit holds a mutex from reading the snapshot to swapping its result in;
  compaction takes it to read-and-pin its base and around each apply-and-swap (commits yield
  to a waiting compactor, since std mutexes are unfair). No compaction can be lost and no
  commit can be mid-flight when inputs are pinned. Only core `Database` is gated; the facade's
  `compact_pass` call still pins but has no gate (see remaining).
- **Wake-on-commit:** `Database::spawn_compactor_on_commit`; a `Deferred` commit that leaves a
  list longer than `max_levels / 2` wakes the compactor (a level count, not a change count).
- `merge_levels` skips rows no input mentions (`RowSource::next_present_row`) instead of paying
  per-row cursor setup: O(nnz + k * nrows) scan in a tight loop. Differential tests against the
  newest-wins oracle, including sparse levels and mixed Rust/arena inputs.

## Results (3 runs each; p99 in microseconds)

| configuration | before p99 | before stale / applied | after p99 | after stale / applied |
|---|---|---|---|---|
| every-commit (default) | 8.0-8.2k | - | 8.2-8.8k (unchanged) | - |
| tiered:4:4 (foreground) | 4.3-4.4k | - | 0.86-0.98k | - |
| deferred:8 + bg full | 24.1-25.4k | 35-40 / 25-31 | 0.6-0.8k | 0 / 7-10 |
| deferred:8 + bg tiered:4:2 | 23.1-24.8k | 0 / 87-101 | 0.7-0.9k | 0 / 46-66 |
| deferred:8, 50 ms timer, bg full | n/a | n/a | 0.78-0.93k | 0 / 1-2 |
| deferred:8, 50 ms + wake-on-commit | n/a | n/a | 0.63-0.69k | 0 / 9-10 |

p50 is unchanged at ~0.21-0.35 ms for Deferred. Intermediate attribution from this session
(each step measured alone on the then-current tree): pinning + gate alone removed staleness
(35-40 -> 0) and bounded merges; the dominant-base rule took p99 24 ms -> ~4 ms; the empty-row
skip took ~4 ms -> ~0.7 ms (and foreground tiered 4.3 ms -> 0.9 ms). One-hop read cost at the
final level counts is 270-450 ns (5-8 levels) versus ~100 ns at 1 level, as before.

Not claimed: a quiet-machine number, a multi-relation or hyper/identified workload, or any
change to the default policy. Deferred still keeps up to `max_levels` levels, so read cost sits
between EveryCommit and foreground tiering.
