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
| **v0 — engine** | In-memory Rust engine + Python package. A library, not a database. | **Not funded — scaffolding started anyway, by explicit owner override.** Phase P's exit criteria (`docs/PLAN.md` Part 0) are not all met (no external users yet). Initial scaffolding (workspace, licence gate, vendored GraphBLAS FFI, safe core wrappers — real, builds, tests pass) lives on `v0-engine`; see `docs/V0-SCAFFOLD-STATUS.md` there. |
| **v1 — database** | Durable, concurrent, on evidence from v0. | Design only (`docs/design/06-concurrency-v1.md`), unfunded. |

## Branches

- **`main`** — durable project knowledge: the plan, the design docs, decision records,
  licence, and the Phase P execution report. Nothing here is throwaway.
- **`phase-p-prototype`** (branched from `main`) — the actual Phase P code: the Python
  prototype (`prototype/`) and the T-015-P C harness (`harness/`). Explicitly throwaway
  per the plan's own framing; don't build on it expecting it to become v0.
- **`v0-engine`** (branched from `main`) — the real (not throwaway) Rust engine scaffold.
  Started before Phase P's exit criteria were fully met, per explicit owner override —
  see `docs/V0-SCAFFOLD-STATUS.md` on that branch before assuming the gate was satisfied.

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
