#!/usr/bin/env bash
#
# §29.5 gate (a): TSan / ASan over the unguarded hazard probes and the two
# `nodus-core` concurrency tests, one test per process.
#
#   usage: ci/sanitizers.sh <thread|address|undefined> <on|off>
#
# `GRAPHBLAS_SANITIZE` makes `graphblas-sys`'s build script pass `-fsanitize=<san>`
# to the vendored GraphBLAS CMake build, so the C half is instrumented too (a run
# against an uninstrumented libgraphblas would prove very little). What the Rust
# half does differs per sanitizer -- see the RUSTFLAGS block below.
#
# The OpenMP runtime (Homebrew libomp / libgomp) is never instrumented, so reports
# rooted only in it are expected noise. The classifier at the bottom separates
# reports whose stacks name OUR source files from those that do not.
#
# This script is the tested artefact; .github/workflows/concurrency.yml calls it.

set -uo pipefail

SAN="${1:?usage: ci/sanitizers.sh <thread|address|undefined> <on|off>}"
OMP="${2:?usage: ci/sanitizers.sh <thread|address|undefined> <on|off>}"

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT" || exit 1

HOST_TARGET="$(rustc -vV | awk '/^host:/ {print $2}')"
OUT="${SAN_OUT_DIR:-$REPO_ROOT/target-san-out/$SAN-$OMP}"
mkdir -p "$OUT"

export CARGO_TARGET_DIR="$REPO_ROOT/target-san-$SAN-$OMP"
export GRAPHBLAS_SANITIZE="$SAN"
export GRAPHBLAS_OPENMP="$OMP"
# TSan: instrument both halves (one runtime, rustc's, supplied by the executable).
# ASan on macOS: the instrumented dylib's module initialiser needs `__asan_init`
# resolved *at load time*, which `-fno-sanitize-link-runtime` cannot provide from an
# executable that is itself only linked against rustc's runtime -- the process dies in
# dyld before `main`. So for ASan the C keeps its own Apple runtime and the **Rust side
# is left uninstrumented**: the run covers every allocation and access made by the
# vendored GraphBLAS C (which is where §29's double free lived and where a container
# lifecycle bug would show), and does NOT cover pure-Rust memory errors.
if [ "$SAN" = thread ]; then
  export RUSTFLAGS="-Zsanitizer=$SAN -Cdebuginfo=1"
else
  export RUSTFLAGS="-Cdebuginfo=1"
fi
export HAZARD_NNZ="${HAZARD_NNZ:-200}"
export HAZARD_ROUNDS="${HAZARD_ROUNDS:-5000}"
export RUST_BACKTRACE=1
if [ "$SAN" = thread ]; then
  export TSAN_OPTIONS="${TSAN_OPTIONS:-halt_on_error=0 second_deadlock_stack=1}"
elif [ "$SAN" = undefined ]; then
  # Report-and-continue with stacks. Suppressions (vendored-C only) live in
  # ci/ubsan.supp; empty/missing file is fine.
  export UBSAN_OPTIONS="${UBSAN_OPTIONS:-print_stacktrace=1 halt_on_error=0 suppressions=$REPO_ROOT/ci/ubsan.supp}"
else
  export ASAN_OPTIONS="${ASAN_OPTIONS:-detect_leaks=0 abort_on_error=0}"
fi

# §36: the TSan leg needs nightly (`-Zsanitizer`, `-Zbuild-std`). The script used to
# call a bare `cargo`, which works only if nightly happens to be the active toolchain;
# on a fresh checkout with `stable` as the default every run died with "the `-Z` flag is
# only accepted on the nightly channel" -- and, because of the `run` bug fixed above,
# still printed PASS. Resolve the binaries explicitly instead of depending on the
# ambient default. Note `+nightly` is NOT usable here: on this machine the `cargo` on
# PATH is Homebrew's, not the rustup shim, and it rejects `+toolchain` directives
# ("no such command: `+nightly`"). `rustup which` gives a real path that works either
# way. Set `CARGO`/`RUSTC` in the environment to override.
CARGO="${CARGO:-cargo}"
RUSTC_BIN="${RUSTC:-rustc}"
if [ "$SAN" = thread ] && [ -z "${CARGO:-}" -o "${CARGO:-cargo}" = cargo ]; then
  if command -v rustup >/dev/null 2>&1 && rustup which --toolchain nightly cargo >/dev/null 2>&1; then
    CARGO="$(rustup which --toolchain nightly cargo)"
    RUSTC_BIN="$(rustup which --toolchain nightly rustc)"
    # Nightly cargo still resolves `rustc` off PATH, which here is Homebrew's stable
    # ("the option `Z` is only accepted on the nightly compiler"). Put nightly's whole
    # bin directory first so cargo, rustc and rustdoc all come from one toolchain.
    PATH="$(dirname "$CARGO"):$PATH"
    export PATH RUSTC="$RUSTC_BIN"
  fi
fi
HOST_TARGET="$("$RUSTC_BIN" -vV | awk '/^host:/ {print $2}')"
echo "cargo: $CARGO ($("$CARGO" --version 2>&1 | head -1)); rustc: $RUSTC_BIN" | tee -a "$OUT/summary.txt"

