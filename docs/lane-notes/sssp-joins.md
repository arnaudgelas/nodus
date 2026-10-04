# Lane notes: weighted SSSP, outer joins, build-side selection (branch lane/sssp-joins)

Read-side only. No count-of-changes trigger, no matrix add/sub on a write path, no clear-and-reuse.

## 1. Weighted SSSP (closes V0-SCAFFOLD-STATUS §30 Deferred item 1)
- `nodus_algo::analytics::{edge_weights, sssp, EdgeWeights, SsspResult, WeightSide}`.
- Property columns are keyed by vertex slot (no edge columns), so the weight of edge `u -> v` is the column
  value at `v` (`WeightSide::Target`, cost of entering) or at `u` (`Source`). `I64`/`F64`, negatives allowed;
  other value types, NaN and infinity -> `QueryError::NonNumericWeight`. An edge whose weight endpoint has no
  value is dropped (`EdgeWeights::dropped_edges()`), documented.
- Kernel: private FP64 matrix, `d' = d min (d min.+ W)` (`vxm`, `MIN_PLUS_FP64`, accum `MIN`), at most `n`
  rounds, one guarded stretch per round. Round `n` still changing => `QueryError::NegativeCycle` (only cycles
  reachable from the source count). Unreachable vertices are absent from the result.
  Exact for integer-valued weights (the tests use them); non-integer floats may differ in the last bit from a
  different summation order.
- New `graphblas::Semiring::min_plus_fp64` plus `allowlist_var("GrB_MIN_PLUS_SEMIRING_FP64")` in
  `graphblas-sys/build.rs` (and the committed `bindings_generated.rs`): the only edits outside the
  algo/facade/py files.
- Facade: `Snapshot::edge_weights`, `LiveView::sssp`, one-shot `Snapshot::sssp`, `WeightSide`, `EdgeWeights`,
  `Sssp`, `Error::{InvalidWeight, NegativeCycle}`. Python: `Snapshot.sssp(relation, column, source,
  side="target")`, `nodus.NegativeCycleError` (a `NodusError`); non-numeric column -> `ValueError`.
- Tests: `crates/nodus-algo/tests/sssp.rs` (naive edge-list Bellman-Ford oracle, both sides, holes, negative
  weights with both outcomes exercised, self-loop, hand-built case), `crates/nodus/tests/sssp_joins.rs`,
  `crates/nodus-py/tests/test_sssp.py` (30 seeds vs a Python Bellman-Ford).

## 2/3. Outer joins and build side (closes §23 "What's deferred" outer forms and cost-side note)
- `join::{hash_join_with, JoinKind::{Inner,Left,Right,Full}, BuildSide, OuterRow, OuterJoinResult}`;
  `hash_join` (inner) keeps its signature and `JoinedRow`. Padded side = `None` (reads as all-`None` over
  `left_columns()`/`right_columns()`; `Row` needs a `VertexId`, so a padded `Row` was not invented).
- Output order is canonical and independent of the hashed side (documented in `join.rs`).
- Build side: smaller input, ties build right (old behaviour); `BuildSide::{Left,Right}` forces it
  (`hash_join_inner`, `hash_join_with`). When left is built, pairs are re-sorted into canonical order.
- `PlanOp::Join` is unchanged (no kind field) to avoid breaking the public IR; the plan of an outer join does
  not record its kind. Flag for orchestrator if that matters.
- Facade: `RowQuery::join(&right, left_key, right_key, JoinKind) -> JoinedRows` (additive, ~40 lines).
  Not surfaced in Python (RowQuery there is a `QuerySpec` replay; a join would need a spec step).
- Tests in `join.rs`: nested-loop oracle x 4 kinds x 3 build sides x 24 random fixtures (288 cases), plus
  hand-checked fixture; build-side-independence asserted.
