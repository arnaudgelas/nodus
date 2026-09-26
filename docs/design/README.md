# nodus — design documents

Derived from `docs/PLAN.md` (plan v5, 2026-09-20) and the decisions it carries forward
from `docs/PLAN.v4.md`. The plan is the schedule and the review record; these documents
are the **design**: what the system is, how its parts fit, and why each decision was
taken. When the two disagree, the plan wins and these documents are wrong — file the
discrepancy.

Status vocabulary used throughout:

| Tag | Meaning |
|---|---|
| **Decided** | Fixed for v0 unless a Phase P experiment explicitly reopens it. |
| **P-decides** | The mechanism is designed; the *choice* between candidates is made by a named Phase P experiment (S-02, S-03, S-05, T-015-P). |
| **v1 design** | Designed so v0 does not foreclose it; **unfunded**. |
| **Option** | Recorded, not adopted. |

## Documents

| # | Document | Covers |
|---|---|---|
| 01 | [Architecture overview](01-architecture-overview.md) | Principle, layering, crate workspace, phase structure (P → v0 → v1), what is *not* this project. |
| 02 | [Data model](02-data-model.md) | Identity (generation ids), relations, role-typed hypergraph, labels, properties, dimension policy. |
| 03 | [Topology storage and the GraphBLAS boundary](03-topology-storage.md) | Rust-owned CSR arrays, read-only GraphBLAS views, publication lifecycle, `TopologyRead`, hyper-hash, transposes, threads. |
| 04 | [Query surface and operators](04-query-and-operators.md) | Logical IR, set operators, reachability semantics, co-membership guard, gather, `ExpandRows`, golden queries, v1 two-executor plan. |
| 05 | [Persistence](05-persistence.md) | v0 checkpoint format and save/load; v1 append-only log, recovery, log bound. |
| 06 | [Concurrency and versioning (v1)](06-concurrency-v1.md) | Snapshots, single-writer/many-reader, `Base + Δ`, fold policy, epoch retirement, `NeedsReopen`. |
| 08 | [Phase P: prototype and decision records](08-phase-p.md) | The experiments that decide open architecture points, and the exit criteria that fund v0. |
| 09 | [v2 query language](09-v2-language.md) | GQL-flavoured surface syntax + the hyperedge pattern extension (D-31) — a design sketch compiling to the already-built `nodus-algo` query builder (D-27/D-28), not implemented, no compatibility claim. |
| — | [Decision log](decision-log.md) | Every D-xx, one line each, with status and the document that explains it. |

## Reading order

New to the project: 01 → 02 → 03 → 04. Implementing v0: add 05 and 07. Reviewing the
v1 design: 06 and the v1 sections of 04/05. Deciding whether to fund v0: 08.

## Sources

- `docs/PLAN.md` — v5, authoritative.
- `docs/PLAN.v4.md` — full text of decisions D-01…D-31 and the v0 task list that v5 amends.
- `docs/PLAN.v{1,2,3}.md` — audit trail only.
- `guidelines.md` — advisory input; not a source of decisions.
- SuiteSparse:GraphBLAS 10.5.1 User Guide — the facts in `PLAN.md` §0 are quoted from it.
