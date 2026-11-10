# Preview scope

**Status:** current scope contract, adopted 2026-11-10.

This document separates what can be tried from what Nodus promises to support.
It is deliberately narrower than the implemented surface. A feature being in the
repository does not make it part of a supported release.

## Source precedence

For current behavior and support claims, use sources in this order:

1. this scope contract and the revision-specific EP-01 baseline;
2. executable tests and current code at the named revision;
3. the GQL conformance matrix and current design documents;
4. `docs/EXECUTION-PLAN.md` for remaining work;
5. `docs/PLAN.md`, versioned plans, status audits, and lane notes as history.

When two sources disagree, the narrower current claim wins. Historical evidence
must keep its original revision and meaning rather than being rewritten as a
result for HEAD.

## Support profiles

**Developer preview — available from source.** This includes the Rust workspace
on macOS arm64 with GraphBLAS OpenMP off, the in-memory database, checkpoint v2,
and implemented query, analytics, import, and export APIs. Python evaluation is
included only with the EP-01 build-tree loader workaround. It excludes clean
Python artifacts, published wheels, Linux, Windows, WebAssembly, Node,
OpenMP-on coexistence, and service guarantees.

**Supported durable preview — not yet qualified.** This is intended to cover WAL
recovery, group commit, concurrent checkpoint, maintenance, and a declared
artifact matrix. No configuration qualifies until EP-12 through EP-19 and EP-44
have passing candidate evidence.

The developer preview is for evaluation and reproducible development. It has no
stability, availability, data-retention, or compatibility service guarantee.
Durable APIs are implemented and may be evaluated, but remain experimental under
that profile.

## Verified matrix

- **Rust:** macOS arm64, Rust 1.99.1, vendored GraphBLAS 10.5.1,
  OpenMP off. Linux x86-64, Linux arm64, macOS OpenMP on, and other
  toolchains are unverified.
- **Python:** CPython 3.12 development build on macOS arm64 passes only with the
  EP-01 build-tree loader workaround. ABI metadata targets CPython 3.9 or newer,
  but those versions and distributable wheels are not freshly qualified.
- **Packaging:** source checkout only. There is no published package or
  supported wheel.
- **Process model:** normal process use and spawned workers that reopen their
  database. Inherited live handles across `fork()` are unsupported and guarded
  only in the documented cases.

The exact fresh evidence and the development-install linkage failure are in
`docs/evidence/BASELINE-5f34ed3.md`. EP-06 and EP-07 own expansion of this
matrix.

## Semantics and compatibility

- Query results use set semantics unless an API explicitly documents an ordered
  table. Pattern bindings are deduplicated. `RETURN DISTINCT` is therefore often
  redundant.
- `NULL` represents an absent optional binding or property. The GQL conformance
  matrix defines comparison, aggregation, and ordering behavior.
- Variable-length builder reachability returns deduplicated endpoints with exact
  WALK minimum-length semantics. GQL path variables can enumerate supported path
  modes and selectors only within their documented bounds.
- The language is an implemented GQL-flavored subset and extension. It makes no
  ISO GQL or openCypher compatibility claim. Unsupported combinations return
  typed errors as recorded in `docs/design/gql-conformance.md`.
- Checkpoint format v2 is the only current checkpoint format. Readers reject v1
  and unknown versions; there is no migration promise. WAL compatibility is only
  within the same qualified revision until EP-14 defines a contract.
- Imports and exports are interchange features, not a promise that every source
  system field or semantic round-trips.

## Defaults and experimental options

The developer-preview default is vendored SuiteSparse:GraphBLAS with
`GRAPHBLAS_OPENMP=off`. System GraphBLAS, OpenMP on, JIT changes, unsafe fork
opt-outs, durability, compression proposals, and unqualified language
combinations are experimental. `NODUS_ALLOW_FORK=1` remains unsupported.

The following are explicitly not preview claims: crash-proof data retention,
multi-process writers, distributed execution, a network service, stable public
file formats beyond the narrow checkpoint-v2 reader behavior above, full GQL,
HyperNetX object compatibility, or performance at production scale.

## Historical acceptance criteria

- The five-user and three-unmet-value gate is retained and not met. Product owns
  EP-03.
- The 30% GraphBLAS value split is retained with an explicit denominator and a
  real-workload rerun. Performance and product own EP-04.
- Python first is retained and evidenced by the bindings and tests.
- Node remains conditional after EP-03 and is not a preview prerequisite.
- A pure-Rust WebAssembly path is a separate future product, not a preview
  prerequisite.
- A supported durable release is split from the developer preview under EP-44.

## Open decisions

- Python/release may expand the platform and Python matrix after EP-06 and
  EP-07 evidence.
- Maintainer/storage may promote durable APIs after EP-12 through EP-19 and
  EP-44.
- Product may change the query or mutation focus after EP-03 evidence.
- The maintainer decides whether to revise the GraphBLAS architecture after the
  final EP-04 workload assessment.
