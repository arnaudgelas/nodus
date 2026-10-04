# Lane notes: API follow-ups (branch lane/api-followups, base lane/sssp-joins)

## 1. Python joins
- Facade: `JoinSpec {left, right, left_key, right_key, kind}` (owned form of `RowQuery::join`) and
  `Snapshot::execute_join(&JoinSpec) -> JoinedRows`. It replays both operand `QuerySpec`s through the typed
  builder and then makes the same `RowQuery::join` call. `QueryStep` is unchanged: a join yields pairs, not a
  query, so it is a terminal spec rather than a step that could be followed by `project`/`limit`.
- Python: `Query.join(right, left_key, right_key, kind="inner")` -> `Join` with `rows()`
  (`[{"left": row|None, "right": row|None}]`, `None` = padded side), `count()`, `left_columns()`,
  `right_columns()`. `kind` in inner/left/right/full, else `ValueError`. An operand that did not `gather`, or an
  ungathered key column, raises `ValueError` (`Error::UngatheredColumn`).
- Test: `crates/nodus-py/tests/test_joins.py`, nested-loop oracle over the gathered rows, 25 random fixtures x 4
  kinds (with null keys), compared in canonical order.

## 2. Sparse column accessor
- `Column::iter_present()` (nodus-core `columns.rs` only): same `(index, value)` sequence as `iter_entries()`, but
  skips unallocated chunks and scans the validity bitmap one u64 word at a time (`trailing_zeros`).
  `iter_entries` is untouched (checkpoint/check/oracle still use it; they could switch, not done here).
- `analytics::edge_weights` now uses it.
- Equivalence test over random sparse/dense columns (I64, String, Bool; with explicit nulls; 0..140k slots).
- Measured (release, `cargo test -p nodus-core --release -- --ignored --nocapture bench_iter`): column with 400
  chunks and 1 entry per chunk: `iter_entries` 17.4 ms vs `iter_present` 0.148 ms, ~117x. Dense columns: same
  asymptotics (per-entry value construction dominates), no regression expected, not benchmarked.

## 3. Rust fork guard (S-01 leftover, section 33.9)
- `Database` records the opener pid (`std::process::id()`, no unsafe). New `Error::ForkUnsafe { owner, current }`
  (mapped to Python `ForkUnsafeError` in nodus-py's error match). Opt-out `NODUS_ALLOW_FORK` in {1,on,true,yes},
  same set as Python. Open-after-fork in the child records the child's pid, so it is unaffected.
- Fallible entry points return the error: `save`, `try_write`, `commit`, new `try_snapshot`, new `check_fork`.
  `snapshot()` and `write()` cannot return `Result` (pre-existing signatures), so they panic with the same
  message; `try_snapshot`/`try_write` are the non-panicking forms. Already-held `Snapshot`/`WriteTxn` handles are
  not guarded (a pre-fork snapshot used in a child is not caught; Python has the same per-call-site coverage).
- Tests: `database::fork_guard_tests`. A real fork needs libc/unsafe, so the pid source is injectable (a
  `pid_source: fn() -> u32` field, replaced in-test) and the pure `fork_check(owner, current, allow)` is tested
  for the env truthy set. No real-fork test exists. Not tested: the env opt-out at Database level (setting env
  is unsafe in edition 2024 / racy); only the pure function covers it.

### Snippet for docs/api-guide.md (lane/docs-notice)
> **Fork safety.** SuiteSparse:GraphBLAS is not fork-safe, so a `Database` refuses to be used in a process other
> than the one that opened it. `save`, `try_write`, `commit`, `try_snapshot` and `check_fork` return
> `Error::ForkUnsafe { owner, current }`; `write` and `snapshot` (which have no `Result`) panic with the same
> message. Opening a database in the child after `fork()` is fine. Set `NODUS_ALLOW_FORK=1` to disable the check
> (unsupported). Prefer spawning workers and opening the database in each.
>
> **Joins from Python.** `q.join(other, left_key, right_key, kind="inner")` (kind: inner/left/right/full) on two
> gathered queries returns a `Join`; `.rows()` is `[{"left": row|None, "right": row|None}]`.