# macOS: the vendored dylib is itself sanitizer-instrumented, so it pulls in Apple
# clang's own runtime at load time and the Rust runtime then reports "Interceptors are
# not working ... loaded too late (e.g. via dlopen)". Forcing the Rust runtime in first
# via DYLD_INSERT_LIBRARIES is the documented remedy (the abort message itself says so).
if [ "$(uname -s)" = Darwin ]; then
  RT_DIR="$("$RUSTC_BIN" --print sysroot)/lib/rustlib/$HOST_TARGET/lib"
  case "$SAN" in
    thread)  RT="$(echo "$RT_DIR"/librustc-*_rt.tsan.dylib)" ;;
    undefined) RT="" ;;  # C keeps Apple's own UBSan runtime; nothing to preload
    address) RT="$(echo "$(dirname "$(xcrun --find clang)")"/../lib/clang/*/lib/darwin/libclang_rt.asan_osx_dynamic.dylib)" ;;
  esac
  if [ -f "$RT" ]; then
    export DYLD_INSERT_LIBRARIES="$RT"
    echo "DYLD_INSERT_LIBRARIES=$RT" | tee -a "$OUT/summary.txt"
  fi
fi

if [ "$SAN" = thread ]; then BUILD_STD="-Zbuild-std"; else BUILD_STD=""; fi

PROBES=(
  counter_24000_independent_matrices_no_lifecycle
  lifecycle_vs_unrelated_readers_unguarded
  lifecycle_vs_readers_of_superseded_generation_unguarded
)
if grep -q 'fn lifecycle_vs_readers_of_superseded_generation_guarded' \
     crates/graphblas/tests/openmp_hazard.rs 2>/dev/null; then
  PROBES+=(lifecycle_vs_readers_of_superseded_generation_guarded)
fi
CORE_TESTS=(
  snapshot::tests::readers_share_one_arc_snapshot_concurrent_graphblas_accessors_are_correct
  snapshot::tests::concurrent_first_column_reads_build_each_transpose_once_with_correct_results
)

RUN_RC=0
run() { # run <label> <cargo test args...>
  local label="$1"; shift
  # -Zbuild-std (TSan only): nightly refuses to link sanitizer-instrumented crates
  # against an uninstrumented prebuilt std ("mixing -Zsanitizer will cause an ABI
  # mismatch"), and an instrumented std is what we want anyway.
  "$CARGO" test $BUILD_STD --target "$HOST_TARGET" "$@" > "$OUT/$label.log" 2>&1
  local rc=$?
  local reports
  reports=$(grep -c 'WARNING: ThreadSanitizer\|ERROR: AddressSanitizer\|runtime error:' "$OUT/$label.log")
  printf 'rc=%-4s reports=%-3s %s\n' "$rc" "$reports" "$label" | tee -a "$OUT/summary.txt"
  # §36: `run` used to end on the `tee`, so its own exit status was always 0 and
  # `run build-only ... || exit 1` below could never fire. A `cargo test` that failed
  # to even *build* (on this machine: `cargo -Zbuild-std` under the default `stable`
  # toolchain -- "the `-Z` flag is only accepted on the nightly channel") then printed
  # `rc=101 reports=0` for every line and the script ended with "PASS". A gate that
  # passes when nothing ran is worse than no gate, so the rc is now propagated.
  RUN_RC=$rc
  return $rc
}

run build-only -p graphblas -p nodus-core --no-run || { cat "$OUT/build-only.log"; exit 1; }
FAILED=0
for t in "${PROBES[@]}"; do
  run "probe-$t" -p graphblas --test openmp_hazard -- --ignored --exact "$t" --nocapture || FAILED=$((FAILED+1))
done
for t in "${CORE_TESTS[@]}"; do
  run "core-${t##*::}" -p nodus-core --lib -- --exact "$t" --nocapture || FAILED=$((FAILED+1))
done

# --- classification -------------------------------------------------------
# A report is "ours" if any frame in it names one of OUR source files. TSan/ASan
# print the *basename* of a Rust source file (openmp_hazard.rs, snapshot.rs,
# level.rs, ...), never a crates/ path, so match on those names -- the first
# version of this classifier matched `crates/...` and therefore reported "none"
# for a report whose stack was half our own frames. Everything not matching is
# engine- or runtime-internal (libgraphblas C, libomp, libsystem, std).
OUR_FILES='openmp_hazard\.rs|matrix_ffi_roundtrip\.rs|container\.rs|level\.rs|relation\.rs|hyper_relation\.rs|snapshot\.rs|traversal\.rs|columns\.rs|live_view\.rs|analytics\.rs|comembership\.rs|crates/(nodus|graphblas)'
OURS=0
for f in "$OUT"/*.log; do
  if grep -nE "^ +#[0-9]+ .*($OUR_FILES)" "$f" | grep -q .; then
    if grep -qE 'WARNING: ThreadSanitizer|ERROR: AddressSanitizer|runtime error:' "$f"; then
      echo "report with our frames in: $f" | tee -a "$OUT/summary.txt"
      OURS=1
    fi
  fi
done

echo "--- $SAN / OpenMP=$OMP: reports whose stacks name our code: $([ $OURS -eq 1 ] && echo YES || echo none)" \
  | tee -a "$OUT/summary.txt"
echo "--- $SAN / OpenMP=$OMP: test runs with a non-zero exit code: $FAILED" | tee -a "$OUT/summary.txt"
[ "$OURS" -eq 0 ] || exit 1
# UBSan: every unsuppressed `runtime error:` fails the gate, wherever it is rooted
# (vendored findings must be justified in ci/ubsan.supp, not ignored by the classifier).
if [ "$SAN" = undefined ] && grep -l 'runtime error:' "$OUT"/*.log 2>/dev/null | grep -q .; then
  echo "UBSan runtime errors in: $(grep -l 'runtime error:' "$OUT"/*.log | tr '\n' ' ')" | tee -a "$OUT/summary.txt"
  exit 1
fi
# §36: a sanitizer abort (or a plain test failure) is a gate failure even when the
# classifier finds no frame of ours -- see the `run` comment above.
[ "$FAILED" -eq 0 ] || exit 1
echo "sanitizer gate ($SAN, OpenMP=$OMP): PASS"
