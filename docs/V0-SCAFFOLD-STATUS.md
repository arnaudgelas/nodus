# v0 scaffold status (T-001, T-002, T-010, T-011, T-012)

**This is a status file for a subset of v0's scaffolding, not a decision record and not an
edit to `docs/PLAN.md` or `docs/design/*.md`.** Those remain authoritative; this file is
for whoever reconciles this branch with the plan afterward.

## 0. Owner override of the Phase P funding gate — record this plainly

`docs/PLAN.md` Part 0 requires **all five** of Phase P's exit criteria to be met before v0
starts. As of this branch (`v0-engine`, 2026-09-20):

- Criterion 1 (≥ 5 external users confirming the hypergraph-role model expresses something
  they can't do today) — **not met**.
- Criterion 2 (S-02/S-03/S-05/T-015-P decided) — **met** (T-015-P is done; S-02/S-03/S-05
  are the plan's stated defaults where "as decided by P" appears, but this branch does not
  independently verify P actually ran S-02/S-03/S-05 to completion beyond what's in
  `docs/phase-p-decision-records/`).
- Criterion 4 (≥ 30% of value in `mxm`/masked/LAGraph work) — **not independently verified
  by this branch**.
- Criterion 5 (users' mutation patterns known from evidence) — **not met** (follows from
  criterion 1 not being met).

**This is a deliberate, explicit owner override of that gate.** The owner was told plainly
this means sinking engineering time into v0 before the hypothesis is fully validated by
Phase P, and chose to proceed anyway. This file, and the top-level commit on this branch,
record that honestly. It is not this branch's job to relitigate that call — only to make
sure nobody later mistakes this scaffold's existence for evidence that the gate was
satisfied. It wasn't.

## 1. What's built (T-001)

A 7-crate Cargo workspace under `crates/`, matching
`docs/design/01-architecture-overview.md` §3 exactly:

| Crate | Status |
|---|---|
| `graphblas-sys` | Real: bindgen'd FFI over vendored SuiteSparse:GraphBLAS 10.5.1. See §3. |
| `graphblas` | Real (partial): `Context`, `Matrix<T>`/`Vector<T>`/`Scalar<T>` for `bool`/`f64`/`i64`, `new`/`set_element`/`wait`/`nvals`/`Drop`. Everything else in the design doc's crate table (ops, containers/D-33'' publication, descriptors, iterators, sparsity control) is **T-013, not built here.** |
| `nodus-core`, `nodus-store`, `nodus-algo`, `nodus`, `nodus-py` | Stubs: a `Cargo.toml` + a documented `lib.rs` with one placeholder public function each, so the workspace is real and `cargo build --workspace` succeeds. No actual logic — that's T-014 onward, out of scope here. |

Workspace `Cargo.toml`: `resolver = "2"`, `edition = "2021"` via `[workspace.package]`,
`publish = false` (nothing here is meant to ship to crates.io yet), and
`[workspace.lints]` denying `unsafe_op_in_unsafe_fn` and warning on `missing_docs` and
`clippy::undocumented_unsafe_blocks` — chosen because this workspace is FFI-heavy from day
one and every `unsafe` block in `graphblas`'s safe core carries a `// SAFETY:` comment
explaining the invariant it relies on.

## 2. Licence gate (T-002)

- `deny.toml`: `cargo-deny` restricted to exactly the D-01 allow-list — Apache-2.0, MIT,
  BSD-2-Clause, BSD-3-Clause, Zlib, ISC, MPL-2.0, OLDAP-2.8 (SPDX id for "OpenLDAP"),
  Unlicense — plus `Unicode-3.0`, needed because `unicode-ident` (a transitive build-time
  dependency of `bindgen`, itself only used by `graphblas-sys`'s `build.rs`) uses it; it's
  OSI-approved and permissive, so it meets the same bar as D-01's list even though D-01
  didn't anticipate it by name. `sources.unknown-registry`/`unknown-git` tightened from
  `warn` to `deny` (no unvetted registries/git deps without an explicit `allow-git` entry).
- `about.toml` / `about.hbs`: `cargo-about` config (same allow-list) and a template that
  renders a third-party notice document, for the eventual NOTICE file. The vendored C
  sources under `vendor/GraphBLAS` (Apache-2.0, see its own `LICENSE`) are **not** covered
  by `cargo about`'s crate-graph scan (it only sees Cargo dependencies) — combining that
  with the Rust-side notices into one NOTICE file is not done here.
- **Tools installed and actually run this session** (were not preinstalled):
  `bindgen-cli 0.73.2`†, `cargo-deny 0.20.2`, `cargo-about 0.9.2` (via
  `cargo install --locked`, the last needing `--features cli`).

  † `graphblas-sys`'s `build.rs` uses the `bindgen` *library* crate (`0.71`, per
  `Cargo.toml`), not the CLI; `bindgen-cli` was installed only so bindings could be
  regenerated/inspected by hand during development.

### Verification actually run

```
$ cargo deny check
...
advisories ok, bans ok, licenses ok, sources ok
```

(One informational `warn`-level note: `shlex` appears at two versions, 1.3.0 and 2.0.1,
pulled in by `bindgen` and `cc`/`cmake` respectively — not a licence or ban failure.)

```
$ cargo about generate about.hbs -o /tmp/NOTICE_test
```
produced a 1104-line notice document covering 32 Apache-2.0, 2 MIT, 1 BSD-3-Clause,
1 ISC, and 1 Unicode-3.0 crate — confirms the config and template actually execute
end-to-end, not just parse.

### Acceptance test (per the plan): does the gate catch a CC BY-NC dependency?

Done on this branch, then reverted, exactly as instructed:

```
$ cargo add suitesparse_graphblas_sys   # (in crates/nodus-core; real crates.io GraphBLAS
                                         #  bindings, CC-BY-NC-4.0 -- the exact crate D-01
                                         #  says to avoid)
$ cargo deny check licenses
error[rejected]: failed to satisfy license requirements
   ...
33 │ license = "CC-BY-NC-4.0"
   │            ━━━━━━━━━━━━
   │            rejected: license is not explicitly allowed
   ├ suitesparse_graphblas_sys v0.4.4
     └── nodus-core v0.0.0
...
licenses FAILED
```

Then reverted (`git checkout -- crates/nodus-core/Cargo.toml Cargo.lock`) and confirmed
`cargo deny check licenses` returns to `licenses ok`. The gate demonstrably catches the
exact problem it exists for.

## 3. `graphblas-sys` vendoring decision (T-010)

**Decision: real submodule vendoring (the plan's stated preference, D-04) — not the
system-Homebrew fallback.** The fallback exists (see below) but is not the default.

The task instructions predicted the standalone GraphBLAS clone might be "impractically
slow/large" and told me to check before forcing it. Checked, in this environment:

- `git clone --depth 1 --branch v10.5.1 https://github.com/DrTimothyAldenDavis/GraphBLAS.git`
  — **3.0 seconds, 92 MB.** Not slow, not large.
- A full CMake build (`GRAPHBLAS_USE_JIT=OFF`, `GRAPHBLAS_COMPACT=OFF`,
  `GRAPHBLAS_USE_OPENMP=OFF`, Release, `-j14` on this 14-core machine) — **completed in
  under two minutes** (timed sampling: 80% done at 45s, fully linked well under 2 minutes
  total). This machine has no OpenMP toolchain available (CMake warns and proceeds;
  GraphBLAS builds single-threaded-safe per its own warning text about `GrB_wait`
  correctness without OpenMP — noted as a real limitation, see §6).

Given that, there was no honest reason to fall back to the system feature as the default.
The submodule is vendored at `vendor/GraphBLAS`, pinned via `.gitmodules` to
`branch = v10.5.1` with `shallow = true`, and its checked-out commit
(`afbe9aaefe5df7632ca82b478d65d0f6c1e14db0`) is the exact commit tag `v10.5.1` resolves to
in the upstream repo.

`crates/graphblas-sys/build.rs`:
- Default (no features): asserts the submodule is checked out, then drives it through
  `cmake::Config` with `GRAPHBLAS_USE_JIT=OFF`, `GRAPHBLAS_COMPACT=OFF`,
  `GRAPHBLAS_USE_OPENMP=OFF`, `BUILD_SHARED_LIBS=ON`, Release profile, links the resulting
  `libgraphblas.dylib`, and adds an rpath so tests find it without a manual
  `DYLD_LIBRARY_PATH` export.
- `system` feature: skips all of that and links the Homebrew install directly (headers at
  `/opt/homebrew/Cellar/suite-sparse/7.14.1/include/suitesparse/GraphBLAS.h`, lib at
  `/opt/homebrew/Cellar/suite-sparse/7.14.1/lib/libgraphblas.10.5.1.dylib`, both confirmed
  present at the exact 10.5.1 version this session) — kept as an escape hatch for
  environments without a fast submodule clone/CMake toolchain (CI images, sandboxes),
  configurable via `GRAPHBLAS_SYSTEM_INCLUDE`/`GRAPHBLAS_SYSTEM_LIB` env vars.
- Either way, `bindgen` runs over `wrapper.h` (`#include "GraphBLAS.h"`) with an **explicit
  allow-list** (types, functions, and `#define`/enum constants) covering only what T-012's
  safe core needs right now — not the whole header. See the allow-list itself in
  `build.rs` for the exact symbol list; it is intentionally narrow (T-013 widens it).

## 4. Bindings commit + diff check (T-011)

- `crates/graphblas-sys/src/bindings_generated.rs` is committed: a snapshot of the
  allow-listed bindgen output, generated via
  `GRAPHBLAS_SYS_UPDATE_BINDINGS=1 cargo build -p graphblas-sys`. It is **not** what
  `lib.rs` actually compiles against (that's always the fresh `$OUT_DIR/bindings.rs`, so a
  stale commit never breaks the build) — it exists so there's something stable to diff and
  review across GraphBLAS/bindgen version bumps.
- `crates/graphblas-sys/tests/bindings_up_to_date.rs`: an actual `#[test]` (not just a
  script) that regenerates bindings via the normal build and diffs them (ignoring only
  bindgen's timestamped header comment) against the committed snapshot. Run and passing —
  see §5.

## 5. Safe core (T-012)

`crates/graphblas/src/lib.rs`:
- `Context` (D-18 in miniature): guarantees `GrB_init(GrB_NONBLOCKING)` has run exactly
  once for the process, via `std::sync::Once`. Per-thread `GxB_Context`
  creation/engage/disengage and `NTHREADS`/`CHUNK` tuning are **not** implemented — that's
  T-013 (or later); this is enough for `Context::new()`/`Matrix::new(&ctx, ...)` to work.
  Deliberately never calls `GrB_finalize` (see the doc comment on `ensure_init` for why:
  v0 has exactly one engine per process and no defined shutdown sequence yet).
- `GraphBlasType` trait mapping `bool`/`f64`/`i64` to their `GrB_Type` and
  `setElement`/type-specific FFI calls. Only these three types — T-013 widens this to the
  full built-in type set and eventually user-defined types.
- `Matrix<T>`, `Vector<T>`, `Scalar<T>`: `new`, `set_element` (matrix only, T-012's
  required surface), `wait`, `nvals`/`size`/`nrows`/`ncols`, and `Drop` (frees the
  underlying handle, guarded against double-free via a null check). `unsafe impl Send`
  for all three, with the reasoning written in each struct's doc comment (an opaque owned
  GraphBLAS handle is safe to move to another thread as long as it isn't accessed
  concurrently from two threads at once — which owning it uniquely, per Rust's aliasing
  rules, already guarantees). **Not `Sync`** — concurrent shared access is a different
  question (the one T-015-P actually tested, for *read-only published* matrices via the
  D-33'' container mechanism, not for owned/mutable ones as built here) and out of scope
  for this skeleton.
- Every `unsafe` block carries a `// SAFETY:` comment (enforced as a warn-level lint by the
  workspace's `clippy::undocumented_unsafe_blocks`).
- No D-33'' container/read-only publication logic yet — that's explicitly T-019''
  territory per the plan, not T-012. This crate's `Matrix<T>` is the writer-side "owned,
  mutable" object the design doc describes; publishing it read-only via
  `GxB_unload_Matrix_into_Container`/`GxB_load_Matrix_from_Container` is future work.

### Tests actually run (not just written)

```
$ cargo test --workspace
...
running 4 tests   (graphblas unit tests: matrix new/set/wait/nvals roundtrip,
                    overwrite-same-element dedup, vector new/size/wait, scalar new/drop)
test result: ok. 4 passed; 0 failed
...
running 1 test    (graphblas integration test: matrix_ffi_roundtrip.rs)
test create_matrix_set_elements_wait_and_check_nnz_via_raw_ffi ... ok
...
running 1 test    (graphblas-sys: bindings_up_to_date.rs)
test generated_bindings_match_committed_snapshot ... ok
...
```
The integration test (`crates/graphblas/tests/matrix_ffi_roundtrip.rs`) creates a
100x100 `Matrix<bool>`, sets 4 elements, waits, and checks `nvals()` both through the safe
API and by calling `graphblas_sys::GrB_Matrix_nvals` directly on the same raw handle — a
real cross-check against the actual linked GraphBLAS library, not just the wrapper's own
bookkeeping.

## 6. What T-013 onward still needs (non-exhaustive, from what became visible while
   building this scaffold)

- The D-33'' read-only container publication path itself (T-019''): none of
  `GxB_Container`, `GxB_Vector_load`/`unload`, `GxB_load_Matrix_from_Container`, or
  `GxB_SPARSITY_CONTROL` are wired into the safe core yet, even though they're bound in
  `graphblas-sys` and allow-listed in `build.rs`. This scaffold stops at the writer-side
  owned matrix.
- `GxB_HYPER_HASH`'s `GrB_Scalar` set path (per T015P-REPORT.md's correction) is bound at
  the FFI layer (`GrB_Global_set_Scalar`, `GrB_Scalar_setElement_INT64`) but has no safe
  wrapper yet.
- `mxm`/`mxv`/`vxm` are bound in `graphblas-sys` but have no safe wrapper (need
  `GrB_Semiring`/`GrB_Monoid`/`GrB_BinaryOp` plumbing first — those types are allow-listed
  but not yet exposed with any built-in constants, since T-012 didn't need them).
- No OpenMP: this build environment lacks it, so the vendored build was configured with
  `GRAPHBLAS_USE_OPENMP=OFF`. Per GraphBLAS's own CMake warning, this means
  `GrB_wait`'s thread-safety story (the `#pragma omp flush` it normally relies on) becomes
  the caller's responsibility. T-015 (the plan's remaining Rust-side TSan re-run) and any
  real concurrency work in `graphblas`/`nodus-core` need to either get OpenMP into the
  vendored build on real target platforms or explicitly account for this.
- `nodus-core`/`nodus-store`/`nodus-algo`/`nodus`/`nodus-py` are placeholders only; T-014
  onward is where real content starts.
- The `cargo-about` + vendored-C-sources NOTICE combination (noted in §2) isn't wired up.
- No CI wiring (T-003, explicitly out of scope here) — the verification in this file was
  all run manually, once, in this session.

## 7. Corrections to the plan's T-010–T-012 text found while doing this work

- The plan's/task's framing anticipated the standalone GraphBLAS clone might be
  "impractically slow/large" as the likely reason to fall back to `system`. In this
  environment it was neither (3s/92MB clone, <2min build on 14 cores) — the real
  vendoring path in D-04 is not just a nice-to-have here, it's fully practical, and this
  branch uses it as the default rather than defaulting to the `system` fallback.
- `GrB_init`'s `mode` parameter and `GrB_wait`'s `waitmode` parameter are both raw `c_int`
  in the real generated bindings (bindgen emits the corresponding enums, `GrB_Mode` and
  `GrB_WaitMode`, as separate Rust `enum` types with `Rust`-style non-`#[repr]` variants,
  *not* as `i32` constants) — every call site needs an explicit `as i32`/`as
  std::os::raw::c_int` cast from the enum to the function's actual parameter type. Neither
  `docs/design/03-topology-storage.md` nor `T015P-REPORT.md` mentions this because their C
  harness calls these functions from C, where the implicit enum-to-int conversion is
  automatic; it is not automatic from Rust through bindgen's default enum style, and this
  is exactly the kind of mechanical friction T-012's `check()`/wrapper functions exist to
  absorb once, rather than at every call site in `nodus-core`/`nodus-algo` later.
- `GrB_Info`, `GrB_Mode`, and `GrB_WaitMode` bindgen output as Rust `enum`s whose variants
  are namespaced under the enum (e.g. `ffi::GrB_Info::GrB_SUCCESS`, not a flat
  `ffi::GrB_SUCCESS`/`ffi::GrB_Info_GrB_SUCCESS` constant) with `default_enum_style: Rust`.
  Worth stating explicitly for whoever writes T-013's op wrappers, since the plan's prose
  (reasonably) doesn't distinguish "the C enum constant" from "the bindgen-emitted Rust
  path to it."
- No other corrections beyond T015P-REPORT.md's own (D-33'' container mechanics,
  `GxB_HYPER_HASH`'s `GrB_Scalar` path) were needed — this scaffold didn't touch enough of
  the API surface to find more.
