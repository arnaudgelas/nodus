# P-002 / P-003 report

Scope: `docs/design/08-phase-p.md` P-002 (data model prototype) and P-003 (operators).
Everything below was actually run in this environment (venv at
`/Users/arnaud/dev/nodus/.venv`, python-graphblas 2025.2.0, suitesparse-graphblas
9.4.5.0) on 2026-09-20. No numbers are estimated or assumed.

## What was built

`prototype/nodus_proto/` (real importable package):

- `identity.py` — `pack_id`/`unpack_id` (`gen:u24 << 40 | slot:u40`, D-05 exactly) and
  `SlotAllocator` (plain list + free-list, immediate slot reuse, generation bump on
  free, stale-id rejection via `KeyError`).
- `catalog.py` — label / relation-type / hyperedge-type registration with the
  types-x-roles cap (default 1024, `CatalogCapError` on overflow — tested).
- `model.py` — `Database`: vertices (`SlotAllocator` + `alive` BOOL vector), labels
  (BOOL vectors), one shared EdgeId space for binary edges *and* hyperedges (D-12),
  `RelationType` holding all three binary-edge representations side by side
  (`Structural` BOOL adjacency, `Identified` UINT64 adjacency with tag-bit-63
  multi-edge sentinel + `(s,t)`/`(t,s)` side tables, and 2-role incidence
  `H_{R,src}`/`H_{R,dst}`), and `HyperedgeType` (`role -> H_{T,r}` BOOL incidence,
  shared column space per type).
- `operators.py` — `incident`, `members`, `hyper_expand`, `role_intersection`,
  `role_union`, `expand` (binary-relation vxm, with `reverse=` for the transpose),
  `label_scan`, `hyperdegree`, `predicate_mask`, `co_members_frontier`,
  `co_members_matrix` (+ `comembership_matrix_cost_estimate`, `ComembershipRefused`,
  `DEFAULT_COMEMBER_BUDGET = 10**8`).
- `reach.py` — `reach(db, seeds, relations, min_len, max_len)`: bounded (masked-OR
  `vxm` iterated `max_len` times) and unbounded (`max_len=None`, visited-mask closure)
  per D-29'', WALK semantics, deduplicated endpoints.
- `gather.py` — `gather_vertices`/`gather_edges`: sparse vector -> id -> `pandas.DataFrame`.
- `gb_init.py` — single `graphblas.init("suitesparse")` call site.

`prototype/data/synth.py` — seeded (seed `1234`) synthetic dataset: 220 `Person` +
12 `Company` vertices, ~700+ `Knows` edges (with deliberate multi-edges), ~180-260
`WorksAt` edges, 90 `Sale` hyperedges (buyer/seller/item roles) — built simultaneously
on a real `Database` and on a plain dict-of-sets `Oracle` dataclass from the exact same
random draws, so every test checks nodus_proto against ground truth it did not itself
produce.

`prototype/tests/` — 32 pytest tests across `test_identity.py`, `test_model.py`,
`test_operators.py`, `test_reach.py`. 18 of them are golden queries checked against the
oracle (role intersection; label scan + reverse expand; plain expand x2; incident/members
round-trip; hyper_expand; hyperdegree; co-membership frontier; co-membership matrix
form spot-check; co-membership guard triggering refusal on a synthetic 20,000-vertex
hyperedge; co-membership guard bypass with a mask; predicate mask; gather x2; Reach
bounded 1/2/3-hop, min_len exclusion, relation union, unbounded closure, min_len=0,
multi-seed).

## Test results (real, pasted)

Command:

```
cd /Users/arnaud/dev/nodus/prototype
source /Users/arnaud/dev/nodus/.venv/bin/activate
python -m pytest -v
```

Output:

```
============================= test session starts ==============================
platform darwin -- Python 3.12.14, pytest-9.1.1, pluggy-1.6.0 -- /Users/arnaud/dev/nodus/.venv/bin/python
cachedir: .pytest_cache
rootdir: /Users/arnaud/dev/nodus/prototype
collecting ... collected 32 items

tests/test_identity.py::test_pack_unpack_roundtrip PASSED                [  3%]
tests/test_identity.py::test_slot_reuse_bumps_generation PASSED          [  6%]
tests/test_identity.py::test_stale_id_rejected PASSED                    [  9%]
tests/test_identity.py::test_len_tracks_live_slots PASSED                [ 12%]
tests/test_model.py::test_labels_and_alive PASSED                        [ 15%]
tests/test_model.py::test_structural_collapses_multi_edges PASSED        [ 18%]
tests/test_model.py::test_identified_side_table_on_multi_edge PASSED     [ 21%]
tests/test_model.py::test_identified_single_edge_no_tag PASSED           [ 25%]
tests/test_model.py::test_incidence2_matches_edge_count PASSED           [ 28%]
tests/test_model.py::test_hyperedge_shared_column_across_roles PASSED    [ 31%]
tests/test_model.py::test_catalog_type_role_cap PASSED                   [ 34%]
tests/test_operators.py::test_expand_matches_oracle_knows PASSED         [ 37%]
tests/test_operators.py::test_label_scan_then_expand_golden_query PASSED [ 40%]
tests/test_operators.py::test_expand_matches_oracle_worksat PASSED       [ 43%]
tests/test_operators.py::test_role_intersection_golden_query PASSED      [ 46%]
tests/test_operators.py::test_incident_and_members_roundtrip PASSED      [ 50%]
tests/test_operators.py::test_hyper_expand_buyer_to_item PASSED          [ 53%]
tests/test_operators.py::test_hyperdegree_matches_oracle PASSED          [ 56%]
tests/test_operators.py::test_comembership_frontier_matches_oracle PASSED [ 59%]
tests/test_operators.py::test_comembership_matrix_form_matches_frontier_when_allowed PASSED [ 62%]
tests/test_operators.py::test_comembership_guard_triggers_on_huge_hyperedge PASSED [ 65%]
tests/test_operators.py::test_comembership_guard_bypassed_with_mask PASSED [ 68%]
tests/test_operators.py::test_predicate_mask PASSED                      [ 71%]
tests/test_operators.py::test_gather_vertices_to_dataframe PASSED        [ 75%]
tests/test_operators.py::test_gather_edges_to_dataframe PASSED           [ 78%]
tests/test_reach.py::test_reach_bounded_one_hop_matches_expand PASSED    [ 81%]
tests/test_reach.py::test_reach_bounded_multi_hop_matches_oracle PASSED  [ 84%]
tests/test_reach.py::test_reach_min_len_excludes_short_walks PASSED      [ 87%]
tests/test_reach.py::test_reach_union_of_relations PASSED                [ 90%]
tests/test_reach.py::test_reach_unbounded_matches_oracle_closure PASSED  [ 93%]
tests/test_reach.py::test_reach_min_len_zero_includes_seed PASSED        [ 96%]
tests/test_reach.py::test_reach_multiple_seeds PASSED                    [100%]

============================== 32 passed in 0.69s ==============================
```

