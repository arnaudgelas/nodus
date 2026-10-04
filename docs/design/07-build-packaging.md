# 07 — Build and packaging

## 1. Licence gates (D-01, D-02', Q-01 — decided 2026-09-20)

- Dependencies limited to Apache-2.0 / MIT / BSD / Zlib / ISC / MPL-2.0 / OpenLDAP /
  Unlicense; enforced by `cargo-deny` + `cargo-about` in CI (T-002). A CC BY-NC crate on
  a test branch must fail CI — that is the acceptance test, because the published Rust
  GraphBLAS bindings *are* CC BY-NC, which is why nodus owns `graphblas-sys`.
- A second, independent commercial lever that costs nothing now: the `nodus` trademark
  is held by the maintaining organisation, separately from the Apache-2.0 code licence —
  it controls who may brand a hosted or enterprise offering "official," regardless of
  what the code licence permits anyone to do with the code itself.

## 2. Vendored GraphBLAS (D-04)

- SuiteSparse:GraphBLAS **10.5.1** (Apache-2.0) as a pinned git submodule, built by
  CMake from `build.rs`.
- `GRAPHBLAS_USE_JIT=OFF`, `GRAPHBLAS_COMPACT=OFF` (precompiled built-in kernels; no JIT
  compiler at runtime). **T-018 ran 2026-09-23 (§3.5): 22 of 23 allow-listed operators are
  within noise JIT-off vs JIT-on; one (`reduce_Monoid` with `GrB_LOR_MONOID_BOOL`) is 5.9×
  slower but costs 0.4 ms absolute and is recorded rather than PreJIT-ed.** Nothing is
  dropped from the allow-list. `GRAPHBLAS_JIT=on` exists in `build.rs` for that
  measurement only.
- **OpenMP knob (built 2026-09-22, `crates/graphblas-sys/build.rs`; V0-SCAFFOLD-STATUS
  §29):** `GRAPHBLAS_OPENMP=on|off|auto`, default `auto`.
  - `auto`: on macOS, ON iff a Homebrew `libomp` is found (`$OpenMP_ROOT`,
    `$HOMEBREW_PREFIX/opt/libomp`, `/opt/homebrew/opt/libomp`, `/usr/local/opt/libomp`,
    checked for `include/omp.h` + `lib/libomp.{dylib,so,a}`), else OFF with a
    `cargo:warning`. On other targets ON (gcc's `libgomp` / clang's `libomp` via
    `FindOpenMP`), falling back to serial with a warning if CMake finds none.
  - `on`: as `auto`, but a missing runtime **fails the build** with the install
    instructions (`brew install libomp` / set `OpenMP_ROOT`), and
    `SUITESPARSE_USE_STRICT=ON` makes CMake itself fail if `FindOpenMP` comes up empty.
  - `off`: `GRAPHBLAS_USE_OPENMP=OFF` — the serial build every section before §29 used.
  - Apple clang + Homebrew libomp needs nothing beyond `-DOpenMP_ROOT=<prefix>`
    (`CMAKE_PREFIX_PATH` is passed too); `FindOpenMP` then reports
    `-Xclang -fopenmp` + `/opt/homebrew/opt/libomp/lib/libomp.dylib`.
  - Success is read back from `CMakeCache.txt` (`FIND_PACKAGE_MESSAGE_DETAILS_OpenMP_C`
    + non-empty `OpenMP_C_FLAGS`), not assumed. When ON: `cargo:rustc-cfg=graphblas_openmp`
    (declared via `cargo::rustc-check-cfg`), `cargo:openmp=on` (dependents' build scripts
    see `DEP_GRAPHBLAS_OPENMP`; the crate has `links = "graphblas"`), `-L` + `-rpath` to
    the libomp `lib/` dir. `tests/openmp_probe.rs` asserts
    `GrB_Global_get_INT32(GxB_LIBRARY_OPENMP)` agrees with the cfg in both directions
    (ON build reported `GxB_LIBRARY_OPENMP = 1, GxB_NTHREADS = 14` on this 14-core machine).
  - `otool -L` on the built dylib: ON links `/opt/homebrew/opt/libomp/lib/libomp.dylib`
    (absolute install name, so no rpath is strictly needed for the dylib itself); OFF links
    only `libSystem.B.dylib`.
  - The pre-§29 rule "OpenMP absent → build error" is therefore relaxed to `auto` for
    developer builds; CI/release builds should set `GRAPHBLAS_OPENMP=on` to get the
    original fail-loud behaviour. The `no-openmp` Cargo feature this doc used to name was
    never implemented; the env knob replaces it. `system` feature links a distro GraphBLAS
    (OpenMP status unknown to the build script: `cargo:openmp=unknown`).
