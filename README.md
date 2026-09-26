# nodus

An embedded **hypergraph engine**: a property graph plus a role-typed hypergraph, stored
as sparse matrices and queried with semiring algebra on
[SuiteSparse:GraphBLAS](https://github.com/DrTimothyAldenDavis/GraphBLAS). Rust core,
Python first.

> **Status: Phase P (prototype), not yet funded past it.** There is no engine here yet —
> see below before you go looking for one.

## Where things actually are

| Phase | What it is | Status |
|---|---|---|
| **v0 — engine** | In-memory Rust engine + Python package. A library, not a database. | **Not funded.** Conditional on Phase P's exit criteria — see `docs/PLAN.md` Part 0. Don't expect Rust code until those are met. |
| **v1 — database** | Durable, concurrent, on evidence from v0. | Design only (`docs/design/06-concurrency-v1.md`), unfunded. |

## Branches

- **`main`** — durable project knowledge: the plan, the design docs, decision records,
  licence, and the Phase P execution report. Nothing here is throwaway.
- **`phase-p-prototype`** (branched from `main`) — the actual Phase P code: the Python
  prototype (`prototype/`) and the T-015-P C harness (`harness/`). Explicitly throwaway
  per the plan's own framing; don't build on it expecting it to become v0.

## Start here

- [`docs/PLAN.md`](docs/PLAN.md) — the plan, v5. Authoritative; every design doc below is
  derived from it and non-authoritative where they'd conflict.
- [`docs/design/README.md`](docs/design/README.md) — architecture and design docs
  (start at `01-architecture-overview.md`), with a reading order for different purposes.
- [`docs/design/decision-log.md`](docs/design/decision-log.md) — every numbered decision
  (`D-01`, `D-02'`, …), one line each, with status and experiment outcomes.
- [`docs/PHASE-P-TECHNICAL-EXECUTION-REPORT.md`](docs/PHASE-P-TECHNICAL-EXECUTION-REPORT.md) —
  what Phase P actually found, including a finding that reversed itself after a wider
  benchmark sweep and a real disconfirmation of one of the plan's own default choices.
  Start here if you want to know what's actually been verified vs. assumed.

## Python quick start (v0 engine branch, `v0-engine`)

The `nodus` Python module is built from `crates/nodus-py` with maturin. There is no
published wheel. `maturin build --release --auditwheel=repair` produces a macOS arm64 wheel
with `libgraphblas` bundled; plain `maturin build` produces one that links the vendored
`libgraphblas` by build-tree rpath and only imports on the machine that built it (see
`docs/design/07-build-packaging.md` §5).

```sh
git submodule update --init --depth 1 vendor/GraphBLAS
python3.12 -m venv .venv && . .venv/bin/activate
pip install maturin numpy scipy pytest
cd crates/nodus-py && maturin develop && pytest tests
```

```python
import nodus

db = nodus.Database()                      # in-memory; Database.load(path) opens a checkpoint
with db.write() as txn:                    # commit on exit, abort on exception
    txn.declare_relation("knows")
    txn.declare_hyper_relation("meeting", ["organizer", "attendee"])
    a, b, c = txn.add_vertex(), txn.add_vertex(), txn.add_vertex()
    for v, name in ((a, "alice"), (b, "bob"), (c, "carol")):
        txn.set_label(v, "Person")
        txn.set_property(v, "name", name)
    txn.add_edge("knows", a, b)
    txn.add_edge("knows", b, c)
    m = txn.add_hyperedge("meeting", {"organizer": [a], "attendee": [b, c]})

s = db.snapshot()                          # immutable, O(1), never changes
s.neighbours_out("knows", a)               # [b]
s.members("meeting", m, "attendee")        # [b, c]
q = s.with_label("Person").filter_mask("name", nodus.eq("alice")).reach(["knows"], min_hops=1, max_hops=2)
q.vertices()                               # [b, c]
q.gather(["name"]).rows()                  # [{'vertex': b, 'name': 'bob'}, {'vertex': c, 'name': 'carol'}]
q.plan()                                   # the engine's recorded IR, one PlanOp per step
s.from_vertices([a]).comembership("meeting", "organizer", "attendee").vertices()  # [b, c]
s.hyperedges_where("meeting", "organizer", a).and_role("attendee", b).edges()      # [m]

csr = s.csr("knows")                       # CSR over engine memory
csr.indptr, csr.indices, csr.zero_copy     # read-only uint64 NumPy arrays; True under the default policy
csr.to_scipy()                             # scipy.sparse.csr_matrix (SciPy recasts indices to int32)

db.save("/tmp/nodus-ckpt")                 # D-24 checkpoint; nodus.Database.load(...) reads it back
report = nodus.import_hif(db, "crates/nodus-py/tests/fixtures/small.hif.json")
```

Ids are plain `int`s (stale after removal: `nodus.StaleIdError`). Rows/columns of the CSR
matrices are vertex slots (`s.slot_of(v)`, `s.vertex_at_slot(i)`), not ids. The Rust
facade behind this is `crates/nodus` (`cargo doc -p nodus --open`).

## Licence

Apache-2.0 (see [`LICENSE`](LICENSE)). External contributions require a signed CLA
(see [`CLA.md`](CLA.md) and [`CONTRIBUTING.md`](CONTRIBUTING.md)) — chosen so the project
can stay genuinely open source now while keeping a commercial path open later without
renegotiating with every past contributor. See
[`docs/design/07-build-packaging.md`](docs/design/07-build-packaging.md) for
the reasoning.

## Contributing

The single most valuable contribution right now, more than code, is being one of Phase P's
external users if you work with hypergraphs, network science, or knowledge graphs on real data —
that's the one thing this project cannot get from more engineering.
