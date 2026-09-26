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
  compiler at runtime). T-018 audits every allow-listed semiring/op JIT-off vs JIT-on;
  any > 2× gap gets a PreJIT kernel or is dropped from the allow-list.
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

## 3. OpenMP runtime policy (D-03, T-017, S-01)

| Artefact | Runtime |
|---|---|
| Library builds (Rust crate, Python wheel) | **dynamic** `libomp` (clang/macOS) or `libgomp` (gcc/Linux), bundled into wheels via auditwheel/delocate the way `python-suitesparse-graphblas` does |
| CLI binary (v1) | static `libomp` |
| Never | two OpenMP runtimes in one process |

- Wheel test (T-017): import nodus with NumPy **and** PyTorch already loaded in the same
  process — the collision that reviewers predicted — and pass.
- Fork safety (S-01): `GxB_atfork_*` hooks; Python `multiprocessing` start method
  **`spawn`** documented as the supported mode.
- Async callers use their runtime's blocking pool; GraphBLAS work is CPU-bound and
  documented as such.

## 4. Targets and CI (T-003, Q-07)

Linux x86-64 (gcc and clang), Linux aarch64, macOS arm64. Windows deferred. CI runs
ASan/UBSan on the C build, Miri on pure-Rust crates, TSan for the shared-read test, and
`cargo geiger` for the `unsafe` audit (T-087: FFI and the read-only container boundary
are the only `unsafe` regions).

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

### Wheel status (macOS arm64)

Two outcomes, both measured (`docs/V0-SCAFFOLD-STATUS.md` §31 has the raw output):

- **`maturin build --release` (default): builds, not self-contained.** 0.77 MB wheel; the
  extension links `@rpath/libgraphblas.10.dylib` and the only rpath is the Cargo build tree
  (`graphblas-sys/build.rs` emits `-Wl,-rpath,<target>/.../out/build`). It imports on the
  machine that built it and on no other. `delocate-listdeps` cannot even resolve the
  dependency because the wheel carries no usable search path.
- **`maturin build --release --auditwheel=repair`: builds, self-contained for
  `libgraphblas`.** 13.9 MB wheel; maturin copies `libgraphblas.10.5.1.dylib` to
  `nodus.dylibs/libgraphblas-<hash>.10.dylib` and rewrites the load command to
  `@loader_path/../nodus.dylibs/…`. Verified by installing into a fresh venv and importing
  with `DYLD_PRINT_LIBRARIES=1`: the bundled copy is the one loaded.

What T-017 still owns: make `--auditwheel=repair` the CI default (or run `delocate-wheel`
separately); the OpenMP runtime decision -- this build is `GRAPHBLAS_USE_OPENMP=OFF`, so
there is no `libomp` to bundle *today* and the NumPy+PyTorch collision test of §3 is not yet
meaningful; Linux wheels via auditwheel; and the `MACOSX_DEPLOYMENT_TARGET` (maturin
defaulted to 11.0, while the Homebrew Rust std objects are built for 26.0 -- the linker warns
but links).
