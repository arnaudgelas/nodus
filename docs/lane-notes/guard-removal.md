# Lane note: database-wide guard removal (branch `lane/guard-removal`, base f20a980)

Applied the §36.5 / §32.4 patch. Commit a5d0c28.

## Changed
- `Arc<RwLock<()>>` removed from `Snapshot`, `WorkingSnapshot`, and the four published/working
  relation types (structural, identified, hyper; published + working). `Snapshot::guard()` deleted.
- The lock parameter is removed from the `nodus-core` APIs that threaded it: `Level::transposed`,
  `levels_col`, `levels_col_mxv`, `WorkingLevels::{publish,col}`, relation `new_empty`/`from_relation`,
  `CsrView::columns`, `Expander::structural`. All callers (nodus-algo, nodus-bench, tests) updated.
- `LiveView::with_guard` kept as a plain `f()` call so nodus-algo compiles unchanged.
- `CommitStats::guarded/unguarded` renamed `container_load/rust_build`; the `assert_guarded_is_a_minority`
  helper is now `assert_container_load_is_a_minority` (same ratio, same 5 ms noise floor; nothing weakened).
  Timing tests renamed `..._container_load_fraction_...`.
- Doc comments that called the lock a GraphBLAS necessity corrected (level.rs, relation.rs,
  hyper_relation.rs, snapshot.rs, check.rs, nodus-algo live_view/comembership/topology/frontier/analytics/
  expand_rows, graphblas container.rs T-034 notes, docs/unsafe-audit.md Send note and C5 status).

## Not changed
- `crates/graphblas/tests/openmp_hazard.rs` still has its own local `RwLock` in the `*_guarded` probe;
  that probe is a self-contained control, not the engine lock. ci scripts untouched (they pick it up
  by grep).
- docs/V0-SCAFFOLD-STATUS.md and decision-log.md not edited (orchestrator).

## Timing (commit latency, debug profile, loaded machine, load avg 27-50), before = f20a980, after = a5d0c28
tiered single-edge ADD (no merge) total: before 1.19-1.32 ms, after 1.21-1.39 ms (container load ~0.59-0.61 ms both).
single-edge ADD @ nnz=1e5: before 9.8-10.2 ms, after 9.7-10.1 ms (best runs). No measurable change, as predicted.