All 32 tests pass. Nothing was skipped, xfailed, or left red.

## Deviation from PLAN.md (recorded as instructed)

`python-graphblas` 2025.2.0 pins `suitesparse-graphblas<10,>=7.4.0.0` and hard-fails to
install/run against SuiteSparse:GraphBLAS 10.x. This environment's backend is
`suitesparse-graphblas 9.4.5.0` (SuiteSparse:GraphBLAS 9.4.5), confirmed by:

```
>>> import graphblas as gb; print(gb.__version__)
2025.2.0
>>> import suitesparse_graphblas as ssgb; print(ssgb.__version__)
9.4.5.0
```

This is **not 10.5.1** as `docs/PLAN.md` §0's Facts table assumes for the Python
prototype stack. Every number this prototype could produce (it doesn't itself
benchmark — that's P-004 — but every number a P-004 harness built on `nodus_proto`
would produce) is against 9.4.5, not 10.5.1. Part 0's stack description should be read
with that substitution until a 10.x-compatible `python-graphblas` release exists, or
until the separate C harness (T-015-P, `harness/t015p/`, a different agent's work,
using SuiteSparse directly rather than through python-graphblas) supplies 10.x numbers
independently.

Also confirmed directly (not merely repeating the assignment brief): `Matrix.ss`
exposes `import_hypercsr`/`pack_hypercsr`/`export`/`config` (with `sparsity_control`
and `hyper_switch` keys, both settable and readable on real objects) but there is no
`GxB_IS_READONLY` / container-load-as-read-only equivalent anywhere in `Matrix.ss`'s
public surface, in this or any python-graphblas version — D-33'' is out of reach for
this language binding entirely, correctly left to the C harness.

## Other technical surprises actually hit

1. **UINT64 overflow on values >= 2^63.** `EDGE_TAG_BIT = 1 << 63` (needed by the
   plan's own `Identified` design, D-06) could not be assigned as a plain Python
   `int` into a `UINT64` matrix element: `OverflowError: int too big to convert`,
   reproduced with a minimal 5x5 matrix, not just inside `model.py`. Fixed by wrapping
   every UINT64 write in `numpy.uint64(...)` (`model._u64`); confirmed this also works
   via `Matrix.build`. This is a real python-graphblas rough edge, not a design
   mistake — worth flagging for whoever eventually re-implements `Identified` in Rust
   only if they reach for a Python-side reference implementation first.
2. **Reading a UINT64 matrix element back gives a numpy scalar**, and bitwise-AND
   between a `numpy.uint64` and a Python `int` >= 2^63 also needs care (this
   prototype casts to `int(...)` before any bitwise test against `EDGE_TAG_BIT`).
3. **Fixed 2^31-1 hypersparse dimension (D-10 candidate A) is cheap in
   python-graphblas**, measured directly: creating a `(2**31-1) x (2**31-1)` BOOL
   hypersparse matrix and writing two entries took ~0.04 s wall clock and the matrix
   immediately reports `sparsity_status == 'hypersparse'`. This is only a spot check
   (not the real S-02 experiment, which is out of this task's scope), but it is a
   real number, not an assumption, and it supports the plan's rationale for
   preferring candidate A.
4. `gb.init("suitesparse")` is a documented no-op on a second call in this version —
   confirmed directly rather than assumed, which simplified `gb_init.py`.
5. `Matrix.reduce_columnwise`/`reduce_rowwise` with `monoid.plus` refuse a BOOL
   matrix outright (`KeyError: plus does not work with BOOL`); every degree/cost
   computation in `operators.py` (`_col_degree`, `hyperdegree`,
   `comembership_matrix_cost_estimate`) first casts the incidence matrix to INT64
   via `.apply(unary.one[INT64])`.

None of these blocked P-002/P-003; all are documented as workarounds in code comments
and in `prototype/README.md`.

## Constraints honored

- Only `prototype/` (created), plus this report and `prototype/README.md`, were
  touched. `docs/PLAN.md` and `docs/design/*.md` were read, not edited.
- S-02/S-03/S-05/S-04-lite benchmarking was not attempted; `nodus_proto` exposes what
  that follow-on work needs (both binary-edge representations built side by side,
  every matrix's `.ss.config` reachable, structural/incidence objects directly
  importable).
- Nothing was committed to git; the working tree is left as-is (untracked files under
  `prototype/`).
