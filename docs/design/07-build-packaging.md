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
- OpenMP absent → **build error with instructions**, not a silent serial build.
  `no-openmp` feature exists for CI only; `system` feature links a distro GraphBLAS.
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

## 5. Public API hygiene (T-090)

The `nodus` facade exposes **no GraphBLAS types**; a compile-time check enforces it.
Python (`nodus-py`, PyO3/maturin) exposes zero-copy SciPy CSR export of relation and
incidence matrices and HIF/HyperNetX import.