- **OpenMP is irrelevant to the T-034 database-wide guard** (§29 hazard table): the
  "engine-wide" race §20 attributed to the vendored build was a use-after-free in
  `graphblas::container::publish` (component vectors freed twice), reproduced identically
  on ON and OFF and gone on both once fixed. §29.5 recommends removing the guard behind
  ASan/TSan gates; nothing about it should be conditioned on `cfg(graphblas_openmp)`.
- Bindings are committed with a regeneration diff check (T-011); bindgen allow-list
  keeps the surface to what `graphblas` wraps.

## 3. OpenMP runtime policy (D-03), wheels (T-017), fork safety (S-01) — measured 2026-09-23

| Artefact | Runtime |
|---|---|
| Library builds (Rust crate, Python wheel) | **dynamic** `libomp` (clang/macOS) or `libgomp` (gcc/Linux), bundled into the wheel |
| CLI binary (v1) | static `libomp` |
| Never | two OpenMP runtimes in one process |

### 3.1 The wheel recipe (T-017) — `scripts/build-wheel.sh`

`maturin build --release` alone is **not** a shippable wheel: the extension keeps
`@rpath/libgraphblas.10.dylib` and the only rpath is the Cargo build tree, so it imports
on the machine that built it and nowhere else. `scripts/build-wheel.sh` is the supported
recipe. It runs `maturin build --release --auditwheel=repair` and then *verifies* the
result instead of trusting it: every non-system load command of the extension **and** of
the bundled `libgraphblas` must resolve inside the wheel, and with `GRAPHBLAS_OPENMP=on`
an OpenMP runtime must be present in `nodus.dylibs/` (D-03). It exits non-zero otherwise,
so a silently-unrepaired wheel cannot reach CI green.

**Verdict, macOS arm64: self-contained.** 18.3 MB. maturin's repair copies both
dependencies and rewrites the load commands:

```
nodus/nodus.abi3.so       -> @loader_path/../nodus.dylibs/libgraphblas-856604cf.10.dylib
nodus.dylibs/libgraphblas -> @loader_path/libomp-432b8d15.dylib
```
Nothing else outside `/usr/lib`. **Not** verified on a second machine (none available).

A prerequisite had to be fixed first: `GRAPHBLAS_OPENMP=on` did not build at all.
It passes `SUITESPARSE_USE_STRICT=ON` so a missing OpenMP is fatal — but
`SuiteSparsePolicy.cmake` defaults `SUITESPARSE_USE_CUDA` to ON, and under STRICT a
*missing* CUDA toolkit is fatal too ("CUDA required for SuiteSparse but not found").
`build.rs` now passes `SUITESPARSE_USE_CUDA=OFF` and `SUITESPARSE_USE_FORTRAN=OFF`
explicitly, so `strict` means only "OpenMP must be real".

`MACOSX_DEPLOYMENT_TARGET` is pinned to 11.0 by the script (it was maturin's implicit
default before).

### 3.2 OpenMP collision (D-03's "never two runtimes") — **the test fails**

