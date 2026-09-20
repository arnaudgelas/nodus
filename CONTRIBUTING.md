# Contributing to nodus

nodus is currently in **Phase P** (`docs/PLAN.md` Part 0): a throwaway prototype testing
whether the project's core idea has users, on `phase-p-prototype`. The engine itself (v0)
is not yet funded — see `docs/PLAN.md` Part 0 "Exit criteria for funding v0" for what has
to be true first. Contributions are still welcome at this stage (prototype improvements,
Phase P findings, documentation, design feedback); just know the codebase you're touching
is explicitly labelled throwaway and may be discarded regardless of quality.

## Before your first contribution: sign the CLA

Every external contribution requires a signed Contributor License Agreement — see `CLA.md` at the
repo root, and `docs/design/07-build-packaging.md` §1 for why. In short: it lets nodus stay
genuinely Apache-2.0 open source while keeping a commercial path open later, without needing to
track down every past contributor to ask permission first.

A **Developer Certificate of Origin** (`Signed-off-by:` trailer, `git commit -s`) is
accepted in place of the full CLA only for trivial or internal patches, at maintainer
discretion (typo fixes, doc corrections, CI config). Anything that isn't obviously
trivial needs the CLA.

**Corporate contributors:** if you're contributing as part of your job, a Corporate CLA
addendum is needed before your employer's code can be accepted — this hasn't been
drafted yet (flagged in `docs/design/07-build-packaging.md` §1). Open an issue
before your first PR so it can be written in time, rather than after.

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

Not yet written — there is no Rust code yet (v0 is unfunded; see above). This section
will be filled in as part of T-004 once v0 starts, covering the FFI boundary
(`graphblas-sys`, `graphblas`) and the read-only container assembly described in
`docs/design/03-topology-storage.md`, which are expected to be the only places `unsafe`
appears (T-087, `cargo geiger` audit).

## What's most useful to contribute right now

Given the project is in Phase P: prototype bug reports and fixes
(`prototype/`, `harness/`), additional golden queries with a hand-computed reference
answer, and — most valuable of all — being one of Phase P's external users (P-005) if
you work with hypergraphs, network science, or knowledge graphs on real data. Open an
issue if you're interested in that; it's the one thing an outside contribution can do
that automated work in this repo cannot.
