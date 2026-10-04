# Lane ubsan-clippy

## UBSan (`GRAPHBLAS_SANITIZE=undefined`, `ci/sanitizers.sh undefined <on|off>`)

Configuration (macOS): C-only instrumentation, same as ASan (§32.1 item 2). rustc ships no UBSan
runtime, so there is nothing to share: the vendored dylib links Apple's
`libclang_rt.ubsan_osx_dynamic.dylib` itself (`otool -L` confirms), no `DYLD_INSERT_LIBRARIES`,
no `-fno-sanitize-link-runtime`, Rust side uninstrumented, no `-Zbuild-std`/nightly. Fortran off as
for the other sanitizers. `UBSAN_OPTIONS=print_stacktrace=1 halt_on_error=0 suppressions=ci/ubsan.supp`.
The gate fails on any `runtime error:` in any log (classifier-independent), so a vendored finding
must be listed in `ci/ubsan.supp` with justification here. `ci/ubsan.supp` is currently empty.

| Run | Scope | Result |
|---|---|---|
| ci/sanitizers.sh undefined off | 4 openmp_hazard probes + 2 nodus-core concurrency tests | PASS, 0 reports |
| ci/sanitizers.sh undefined on  | same | PASS, 0 reports |
| cargo test -p graphblas -p nodus-core (OpenMP off / on) | 171 tests each | 171 pass, 0 reports |
| cargo test -p nodus-store -p nodus-algo -p nodus-oracle (OpenMP on) | 106 tests | 106 pass, 0 reports |

No findings in vendored SuiteSparse, so no suppressions. Not run under UBSan: nodus-bench, nodus
facade, nodus-py (disk was exhausted by the swarm; a full `--workspace` build needs a second ~1.5 GB
GraphBLAS build because of feature unification). Caveat: only GraphBLAS code paths these tests reach
are covered (no JIT, no generic-kernel fuzzing).

## Clippy

Before: 12 reported sites (build.rs 4 `&PathBuf`; graphblas lib.rs `undocumented_unsafe_blocks`
x4 (one macro site, comment sat above `let info =` instead of the `unsafe`); bindgen output
unsafe block in graphblas-sys; matrix_ffi_roundtrip.rs unsafe without SAFETY; nodus-bench report.rs
items after test module; nodus-py PyTimestamp `clone_on_copy`; the `&PathBuf` count in
graphblas lib.rs from the brief did not reproduce on this clippy). After: 0.
Fixes: `&Path` params; SAFETY comment moved/added; `#![allow(clippy::undocumented_unsafe_blocks)]`
on generated bindings only; tests module moved to end of report.rs; crate-level
`#![allow(clippy::clone_on_copy)]` in nodus-py (pyo3 `from_py_object` expansion; the lint fires on
the attribute and an item-level allow does not suppress it).

`cargo clippy --workspace --all-targets -- -D warnings` is clean (clippy 1.99.0).
CI flip (lane/ci workflow): change the clippy step's command to
`cargo clippy --workspace --all-targets -- -D warnings`.

## cargo doc

`cargo doc --workspace --no-deps` had 32 warnings (private_intra_doc_links incl. `connected_components`,
unresolved links, `level[1]` parsed as link). Fixed by dropping link brackets (or escaping) on the
flagged lines; docs-only. Now 0 warnings.

## Gates

`cargo test --workspace -- --test-threads=1` pass; `cargo deny check` ok; ci/sanitizers.sh
thread off and address off PASS (on-variants not re-run for those two).