Reported plainly: with `GRAPHBLAS_OPENMP=on`, **nodus and PyTorch cannot share a process
unless PyTorch is imported first.** PyTorch ships its own `torch/lib/libomp.dylib`;
delocate gives ours the distinct install name `libomp-432b8d15.dylib`, so dyld loads
*both*, and LLVM's runtime detects the duplicate. Measured on macOS arm64, Python 3.12.14,
torch 2.14.0, libomp 23.1.2, one process per run:

| order | result |
|---|---|
| `import torch` … then `import nodus` + real query | 3/3 clean; two libomp images mapped; `threadpool_info()` lists both (torch's, 10 threads; ours, 14) |
| `import nodus` … then `import torch`, then a torch OpenMP region | **3/3 SIGSEGV**, preceded by `OMP: Error #15: Initializing libomp.dylib, but found libomp.dylib already initialized` |
| same, with `KMP_DUPLICATE_LIB_OK=TRUE` (the documented workaround) | **still SIGSEGV** |
| same, but merely importing `nodus` without opening a `Database` | **still SIGSEGV** — loading the dylib is enough |
| `GRAPHBLAS_OPENMP=off` wheel, either order | **clean**, no second runtime |

So D-03's "never two runtimes" is not a guideline we are meeting on macOS; it is a
constraint we currently violate whenever the OpenMP-on wheel meets any other libomp
consumer. The `torch-first` case surviving is luck about initialisation order, not a
property to rely on. What this does **not** say: nothing here was measured on Linux, where
PyTorch links `libgomp` and the two runtimes coexist far more happily — the Linux verdict
is unknown, not "fine".

Options, none yet chosen (a decision the owner should make):

1. **Ship `GRAPHBLAS_OPENMP=off` wheels** and keep OpenMP for source builds and the v1
   CLI. Measured to remove the collision entirely; costs the analytics parallelism D-18
   wants.
2. **Do not bundle libomp; link the one already in the process.** This is what D-03's
   "never two runtimes" actually implies, but there is no portable way to express it in a
   wheel, and it breaks the self-containment T-017 exists to provide.
3. Ship OpenMP-on and document "import nodus last". Unacceptable as a contract.

Recommendation: (1) for published wheels until someone measures Linux and finds otherwise.

### 3.3 Fork and Python multiprocessing (S-01) — decided

**What 10.5.1 provides.** `GxB_atfork_prepare`, `GxB_atfork_parent`, `GxB_atfork_child`
exist (`vendor/GraphBLAS/Source/atfork/`). `prepare` and `parent` are literally `{ ; }`.
`child` wipes the OpenMP locks and installs a malloc that returns `NULL` for every arena,
so a child that calls a `GrB_*` method gets `GrB_OUT_OF_MEMORY` rather than deadlocking.
That is the library saying: a forked child must not use GraphBLAS.

**What was measured.** On macOS arm64, using a wheel built *without* the guard, every fork
scenario passed: `os.fork()` then using the inherited database (OK), then opening a fresh
one (OK), `multiprocessing` `fork` pools with inherited and with per-worker databases (OK),
and a stress loop that forks with OpenMP worker threads still spinning (`KMP_BLOCKTIME`)
and then does heavy engine work in the child — **8/8 clean**. No crash, no hang was
provoked here. Linux, where `fork` is not the default start method but *is* what `joblib`
and `gunicorn` reach for, was not tested at all.

**Decision.** nodus supports the **`spawn`** start method, and refuses `fork` rather than
relying on an absence of evidence. The Python layer implements this: `nodus-py` records
`ENGINE_PID` — the pid in which a `Database` was first constructed — and every engine
entry point (`Database`, `WriteTxn` via its `t()`/`t_ref()` accessors, the
GraphBLAS-touching `Snapshot` methods, `Query.run`, `HyperEdgeQuery.run`, `import_hif`)
raises `nodus.ForkUnsafeError` when called from a different pid, with the fix in the
message.

Two deliberate narrowings, because refusing more than necessary is also a defect:

- it keys on *opening* the engine, not on importing the module, so the
  gunicorn/uvicorn `preload_app` shape — parent imports `nodus`, never touches it, forks
  workers that each open their own database — keeps working (verified);
- `NODUS_ALLOW_FORK=1` disables it, documented as unsupported.

Async callers use their runtime's blocking pool; GraphBLAS work is CPU-bound.

### 3.4 Linux wheels — **not built, recipe unexecuted** (workflow now written, still unrun: sec. 7)

Docker is not available in this environment (`docker info` fails), and Linux wheels cannot
be produced natively on macOS. The recipe below is written but **has never been run**:

```sh
docker run --rm -v "$PWD":/io -w /io quay.io/pypa/manylinux_2_28_x86_64 bash -c '
  yum install -y cmake3 &&   curl -sSf https://sh.rustup.rs | sh -s -- -y && . ~/.cargo/env &&   /opt/python/cp39-cp39/bin/pip install maturin &&   GRAPHBLAS_OPENMP=on PYTHON=/opt/python/cp39-cp39/bin/python     scripts/build-wheel.sh -o /io/wheels-linux'
auditwheel show wheels-linux/nodus-*.whl     # expect manylinux_2_28_x86_64
```
Expected differences from macOS, all unverified: the repair directory is `nodus.libs/`
rather than `nodus.dylibs/`; the bundled OpenMP runtime is gcc's `libgomp.so.1`;
`auditwheel` (not delocate) does the repair and will report the resulting platform tag.
`scripts/build-wheel.sh` already has the Linux branch of the verification, equally
unexecuted. Linux aarch64 likewise.

### 3.5 JIT-off audit (T-018, D-04)

The vendored build is `GRAPHBLAS_USE_JIT=OFF`, `GRAPHBLAS_COMPACT=OFF`. `build.rs` gained
`GRAPHBLAS_JIT=on` purely so a JIT-enabled library could be built beside it and compared;
it is not a shipping configuration. `scripts/jit-audit.c` benchmarks the operator set the
engine actually uses — the intersection of `build.rs`'s bindgen allow-list and the `ops::`
call sites in `nodus-core`/`nodus-algo` — against both libraries, same binary, best of 15,
macOS arm64, 14 threads, OpenMP on both sides (`JIT_C_CONTROL` 2 vs 4; the JIT-on run did
populate its kernel cache, so it really was JIT-ing).

**Verdict: 22 of 23 operators are within noise of each other (0.82–1.09× off/on); JIT-off
costs the engine nothing on its own operator set.** That is the expected result —
`COMPACT=OFF` precompiles the factory kernels for exactly these built-in semirings — and
it is now measured rather than assumed. The full table is in `docs/V0-SCAFFOLD-STATUS.md`
§33.

The single exception: `GrB_Matrix_reduce_Monoid` with `GrB_LOR_MONOID_BOOL` is **5.9×**
slower JIT-off (0.47 ms vs 0.08 ms, reproducible across two independent runs) on a
500k × 500k / 8M-nnz boolean matrix. It nominally trips the >2× rule, but the absolute
cost is under half a millisecond on a matrix far larger than any current call site's, and
the operator is used three times in the tree (degree-style row reductions). **Recorded,
not PreJIT-ed**: adding a PreJIT kernel means reintroducing generated kernel sources into
the build for 0.4 ms, which is a worse trade than the gap. Revisit if a profile ever shows
`matrix_reduce_to_vector` hot. No operator is dropped from the allow-list.

## 4. Targets and CI (T-003, Q-07)

Linux x86-64 (gcc and clang), Linux aarch64, macOS arm64. Windows deferred. Wheels are
built by `scripts/build-wheel.sh`, which fails the job if the wheel is not self-contained
(§3.1); the Linux half of that script has never run (§3.4). CI runs
ASan/UBSan on the C build, Miri on pure-Rust crates, TSan for the shared-read test, and
`cargo geiger` for the `unsafe` audit.

**T-087 is done; two corrections to the sentence this paragraph used to make.** It said "FFI
and the read-only container boundary are the only `unsafe` regions". That is incomplete:
`nodus-bench/src/meter.rs` is a third region (a `#[global_allocator]` and `libc::getrusage`,
neither of which is GraphBLAS FFI nor the container boundary), and `nodus-store/src/fsync.rs`
is FFI into **libc**, not GraphBLAS, with a completely different soundness argument (a file
descriptor's validity rather than a `GrB_*` handle's). The full audit -- 168 hand-written
`unsafe` blocks, 44 `unsafe fn`, 8 `unsafe impl`, each with the invariant that makes it sound
and what would break it -- is [`docs/unsafe-audit.md`](../unsafe-audit.md). **Miri cannot
cover any of the FFI**, which is by construction most of it; what Miri does and does not reach
is stated there, not implied.

**Sanitizers in CI, as built (`V0-SCAFFOLD-STATUS.md` §32).**
`.github/workflows/concurrency.yml` has two jobs, both thin wrappers around shell scripts
(the scripts are what was actually executed; the YAML has not been run — no runner was
available on the machine it was written on):

- `ci/hazard-probes.sh` runs the `crates/graphblas/tests/openmp_hazard.rs` probes
  **one process per test**, 5 iterations each, for `GRAPHBLAS_OPENMP=on` and `off`, plus
  the workspace suite serial and parallel; any signal death fails the job. This is
  §29.5's gate (b). **Red at `2499ffe` (2026-09-27, `V0-SCAFFOLD-STATUS.md` §36.5):** the
  `on` leg's 30 process-per-test runs and its serial suite all pass with zero signal deaths,
  but the **parallel** workspace suite fails in four `nodus-bench` tests that measure
  process-wide allocator deltas (one reports a *negative* heap total) — they cannot be correct
  under `cargo test --workspace` and are unrelated to concurrency, the guard, or GraphBLAS.
  Fix them, or mark them serial-only, before reading this job's result as a concurrency signal.
- `ci/sanitizers.sh <thread|address> <on|off>` runs TSan and ASan over the same probes and
  the two `nodus-core` concurrency tests. The **vendored C is instrumented too**, via
  `GRAPHBLAS_SANITIZE=thread|address`, which `crates/graphblas-sys/build.rs` turns into
  `CMAKE_C_FLAGS=-fsanitize=…`; a run against an uninstrumented `libgraphblas` would prove
  little. Two platform facts are baked in: for TSan the C is built
  `-fno-sanitize-link-runtime` with `-Wl,-undefined,dynamic_lookup` so the *only* runtime in
  the process is rustc's (two runtimes abort with "interceptors … loaded too late"), and the
  Rust side needs `-Zbuild-std` on nightly; for ASan that arrangement dies in dyld before
  `main` (the dylib's initialiser calls `__asan_init`), so ASan instruments the **C only**,
  with the Rust side plain and Apple's ASan runtime preloaded — it therefore covers
  GraphBLAS's allocations and accesses (where §29's double free lived) and not pure-Rust
  memory errors. Only macOS arm64 has actually been exercised.

  **Two bugs in this script were fixed 2026-09-27 (`V0-SCAFFOLD-STATUS.md` §36.2), and both
  made it report PASS while running nothing:** `run()` ended on a `tee`, so its exit status was
  always 0 and the `|| exit 1` after the build could never fire; and the TSan leg needs nightly
  while the script invoked a bare `cargo`, which on a machine whose default channel is `stable`
  failed at every step. The rc is now propagated, a non-zero test run fails the gate on its own,
  and the toolchain is resolved explicitly (`rustup which`, not `cargo +nightly` — the `cargo`
  on PATH may be Homebrew's, which rejects `+toolchain`; nightly `cargo` also needs `RUSTC` and
  PATH pointed at the same toolchain). Overridable with `CARGO`/`RUSTC`.

## 5. Public API hygiene (T-090) and Python packaging (T-094) — built

The `nodus` facade exposes **no GraphBLAS types**. The check is `crates/nodus/tests/
no_graphblas_in_api.rs`: it parses `crates/nodus/Cargo.toml` and the `cargo metadata`
graph and fails if `graphblas*` is a direct dependency of any kind, and it calls every public
type from a test crate that itself cannot see GraphBLAS. Engine failures are the opaque
`nodus::Error::Internal(String)`.

### Python package (`crates/nodus-py`)

- PyO3 **0.29** with `abi3-py39` (one wheel per platform for CPython >= 3.9), rust-numpy
  0.29, `maturin` (`pyproject.toml`: `manifest-path = "Cargo.toml"`, `module-name =
  "nodus"`; the Cargo lib is `nodus_py` because a lib named `nodus` would collide with the
  facade crate). `build.rs` calls `pyo3_build_config::add_extension_module_link_args()` so
  plain `cargo build --workspace` links the cdylib on macOS (`-undefined dynamic_lookup`);
  maturin passes the same flags itself. Dev loop: `maturin develop` then `pytest tests`.
- pyo3 0.25 was tried first and rejected by `cargo deny check advisories`
  (RUSTSEC-2026-0176/0177, fixed in 0.29). One new licence entered the graph:
  `target-lexicon` (build-time only, via `pyo3-build-config`) is `Apache-2.0 WITH
  LLVM-exception`. The exception only adds permissions to Apache-2.0; it was added to
  `deny.toml`/`about.toml` with a comment saying so, and is flagged in
  `docs/V0-SCAFFOLD-STATUS.md` §31 as a judgment call for the owner to confirm.
- **Zero-copy CSR export.** `Snapshot.csr(relation)` / `incidence_csr(hyper, role)` return
  a `CsrMatrix` whose `indptr`/`indices` are read-only `uint64` NumPy arrays created with
  `PyArray::borrow_from_array` over the engine's published `Ap`/`Ai` arenas, base object =
  the `CsrMatrix` (which holds the `Arc<Snapshot>`). The pytest suite proves it by
  comparing `arr.__array_interface__['data'][0]` with the Rust pointer from
  `_debug_data_ptrs()`. Zero-copy holds when the relation has one tombstone-free level --
  always, under the default `EveryCommit` policy; under `SizeTiered` with several levels a
  Rust merge runs once and `zero_copy` is `False` (the arrays are still Rust-owned, still
  read-only, no per-access copy). `to_scipy()` hands SciPy `int64` views of the same
  memory, but SciPy 1.18 re-casts them to `int32` when the shape fits (a copy on SciPy's
  side); the test prints, not asserts, that outcome.
- **HIF import.** `nodus.import_hif(db, path, hyper_relation="hif")`: staged validation
  (schema, then ids, then one committing transaction); `direction` becomes the role
  (default `"member"`), node `attrs` scalars become properties, the original id is kept in
  the `hif:id` column, edge `attrs` are counted and skipped (no per-hyperedge property
  store). Fixture: `crates/nodus-py/tests/fixtures/small.hif.json`.

### Wheel status (macOS arm64) — superseded by §3.1

Historic (2026-09-22): plain `maturin build --release` produced a 0.77 MB wheel that was
**not** self-contained (build-tree rpath), and `--auditwheel=repair` a 13.9 MB one that was
self-contained for `libgraphblas` but had no `libomp` to bundle because that build was
`GRAPHBLAS_USE_OPENMP=OFF`. Both facts still hold. T-017 closed this in §3.1/§3.2:
`scripts/build-wheel.sh` is the recipe, the OpenMP-on wheel bundles `libomp` too and is
verified self-contained, the PyTorch collision test **fails** on macOS, and Linux wheels
remain unbuilt for want of Docker.

## 7. CI matrix and Linux wheel workflows -- written, **not run on any runner**

**State this plainly:** `.github/workflows/ci.yml` and `.github/workflows/wheels.yml`, and the
Linux branch of `scripts/build-wheel.sh`, were written on a macOS machine with no GitHub runner
and no Docker. What was done: YAML checked with `actionlint` 1.7.12 (which also shellchecks the
`run:` blocks), the shell scripts checked with `shellcheck`, and the `readelf` NEEDED-parsing
expression tested on a sample line. What was **not** done: no job has executed, no manylinux
container was started, no Linux build of any kind was made, `auditwheel` never ran, and the
first-run behaviour of anything below is unobserved. Every action is pinned to a full commit SHA
(resolved with `git ls-remote`; `dtolnay/rust-toolchain` has only the moving `v1` tag, so its
SHA is that tag's commit and the toolchain is passed as an input). Expect first-run failures.
`ci/README.md` lists every job, what it gates, and how to run it locally.

- `ci.yml`: `test` (x86-64 gcc and clang, aarch64 gcc, macOS arm64; each with `GRAPHBLAS_OPENMP`
  on and off; build, clippy, tests parallel and serial), `deny`, `bindings`, `miri`
  (`ci/miri.sh`, the exact filters of `docs/unsafe-audit.md` 8.2), `asan` (`ci/sanitizers.sh`, on
  aarch64 Linux; macOS/x86-64 ASan and TSan stay in `concurrency.yml`). Clippy gates on `-D warnings` following the warning cleanup. `ubsan` adds
  vendored-C undefined-behaviour checks on macOS arm64 and both Linux architectures, OpenMP
  on and off (requiring the sanitizer support from `lane/ubsan-clippy`). The bindings test is skipped in the `test` legs and gated in its own job
  (macOS gates; Linux informational) because bindgen output is not known to be platform-stable.
  A `geiger` job (`ci/geiger.sh`, baseline `ci/geiger-baseline.json`) fails if the `nodus`
  facade gains `unsafe` or `nodus-algo` exceeds its baseline (9 unsafe expressions, the one
  block in `expand_rows.rs`; `unsafe-audit.md` 8.3 predates it and shows 0). The default Linux wheel also exercises CPU PyTorch in both import orders;
  these workflow additions remain unrun. Dependabot proposes weekly action SHA updates.
- `wheels.yml`: manylinux_2_28 x86_64 and aarch64 (native runners), `scripts/manylinux-build.sh`
  -> `scripts/build-wheel.sh` (`maturin --auditwheel=repair`, then an ELF check that every
  `DT_NEEDED` is a manylinux system library or inside `nodus.libs/`, no build-tree RPATH, libgomp
  present iff `GRAPHBLAS_OPENMP=on`) -> `ci/wheel-smoke.sh` (clean venv in `python:3.9-slim` and on
  the runner, import, mapped-OpenMP-runtime check, `pytest crates/nodus-py/tests`). Per D-03 and
  3.2 the **OpenMP-off wheel is the default artefact; the on wheel is an opt-in extra.** The on
  wheel is relabelled `nodus-<ver>+omp-...whl` (PEP 440 local version; `scripts/relabel-wheel.py`
  rewrites the dist-info and RECORD after the self-containment check); the off wheel keeps the
  clean name, so they can no longer collide. `ci/wheel-smoke.sh` checks the label matches the
  variant and that the off wheel carries no OpenMP runtime file, and `wheels.yml`'s
  `distinct-names` job fails on any duplicate filename. A `macos-wheel` job builds the macOS arm64
  off wheel through the unchanged macOS branch of `build-wheel.sh`. Whether Linux PyTorch (libgomp) coexists with the on wheel
  remains unmeasured (3.2).
