# Lane note: CI follow-ups (branch `lane/ci-followups`, from `lane/ci`)

Touched only `.github/`, `ci/`, `scripts/`, `docs/design/07-build-packaging.md`, this note.

## What changed

- Wheel identity: `scripts/relabel-wheel.py` (stdlib) appends `+omp` to an OpenMP-on Linux wheel
  (dist-info dir, METADATA `Version`, RECORD regenerated, filename); `scripts/build-wheel.sh`
  calls it after verification, Linux + `GRAPHBLAS_OPENMP=on` only (`WHEEL_LOCAL_LABEL` overrides,
  empty disables). macOS branch untouched. `ci/wheel-smoke.sh` checks ON=`+omp`, OFF=clean name,
  OFF wheel contains no libgomp/libomp/libiomp file; `--distinct` mode rejects duplicate basenames.
- `wheels.yml`: `macos-wheel` (macos-14, OFF, `GRAPHBLAS_OPENMP=off`, unchanged macOS branch of
  build-wheel.sh, import smoke, artefact `nodus-wheel-macos-arm64-openmp-off`), and
  `distinct-names` (downloads all `nodus-wheel-*` artefacts, `--distinct`).
- `ci.yml` `geiger` job + `ci/geiger.sh` + `ci/geiger-baseline.json`.
- All `uses:` pinned to full SHAs with version comments (all resolved with `git ls-remote`;
  `gh` was not authenticated).

## Validation

Run: `actionlint` (clean, all three workflows), `shellcheck -S warning` on every script touched
(clean; `ci/sanitizers.sh` keeps its two pre-existing SC2166/SC2034 warnings, untouched);
`relabel-wheel.py` on a synthetic wheel (name, METADATA, RECORD correct); `wheel-smoke.sh
--distinct` and the OFF-name check on synthetic names; `ci/geiger.sh` for real on macOS arm64
(cargo-geiger 0.13.0, OpenMP off): `--update`, compare (OK), and a negative test with baseline
lowered to 8 (exit 1, message as intended).

NOT run: any workflow on a runner; any Linux build, auditwheel run, manylinux container, or the
Linux branch of build-wheel.sh including the relabel call on a real maturin wheel (only a
synthetic one); the macOS wheel job (build-wheel.sh macOS branch was not executed here at all);
`pip install` of a `+omp` wheel (pip refused the sandbox python, PEP 668); `distinct-names`
artefact layout (`all-wheels/*/*.whl`) assumed from download-artifact v4 `pattern` behaviour;
the geiger job's apt/cache steps; `ubuntu-24.04-arm` label.

## Findings

- `cargo geiger` needs `--locked` to install (0.13.0 fails to compile without it).
- `docs/unsafe-audit.md` 8.3 shows `nodus-algo` at 0/0; the tree now has 9 unsafe expressions
  there (the one `unsafe` block in `crates/nodus-algo/src/expand_rows.rs`, added after the audit).
  The baseline records 9; the audit table is stale (not edited, outside this lane).
- `dtolnay/rust-toolchain` publishes only the moving `v1` tag; pinned to its commit with
  `toolchain: stable|nightly` passed as an input (the `@stable`/`@nightly` refs were branches).
- Version comments are latest patch within the previously used major (checkout v4.4.0,
  upload-artifact v4.6.2, rust-cache v2.9.2, install-action v2.87.24, download-artifact v4.3.0);
  newer majors exist (checkout v7, upload-artifact v7) and were not adopted.
- Disk on this machine hit ~100% during the geiger run; my target dirs under
  `/private/tmp/claude-501/` (`ci2-target`, `geiger-root`) can be deleted.

## Open items

- Clippy: flip `.github/workflows/ci.yml` `Clippy` to `-D warnings` once `lane/ubsan-clippy` lands
  (deliberately not edited here).
- Run the workflows; fix first-run failures. Dependabot/renovate for the SHA pins.
- Linux-PyTorch/libgomp coexistence with the ON wheel: unmeasured. macOS ON wheel: not built in CI.
- Refresh `unsafe-audit.md` 8.3 (nodus-algo count).
- UBSan; hazard-probes/test overlap (from lane/ci) unchanged.

## Swarm integration follow-up (2026-10-04)

Wired Clippy `-D warnings` and a six-leg UBSan matrix, contingent on integration of
`lane/ubsan-clippy`. Added weekly Dependabot updates for action SHA pins. Enabled
engine CI on `lane/final` and `integration/**`; wheels now run for every PR because
all engine crates and lockfile changes affect the Python extension.

Static first-run fixes: Linux concurrency jobs install CMake/libclang/Clang/libomp;
TSan selects Clang and uses Darwin dynamic-lookup linker flags only on macOS (ELF
shared-library references resolve against the executable runtime). Standalone CMake
compiler/OpenMP probes keep their own runtime; only shared-library links suppress it. Hazard suites
skip the platform-dependent binding snapshot, which remains gated in its own job,
and use the lockfile. Concurrency uses read-only permissions, cancel groups, and
failure-log artifacts. Host auditwheel installs into a venv to avoid PEP 668.

Default OFF Linux wheel adds CPU PyTorch coexistence checks in both import orders,
with actual tensor and graph work plus mapped-runtime checks. The ON wheel is still
unmeasured and is not advertised as PyTorch-safe. Artifact download layout remains
unobserved on a runner. No Linux build, wheel build, or runner job was executed.

Validation for this follow-up: actionlint and shellcheck on the modified scripts;
Rust build-script parse/format inspection only, avoiding large builds on this disk.
The original branch has pre-existing rustfmt differences; formatting was not swept.
Unsafe audit remains outside this lane: parent must refresh stale nodus-algo counts
and reader-race/guard conclusions against the integrated tree.

## Linux ASan runtime correction (2026-10-04)

Clang's [ASan usage documentation](https://clang.llvm.org/docs/AddressSanitizer.html#usage)
requires the runtime in the final executable; ELF shared-library links do not supply it.
The previous C-only ASan strategy was appropriate to the locally exercised Darwin path
but left Linux Rust executables without a first-loaded runtime.

Linux ASan now instruments Rust too, selects nightly and `-Zbuild-std`, compiles C with
Clang, and suppresses a separate runtime on the shared-library link (like TSan). CMake
standalone compiler/OpenMP probes still link their own runtime. The aarch64 ASan job
explicitly installs/selects Clang. Darwin retains the existing Apple C-only/preload path.
Mocked dispatch checks using system Bash 3.2 cover Linux ASan, Darwin ASan, TSan,
and UBSan command/environment selection. Actionlint and shellcheck also pass. These
checks validate wiring only; there is no
Linux runner/build or sanitizer execution evidence. LLVM/compiler runtime compatibility
and actual runner behaviour remain first-run checks.
