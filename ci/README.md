# CI jobs

Workflows are thin wiring; the logic is in `ci/*.sh`, `scripts/*.sh` and plain `cargo` calls.
**None of the workflows has been run on a GitHub runner** (see `docs/lane-notes/ci.md` and
`docs/design/07-build-packaging.md` sec. 7). Local runs below were not all performed on
Linux either: the Linux legs are unobserved.

All jobs need the submodule: `git submodule update --init --depth 1 vendor/GraphBLAS`, plus
`cmake` and libclang (bindgen). `GRAPHBLAS_OPENMP=on|off|auto` selects the OpenMP build; use a
separate `CARGO_TARGET_DIR` per setting/compiler (cargo cannot see the vendored C change shape).
OpenMP-on needs `brew install libomp` (macOS) or `libgomp`/`libomp-dev` (Linux).

| Workflow / job | What it gates | Run locally |
|---|---|---|
| `ci.yml` / `test` (8 legs: x86-64 gcc, x86-64 clang, aarch64 gcc, macOS arm64; each OpenMP on+off) | the workspace builds, `cargo clippy -- -D warnings` is clean, the whole suite passes parallel and `--test-threads=1` | `GRAPHBLAS_OPENMP=on cargo test --workspace` (and `-- --test-threads=1`); `CC=clang CXX=clang++` for the clang leg |
| `ci.yml` / `deny` | licences, advisories, bans, sources (T-002) | `cargo deny check` |
| `ci.yml` / `bindings` | committed `graphblas-sys/src/bindings_generated.rs` equals freshly generated bindings (T-011); macOS gates, Linux informational | `cargo test -p graphblas-sys --test bindings_up_to_date`; regenerate with `GRAPHBLAS_SYS_UPDATE_BINDINGS=1 cargo build -p graphblas-sys` |
| `ci.yml` / `miri` | UB in the pure-Rust code (68 tests; filters and the long-test exclusion in `docs/unsafe-audit.md` sec. 6 / 8.2). Miri cannot cover any FFI | `ci/miri.sh` (needs nightly + `miri`) |
| `ci.yml` / `asan` | ASan over Rust and vendored C (Linux aarch64 only here) via the hazard probes + two core concurrency tests | `ci/sanitizers.sh address on` / `off` (nightly + `rust-src`) |
| `concurrency.yml` / `hazard-probes` (pre-existing) | process-per-test hazard probes, OpenMP on+off, then the workspace suite; any signal death fails (29.5 gate b) | `ci/hazard-probes.sh` (`ITERATIONS`, `OMP_SETTINGS`, `SKIP_SUITE=1`) |
| `concurrency.yml` / `sanitizers` (pre-existing) | TSan and ASan, macOS + x86-64 Linux, OpenMP on+off (29.5 gate a) | `ci/sanitizers.sh thread on` etc. |
| `wheels.yml` / `linux-wheel` | manylinux_2_28 wheel builds, `auditwheel repair`, static self-containment (`scripts/build-wheel.sh`), import + pytest in a clean `python:3.9-slim` and on the runner. OpenMP-off is the default artefact, on is opt-in | needs Docker: `docker run --rm -v "$PWD":/io -w /io quay.io/pypa/manylinux_2_28_x86_64 /io/scripts/manylinux-build.sh off /io/wheelhouse`, then `ci/wheel-smoke.sh wheelhouse/nodus-*.whl`. macOS: `scripts/build-wheel.sh` |

The deny job also runs `ci/check-deny-negative.sh`. Its isolated local fixture
proves that `GPL-3.0-only` is rejected rather than merely checking the happy
path.

`ci.yml` / `ubsan` runs `ci/sanitizers.sh undefined on|off` on Linux x86-64,
Linux aarch64 and macOS arm64. It instruments vendored C only; every unsuppressed
UBSan report fails. Strict Clippy passes the current EP-01 local baseline, but
the UBSan runner matrix remains unobserved. Linux TSan and ASan use Clang and
ELF linker flags, sharing rustc's sanitizer runtime in the final executable and
rebuilding std with nightly. macOS ASan keeps the established C-only Apple
runtime/preload strategy. No Linux execution has yet verified this.

`ci.yml` / `geiger` runs `ci/geiger.sh` against the committed unsafe-expression budget.
`wheels.yml` / `macos-wheel` and `distinct-names` cover the macOS OFF wheel and filename
collisions. Every pull request triggers wheels because any engine crate can affect the
extension. The Linux bare-runner OFF wheel additionally sets `CHECK_TORCH=1` to install
CPU PyTorch, execute both import orders, and verify nodus introduces no OpenMP runtime.
This does not establish coexistence for the opt-in ON wheel. GitHub Actions SHA updates
are proposed weekly by Dependabot; no update PR has yet been observed.

Not covered: Windows (deferred, design 07 sec. 4) and macOS ON wheels.

## Flaky by design

- **Wall-clock ratio assertions in `nodus-core/src/snapshot.rs`** (`assert_guarded_is_a_minority`,
  nine call sites): below a stated **5 ms noise floor** the ratio is not checked, because one
  scheduler preemption decides it (a 2.4 ms commit measured 50 % guarded under load, ~5 % idle;
  `V0-SCAFFOLD-STATUS.md` 36.5). Above the floor the assertions are live and a loaded or
  shared CI runner can still trip them. A failure there on a slow runner is a measurement
  problem first; rerun once before investigating, and do not widen the floor to hide a real
  regression.
- **`nodus-bench` allocator metering tests** only hold when each runs in its own process;
  they live in `crates/nodus-bench/tests/metering.rs` for that reason. Do not move them back
  into the lib test binary.
- **Sanitizer reports rooted only in the OpenMP runtime** (libomp/libgomp are never
  instrumented) are expected noise; `ci/sanitizers.sh` fails only on reports whose stacks name
  our source files, or on a non-zero test exit.
- **TSan on OpenMP-OFF** found a real reader-vs-reader race at 32 and was fixed in 36;
  a new TSan failure there is presumed real.
