# nodus

An embedded **hypergraph engine**: a property graph plus a role-typed hypergraph, stored
as sparse matrices and queried with semiring algebra on
[SuiteSparse:GraphBLAS](https://github.com/DrTimothyAldenDavis/GraphBLAS). Rust core,
Python first.

> The facade implements durable open/replay, group commit, concurrent checkpoints, and maintenance
> APIs. These capabilities are implemented but do not yet constitute a supported durable-release
> claim. See the current support contract in [`docs/PREVIEW-SCOPE.md`](docs/PREVIEW-SCOPE.md) and
> the backlog in [`docs/EXECUTION-PLAN.md`](docs/EXECUTION-PLAN.md).

## Where things actually are

| Phase | What it is | Status |
|---|---|---|
| **v0 — engine** | In-memory Rust engine + Python package. | **Built.** Immutable-level storage, query executors, analytics, joins, checkpoint v2, facade, GQL, and Python bindings. Release-runner validation and some planned capabilities remain open. |
| **v1 — durable mode** | WAL-backed recovery, snapshots, group commit, concurrent checkpoints, and maintenance. | **Implemented, qualification incomplete.** Recovery and concurrency combinations still need the evidence listed under EP-12–EP-19 in `docs/EXECUTION-PLAN.md`; do not read implementation as a supported durable-preview guarantee. |

## Branches

- **`main`** — integrated Rust engine, Python bindings, permanent design records and measurements.
  The repository was consolidated from the engine and follow-up lanes on 2026-10-04.
- **`phase-p-prototype`** — the deliberately throwaway Python prototype and C harness.
  Its experimental findings are retained in the design records; its code is not an engine dependency.
- **`archive/reader-gates`** and **`archive/checkpoint-audit`** tags preserve the detached verification
  snapshots before their worktrees were removed. Integrated lane history remains reachable from `main`.

The original owner override allowing engineering before every Phase P exit criterion was met
remains recorded in `docs/V0-SCAFFOLD-STATUS.md` §0. Consolidation does not satisfy those human gates.
See [`docs/REPOSITORY-STATUS.md`](docs/REPOSITORY-STATUS.md) for the 2026-10-04
consolidation record and
[`docs/EXECUTION-PLAN.md`](docs/EXECUTION-PLAN.md) for current priorities and
remaining work.

## Start here

- [`docs/PREVIEW-SCOPE.md`](docs/PREVIEW-SCOPE.md) — current support profiles,
  verified matrix, compatibility limits, and source precedence.
- [`docs/EXECUTION-PLAN.md`](docs/EXECUTION-PLAN.md) — current prioritized
  backlog and
  dependency map, prepared against the revision named in its header.
- [`docs/PLAN.md`](docs/PLAN.md) — historical plan v5 and requirement
  provenance. Its
  architecture decisions remain useful, but its completion state is not current.
- [`docs/design/README.md`](docs/design/README.md) — architecture and design docs
  (start at `01-architecture-overview.md`), with a reading order for different purposes.
- [`docs/design/decision-log.md`](docs/design/decision-log.md) — every numbered decision
  (`D-01`, `D-02'`, …), one line each, with status and experiment outcomes.
- [`docs/PHASE-P-TECHNICAL-EXECUTION-REPORT.md`](docs/PHASE-P-TECHNICAL-EXECUTION-REPORT.md) —
  what Phase P actually found, including a finding that reversed itself after a wider
  benchmark sweep and a real disconfirmation of one of the plan's own default choices.
  Start here if you want to know what's actually been verified vs. assumed.

## Python quick start

The `nodus` Python module is built from `crates/nodus-py` with maturin. There is no
published wheel. For a development install (Rust 1.89 or newer):

```sh
git submodule update --init --depth 1 vendor/GraphBLAS
python3.12 -m venv .venv && . .venv/bin/activate
pip install maturin numpy scipy pytest
cd crates/nodus-py && maturin develop && pytest tests
```

At the current baseline, that direct macOS development install needs the
build-tree GraphBLAS directory on the dynamic-loader path. Without it, import
fails on `@rpath/libgraphblas.10.dylib`; see the exact EP-01 reproduction in
[`docs/evidence/BASELINE-5f34ed3.md`](docs/evidence/BASELINE-5f34ed3.md).
This is an open EP-07 packaging failure, not a supported installation path.

To build a **distributable** wheel use `scripts/build-wheel.sh`, not `maturin build`
directly: plain `maturin build --release` links the vendored `libgraphblas` by build-tree
rpath, so the wheel imports only on the machine that built it. The script runs maturin's
repair step and then verifies self-containment, failing if the wheel still references
anything outside itself.

```sh
scripts/build-wheel.sh -o wheels                        # GRAPHBLAS_OPENMP=on; needs `brew install libomp`
GRAPHBLAS_OPENMP=off scripts/build-wheel.sh -o wheels   # serial GraphBLAS, no libomp bundled
```

Two things to know before using a wheel in anger
(`docs/design/07-build-packaging.md` §3):

- **OpenMP collision.** A `GRAPHBLAS_OPENMP=on` wheel bundles its own `libomp`. So does
  PyTorch. On macOS, importing `nodus` *before* `torch` puts two LLVM OpenMP runtimes in
  one process and crashes deterministically. Until that is resolved, build with
  `GRAPHBLAS_OPENMP=off` if the process will also load PyTorch (or any other libomp
  consumer). Linux has not been tested.
- **No `fork`.** The engine refuses to be used in a process that inherited it across
  `fork()`, raising `nodus.ForkUnsafeError`. Use the `spawn` start method
  (`multiprocessing.get_context("spawn")`) and open the database in each worker. Importing
  `nodus` and *then* forking is fine as long as no `Database` was opened first, so
  `preload_app`-style servers still work.

Linux wheels are not built yet; only macOS arm64 has been produced and tested.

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

# Analytics (section 34): build one view, run several kernels on it. Results are dicts of
# NumPy arrays -- copies, not engine memory; `vertices` is the id order every array is in.
view = s.live_view("knows")
view.bfs(a)["level"]                       # uint64 hops, one per reached vertex
view.connected_components()["component"]   # uint64 representative vertex per vertex
view.pagerank(damping=0.85)["rank"]        # float64, sums to 1
s.sssp("knows", "cost", a, side="target")  # weighted shortest paths over a numeric property column
view.triangle_count(); view.degree_stats()
hv = s.hyper_live_view("meeting", ["organizer", "attendee"])
hv.hyperdegree(); hv.s_components(s=1, side="hyperedges"); hv.hyper_clustering()
s.pagerank("knows")                        # one-shot form: builds a view, runs, drops it

# Bulk load (T-025): one pass instead of one call per edge.
with db.write() as txn:
    txn.add_edges_batch("knows", [(a, c)])
    txn.add_hyperedges_batch("meeting", [{"organizer": [b], "attendee": [c]}])

# Import / export (T-091). Every reader validates in stages (schema -> ids -> commit) and
# raises nodus.FormatError / nodus.HifError with the offending line; nothing is written
# unless validation passed.
report = nodus.import_hif(db, "crates/nodus-py/tests/fixtures/small.hif.json")
nodus.export_hif(db.snapshot(), "/tmp/out.hif.json", "hif")
nodus.import_matrix_market(db2 := nodus.Database(), "graph.mtx", "knows")
nodus.export_matrix_market(db2.snapshot(), "/tmp/out.mtx", "knows", symmetric=False)
nodus.import_csv(db3 := nodus.Database(), "vertices.csv", "edges.csv", "knows",
                 types={"age": "int"})   # undeclared columns are inferred
nodus.export_csv(db3.snapshot(), "/tmp/v.csv", "/tmp/e.csv", "knows")
```

Ids are plain `int`s (stale after removal: `nodus.StaleIdError`). Rows/columns of the CSR
matrices are vertex slots (`s.slot_of(v)`, `s.vertex_at_slot(i)`), not ids. Analytics results,
unlike `CsrMatrix`, are copies: the kernels return owned Rust vectors, which are unzipped into
fresh NumPy buffers. The interchange formats are specified in [`docs/format.md`](docs/format.md).
The Rust facade behind this is `crates/nodus` (`cargo doc -p nodus --open`).

## Licence

Apache-2.0 (see [`LICENSE`](LICENSE)). [`CLA.md`](CLA.md) is an unreviewed draft and is not
currently required.

## Contributing

The single most valuable contribution right now, more than code, is being one of Phase P's
external users if you work with hypergraphs, network science, or knowledge graphs on real data —
that's the one thing this project cannot get from more engineering.
