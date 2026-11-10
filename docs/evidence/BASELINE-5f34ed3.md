# EP-01 verification baseline at 5f34ed3

**Run date:** 2026-11-10

**Revision:** `5f34ed3dc191485f04bbd88273c3bc0f85be4b77`

**Result:** local engine baseline passes; Python development import has one
release-blocking linkage failure.

This is the current revision-specific evidence record. It does not replace the
historical audit in `docs/PLAN-STATUS.md` and does not imply results on a remote
runner.

## Provenance

- `Cargo.lock` SHA-256:
  `711268de3bf0427e3fa510d5ac5413729b973eef6375422e5647041aa0db6f74`.
- GraphBLAS submodule:
  `afbe9aaefe5df7632ca82b478d65d0f6c1e14db0`, tag `v10.5.1`.
- Linkage: vendored SuiteSparse:GraphBLAS 10.5.1, OpenMP off. A system
  GraphBLAS 10.5.1 was installed but not selected.
- Host: Apple arm64 `T6041`, macOS 27.0.1 build 26A434, Darwin 27.0.0.
- Rust: `rustc 1.99.1`, commit `58cf8f9c35b355199727627d07ae34a4e2846d67`,
  LLVM 23.1.3, host `aarch64-apple-darwin`.
- Cargo 1.99.1; Apple clang 21.0.0; CMake 4.4.5.
- Python suite: CPython 3.12.13, maturin 1.16.0, NumPy 2.5.4,
  SciPy 1.18.1, and pytest 9.2.0 in an isolated `/tmp` virtual environment.
- Policy tools: cargo-deny 0.20.2, cargo-about 0.9.2, and
  cargo-geiger 0.13.0.
- The checkout has no configured Git remote. No external runner result exists.

## Reproduction configuration

Rust commands used one isolated target directory and disabled incremental
compilation:

```sh
export CARGO_TARGET_DIR=target/baseline-macos-arm64-openmp-off
export CARGO_INCREMENTAL=0
export GRAPHBLAS_OPENMP=off

cargo build --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked -- \
  --skip generated_bindings_match_committed_snapshot
cargo test --workspace --locked -- \
  --test-threads=1 \
  --skip generated_bindings_match_committed_snapshot
cargo test -p graphblas-sys --locked \
  --test bindings_up_to_date \
  generated_bindings_match_committed_snapshot -- --exact
RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --locked
```

The Python build used a second isolated target directory:

```sh
uv venv --python 3.12 /tmp/nodus-baseline-venv
uv pip install --python /tmp/nodus-baseline-venv/bin/python \
  maturin==1.16.0 numpy==2.5.4 scipy==1.18.1 pytest==9.2.0
VIRTUAL_ENV=/tmp/nodus-baseline-venv \
  CARGO_TARGET_DIR=target/baseline-python-openmp-off \
  GRAPHBLAS_OPENMP=off \
  /tmp/nodus-baseline-venv/bin/maturin develop \
  --manifest-path crates/nodus-py/Cargo.toml --locked
/tmp/nodus-baseline-venv/bin/python -m pytest \
  crates/nodus-py/tests -q -p no:cacheprovider
```

The final command above reproduces the clean-import failure. This exact
build-tree workaround separated linkage from test behavior:

```sh
GRAPHBLAS_LIB="$PWD/target/baseline-python-openmp-off/debug/build/\
graphblas-sys-8ec17c489a7729bb/out/build"
DYLD_LIBRARY_PATH="$GRAPHBLAS_LIB" \
  /tmp/nodus-baseline-venv/bin/python -m pytest \
  crates/nodus-py/tests -q -p no:cacheprovider
```

## Passing local criteria

- Locked workspace metadata resolves offline.
- Workspace build and strict Clippy pass for all targets.
- Workspace tests pass in the default parallel mode. Expected ignored tests
  remain reported as ignored; long campaigns and hazard probes are not silently
  counted as executed.
- Workspace tests pass with one test thread.
- The generated GraphBLAS bindings match the committed snapshot.
- Rustdoc builds with warnings denied, and Rust doctests pass.
- With the build-tree GraphBLAS directory supplied to the dynamic loader, the
  Python suite passes: **109 passed in 1.13 seconds**.
- `scripts/check-api-guide.py` passes: 26 Rust and 27 Python blocks match their
  example files.
- `cargo deny check` passes advisories, bans, licences, and sources. It reports
  the allowed `shlex` duplicate and three unused licence allowances as warnings.
- `ci/check-notice.sh` passes and confirms `NOTICE` is current.
- `ci/geiger.sh` passes: the facade has zero unsafe use and `nodus-algo` stays
  within its baseline.
- Shell syntax checks for `ci/*.sh` and `scripts/*.sh` pass.
- `git diff --check` passes.

## Failing criteria and owners

### Python development import lacks a GraphBLAS runtime path

**Owner:** Python/release under EP-07. **Severity:** blocks claiming the README
development install or any wheel as self-contained.

`maturin develop` builds and installs the ABI3 extension, but a clean import
fails during pytest collection:

```text
ImportError: Library not loaded: @rpath/libgraphblas.10.dylib
```

`otool -L` confirms the dependency and the extension has no usable `LC_RPATH`.
The library exists only in the isolated Cargo build tree. Supplying that exact
directory with `DYLD_LIBRARY_PATH` makes all 109 Python tests pass, proving that
the observed failure is linkage/packaging rather than a Python test failure.

Reproduce with the Python commands above. The supported fix must be validated by
the repaired-wheel and clean-install workflow; a developer-only environment
variable is not a release fix.

### Formatting drift

**Owner:** maintainer. **Severity:** advisory; not a configured CI gate.

`cargo fmt --all -- --check` reports broad drift under rustfmt 1.99.1. This run
did not rewrite source. Formatting should be reconciled separately because a
bulk rewrite would obscure the evidence-only changes in Section A.

## Unexecuted and external criteria

- Linux x86-64 GCC and Clang, Linux arm64, macOS OpenMP on, and every remote CI
  leg are unexecuted. EP-06 owns runner evidence.
- Distributable wheels, clean wheel installs, other CPython versions, and
  PyTorch import-order checks are unexecuted. EP-07 owns them.
- Miri, ASan, UBSan, TSan, leak campaigns, and ignored hazard probes are outside
  this EP-01 run. EP-08 owns them.
- The 100,000-case checkpoint fuzz campaign, long SIGKILL campaign, and real
  datasets remain ignored or unexecuted and keep their documented commands.
- Windows, Node, and WebAssembly are not claimed preview configurations.

## Reconciliation with the historical audit

`docs/PLAN-STATUS.md` remains evidence for its named audit revision. Its Python
result of 107 passed and one stale ordered-predicate failure is not reused here.
At this revision the corrected suite has 109 passing tests once the dynamic
library is resolvable. The fresh Rust run also covers the post-audit GQL path,
pattern, shaping, write, kernel, and conformance work now present at HEAD.

The audit's fixed ordered-predicate expectation and pending-retirement
checkpoint issue remain closed by current tests. This report does not fold new
counts into the old audit totals or reinterpret historical prototype evidence.

## Baseline conclusion

EP-01's evidence package is complete for the one locally available
configuration. It separates a passing engine/test baseline from a failing
Python linkage path and from platforms and campaigns that were not run. The
developer-preview scope may use this local engine configuration, but it must not
claim a working clean Python install or supported durable artifact until the
named follow-up gates pass.
