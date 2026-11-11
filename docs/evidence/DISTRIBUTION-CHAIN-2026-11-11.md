# Distribution-chain local evidence

**Run date:** 2026-11-11

**Scope:** local macOS arm64 evidence for the distribution chain. This is not
remote CI evidence and does not broaden the preview support claim.

**Source baseline:** `6050833`, with the local distribution changes recorded
alongside this report. The checkout has no configured Git remote.

## Results

### EP-06: local CI and policy gates

- The serial OpenMP-on workspace suite passed with an isolated target:

  ```sh
  CARGO_TARGET_DIR=target/distribution-macos-arm64-openmp-on \
    CARGO_INCREMENTAL=0 GRAPHBLAS_OPENMP=on \
    cargo test --workspace --locked -- --test-threads=1 \
      --skip generated_bindings_match_committed_snapshot
  ```

- The same OpenMP-on target passed the workspace build and strict Clippy in this
  local run. The default parallel suite was started, but its terminal result was
  not retained, so this report records no parallel-suite pass for that target.
- `ITERATIONS=1 OMP_SETTINGS="on off" SKIP_SUITE=1 ci/hazard-probes.sh`
  passed. All four GraphBLAS probes and both nodus-core probes passed once in
  each mode; the script reported zero failures and zero signal deaths.
- `cargo deny check` and `ci/check-notice.sh` passed. The former retained its
  known warnings for unused allowances and the allowed `shlex` duplicate.
- `ci/check-deny-negative.sh` passed. Its isolated local workspace confirms
  that `GPL-3.0-only` is rejected and that the policy check is not only a
  happy-path assertion.
- Workflow static checks passed with `actionlint`. The notice workflow uses
  pinned actions, pinned policy-tool versions, and `ubuntu-24.04`. macOS jobs
  assert `arm64` before testing or building wheels.

The actual GitHub runner matrix, Linux x86-64 GCC/Clang, Linux aarch64, and
submodule/runner logs remain unexecuted. EP-06 is therefore **partial**.

### EP-07: repaired-wheel evidence

`scripts/build-wheel.sh -o /tmp/nodus-wheel-off` produced the local artifact:

```text
nodus-0.0.0-cp39-abi3-macosx_11_0_arm64.whl
sha256 893b22f8b1b369ea056dda63930836c9b0467099fdcdc926a4bb615c39c96218
```

The wheel was built with `GRAPHBLAS_OPENMP=off` and its extension links its
bundled GraphBLAS through `@loader_path/../nodus.dylibs`. The bundled library
depends only on its own install name and `/usr/lib/libSystem.B.dylib`; no OpenMP
artifact is present.

`ci/wheel-smoke.sh` installed the wheel in a clean environment and ran the
Python suite: **113 passed**. A separate clean `uv` environment ran
`crates/nodus-py/examples/api_guide.py` successfully.

This is one macOS arm64, CPython 3.12, OpenMP-off artifact. Linux wheels,
additional CPython versions, OpenMP-on wheels, and both PyTorch import orders
remain unexecuted. EP-07 is **partial**.

### EP-08: runtime and FFI safety evidence

The process-isolated hazard-probe result above is new local evidence for both
OpenMP modes. Miri, ASan, UBSan, TSan, leak campaigns, and Linux lifetime checks
were not run. The report does not treat the hazard probes as substitutes for
those gates. EP-08 is **partial**.

### EP-11: Python process model

`crates/nodus-py/tests/test_process_model.py` runs each process case in a
subprocess. It covers a spawned child reopening a durable database, rejection of
an inherited database and write transaction after fork, and a child forked
before any database is opened. The local suite passed with the development
loader workaround: **113 passed**, including **4 process-model tests**.

The tests are POSIX-scoped. Linux/libgomp execution remains absent, and the
inherited-snapshot contract remains deliberately unsupported. EP-11 is
**partial**.

## Candidate decision

EP-43 remains **blocked**.

## Verification limits

No remote workflow, publication action, release upload, or user-facing support
claim was performed by this work. All commands above ran on local macOS arm64;
their results must not be generalized to the missing platforms.
