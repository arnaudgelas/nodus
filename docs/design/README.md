# nodus — design documents

Originally derived from `docs/PLAN.md` (plan v5, 2026-09-20) and the decisions
it carries forward from `docs/PLAN.v4.md`. Those plans preserve requirement and
decision history; they are not a current completion report.
`docs/PREVIEW-SCOPE.md` is the current support contract and source-precedence
record. `docs/EXECUTION-PLAN.md` is the current prioritized backlog. These
documents describe the design, but sections explicitly marked as historical or
superseded must not override the current implementation and tests.

Status vocabulary used throughout:

| Tag | Meaning |
|---|---|
| **Decided** | Fixed for v0 unless a Phase P experiment explicitly reopens it. |
| **P-decides** | The mechanism is designed; the *choice* between candidates is made by a named Phase P experiment (S-02, S-03, S-05, T-015-P). |
| **v1 design** | Original design label; substantial durable/concurrent functionality is now implemented, with qualification gaps tracked in the execution plan. |
| **Option** | Recorded, not adopted. |

## Documents

| # | Document | Covers |
|---|---|---|
| 01 | [Architecture overview](01-architecture-overview.md) | Principle, layering, crate workspace, phase structure (P → v0 → v1), what is *not* this project. |
| 02 | [Data model](02-data-model.md) | Identity (generation ids), relations, role-typed hypergraph, labels, properties, dimension policy. |
| 03 | [Topology storage and the GraphBLAS boundary](03-topology-storage.md) | Rust-owned CSR arrays, read-only GraphBLAS views, publication lifecycle, `TopologyRead`, hyper-hash, transposes, threads. |
| 04 | [Query surface and operators](04-query-and-operators.md) | Logical IR, set operators, reachability semantics, co-membership guard, gather, `ExpandRows`, golden queries, v1 two-executor plan. |
| 05 | [Persistence](05-persistence.md) | v0 checkpoint format and save/load; v1 append-only log, recovery, log bound. |
| 06 | [Concurrency and versioning](06-concurrency-v1.md) | Implemented immutable levels, snapshots, single-writer/many-reader, compaction, epoch retirement, and recovery caveats. |
| 08 | [Phase P: prototype and decision records](08-phase-p.md) | The experiments that decide open architecture points, and the exit criteria that fund v0. |
| 09 | [GQL-flavoured query language](09-v2-language.md) | Implemented subset and hyperedge extension in `nodus-gql`; no compatibility claim. |
| — | [Decision log](decision-log.md) | Every D-xx, one line each, with status and the document that explains it. |

## Reading order

New to the project: 01 → 02 → 03 → 04. Implementing v0: add 05 and 07. Reviewing the
v1 design: 06 and the v1 sections of 04/05. Deciding whether to fund v0: 08.

## Sources

- `docs/PREVIEW-SCOPE.md` — current support contract and precedence.
- Current code, tests, and the named EP-01 baseline — current behavior.
- `docs/EXECUTION-PLAN.md` — remaining work and dependency order.
- `docs/PLAN.md` — v5 requirement and architecture history.
- `docs/PLAN.v4.md` — decisions D-01 through D-31 and the v0 task history.
- `docs/PLAN.v{1,2,3}.md` — audit trail only.
- `guidelines.md` — advisory input; not a source of decisions.
- SuiteSparse:GraphBLAS 10.5.1 User Guide — source for quoted upstream facts.
