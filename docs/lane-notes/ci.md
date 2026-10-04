# Lane note: CI matrix (T-003) and Linux wheel recipe (T-017 leftover)

Branch `lane/ci`. Touched only `.github/`, `ci/`, `scripts/`, `docs/design/07-build-packaging.md`,
this note. No engine code.

## Nothing here has run on a runner

No GitHub runner, no Docker, no Linux. Checked: `actionlint` (installed via brew, clean on
`ci.yml`, `wheels.yml`, `concurrency.yml`), `shellcheck -S warning` on every script I wrote or
edited (clean; `ci/sanitizers.sh` has two pre-existing warnings, SC2166 and SC2034, untouched),
`python yaml.safe_load` parse. The `sed` that extracts `(NEEDED)` names was tested on one sample
line. Everything else is unobserved: the Linux branch of `build-wheel.sh`, the manylinux
container script, dnf package names (`clang-devel` on AlmaLinux 8), `libomp-dev` + clang on
ubuntu-24.04, whether `ci/sanitizers.sh address` works on Linux aarch64 (only macOS was ever
exercised), Miri under Linux, the `ubuntu-24.04-arm` runner label.

## What was added

- `.github/workflows/ci.yml`: `test` (8 legs), `deny`, `bindings`, `miri`, `asan`.
- `.github/workflows/wheels.yml`: manylinux_2_28 x86_64/aarch64, OFF default, ON opt-in.
- `ci/miri.sh` (audit 8.2 filters), `ci/wheel-smoke.sh`, `scripts/manylinux-build.sh`, `ci/README.md`.
- `scripts/build-wheel.sh` Linux branch: it previously only checked that libgraphblas existed in
  `nodus.libs/` (and `auditwheel show || true`). Now checks DT_NEEDED of extension and libgraphblas
  against a manylinux system set + bundled files, rejects a build-tree RPATH, and fails an OFF
  build that bundled an OpenMP runtime. macOS branch untouched.
- 07 section 7 (and a pointer at 3.4).

## Decisions and deviations

- `cargo deny check` is one job on ubuntu, not per matrix leg (`deny.toml` has no `targets`, so it
  is platform-independent; 8x advisory-db fetches add flakiness, not coverage).
- Clippy runs without `-D warnings`: the baseline carries known warnings (status 33.7). It gates on
  errors only. Tightening needs the baseline cleaned first.
- `generated_bindings_match_committed_snapshot` is skipped in the matrix and gated in `bindings`
  (macOS gating, Linux `continue-on-error`): bindgen output depends on libclang and platform
  headers; the snapshot was committed from macOS arm64.
- ASan job covers only Linux aarch64 to avoid duplicating `concurrency.yml`, which already runs
  ASan/TSan on macOS and x86-64 Linux. **UBSan is not covered**: `ci/sanitizers.sh` and
  `GRAPHBLAS_SANITIZE` (build.rs) accept only `thread|address`; adding `undefined` needs an
  engine-crate `build.rs` change, outside this lane.
- `build-wheel.sh` still defaults `GRAPHBLAS_OPENMP` to `on` (macOS behaviour unchanged); the
  workflow passes it explicitly. Flipping the script default to `off` per D-03 is an owner call.

## Open items

- Run the workflows; fix first-run failures. Pin actions to SHAs.
- Same-named ON/OFF wheels: add a local version segment or a distinct distribution name before
  anything is published.
- Linux-PyTorch/libgomp coexistence with the ON wheel: unmeasured.
- Clippy baseline cleanup, then `-D warnings`.
- UBSan (build.rs + sanitizers.sh); macOS wheels in CI; `cargo geiger` job.
- Possible overlap: `ci.yml`'s `test` and `concurrency.yml`'s `hazard-probes` both run the full
  suite on macOS and x86-64 Linux; consider dropping the suite from the latter's cost budget.
- brew-installed `actionlint` is a machine-level change made while validating.
