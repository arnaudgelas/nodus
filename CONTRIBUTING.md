# Contributing to nodus

nodus has an integrated Rust engine, durable facade, GQL crate, and Python bindings on `main`. The
current prioritized backlog is `docs/EXECUTION-PLAN.md`, while `docs/PREVIEW-SCOPE.md` is the
current support contract. The `PLAN*.md` files remain requirement and decision history.

## Contribution terms

The repository is Apache-2.0. `CLA.md` is an unreviewed draft and, as its own status notice
requires, contributors are not currently asked to sign it.

## Decision records

Architecture-affecting choices in this project are tracked as numbered decisions
(`D-01`, `D-02'`, …) in `docs/design/decision-log.md`, each pointing to the design
document that explains it and, where applicable, the experiment that decided it. If your
contribution touches something a `D-xx` covers, reference it in your PR description; if
it's a new architectural choice not yet covered, propose the decision record along with
the code, not after.

Prior review rounds and their verdicts are in `docs/PLAN.md` §R5 and the audit trail
(`docs/PLAN.v1.md`–`docs/PLAN.v4.md`, `docs/C_FFI_HPC_AUDIT_V3.md`,
`docs/STORAGE_SYSTEMS_CRITIQUE.md`). Read the relevant history before re-proposing
something already rejected there with evidence (`docs/PLAN.md` §R, "Rejected across
rounds") — re-litigating a settled point without new evidence wastes review time.

## `unsafe` code rules

Keep `unsafe` inside the audited FFI and publication boundaries. Every unsafe
block must state the invariant it relies on, keep pointer ownership and lifetime
explicit, and have a safe wrapper whose tests exercise failure and drop paths.
Changes to `graphblas-sys`, `graphblas`, or read-only container publication
require updating `docs/unsafe-audit.md` and running the applicable
sanitizer/Miri checks described there. Do not introduce
GraphBLAS types into the public `nodus` facade.

## What's most useful to contribute right now

Start with `docs/EXECUTION-PLAN.md`. High-value contributions include
reproducible platform and wheel evidence, independent query/recovery tests,
documented workloads,
and participation in the external-user validation described by EP-03.
