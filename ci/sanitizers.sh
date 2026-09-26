#!/usr/bin/env bash
#
# §29.5 gate (a): TSan / ASan over the unguarded hazard probes and the two
# `nodus-core` concurrency tests, one test per process.
#
#   usage: ci/sanitizers.sh <thread|address> <on|off>
#
# Both halves are instrumented: `GRAPHBLAS_SANITIZE` makes `graphblas-sys`'s
# build script pass `-fsanitize=<san>` to the vendored GraphBLAS CMake build, and
# `RUSTFLAGS=-Zsanitizer=<san>` instruments the Rust side (nightly only, and
# `--target` must be passed explicitly so build scripts and proc-macros are NOT
# built with the sanitizer).
#
# Known, expected noise on an OpenMP-ON build: the OpenMP runtime (Homebrew
# libomp / libgomp) is NOT instrumented, so TSan reports races inside GraphBLAS's
# own OpenMP worker synchronisation. Those are separated from reports naming
# nodus/graphblas Rust frames by the classifier at the bottom of this script.
#
# This script is the tested artefact; .github/workflows/concurrency.yml calls it.

set -uo pipefail

SAN="${1:?usage: ci/sanitizers.sh <thread|address> <on|off>}"
OMP="${2:?usage: ci/sanitizers.sh <thread|address> <on|off>}"

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT" || exit 1

HOST_TARGET="$(rustc -vV | awk '/^host:/ {print $2}')"
OUT="${SAN_OUT_DIR:-$REPO_ROOT/target-san-out/$SAN-$OMP}"
mkdir -p "$OUT"

export CARGO_TARGET_DIR="$REPO_ROOT/target-san-$SAN-$OMP"
export GRAPHBLAS_SANITIZE="$SAN"
export GRAPHBLAS_OPENMP="$OMP"
export RUSTFLAGS="-Zsanitizer=$SAN -Cdebuginfo=1"
export HAZARD_NNZ="${HAZARD_NNZ:-200}"
export HAZARD_ROUNDS="${HAZARD_ROUNDS:-5000}"
export RUST_BACKTRACE=1
if [ "$SAN" = thread ]; then
  export TSAN_OPTIONS="${TSAN_OPTIONS:-halt_on_error=0 second_deadlock_stack=1}"
else
  export ASAN_OPTIONS="${ASAN_OPTIONS:-detect_leaks=0 abort_on_error=0}"
fi

# macOS: the vendored dylib is itself sanitizer-instrumented, so it pulls in Apple
# clang's own runtime at load time and the Rust runtime then reports "Interceptors are
# not working ... loaded too late (e.g. via dlopen)". Forcing the Rust runtime in first
# via DYLD_INSERT_LIBRARIES is the documented remedy (the abort message itself says so).
if [ "$(uname -s)" = Darwin ]; then
  RT_DIR="$(rustc --print sysroot)/lib/rustlib/$HOST_TARGET/lib"
  case "$SAN" in
    thread)  RT="$(echo "$RT_DIR"/librustc-*_rt.tsan.dylib)" ;;
    address) RT="$(echo "$RT_DIR"/librustc-*_rt.asan.dylib)" ;;
  esac
  if [ -f "$RT" ]; then
    export DYLD_INSERT_LIBRARIES="$RT"
    echo "DYLD_INSERT_LIBRARIES=$RT" | tee -a "$OUT/summary.txt"
  fi
fi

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

run() { # run <label> <cargo test args...>
  local label="$1"; shift
  # -Zbuild-std: nightly refuses to link sanitizer-instrumented crates against an
  # uninstrumented prebuilt std ("mixing -Zsanitizer will cause an ABI mismatch"),
  # and an instrumented std is what we want anyway.
  cargo test -Zbuild-std --target "$HOST_TARGET" "$@" > "$OUT/$label.log" 2>&1
  local rc=$?
  local reports
  reports=$(grep -c 'WARNING: ThreadSanitizer\|ERROR: AddressSanitizer' "$OUT/$label.log")
  printf 'rc=%-4s reports=%-3s %s\n' "$rc" "$reports" "$label" | tee -a "$OUT/summary.txt"
}

run build-only -p graphblas -p nodus-core --no-run || { cat "$OUT/build-only.log"; exit 1; }
for t in "${PROBES[@]}"; do
  run "probe-$t" -p graphblas --test openmp_hazard -- --ignored --exact "$t" --nocapture
done
for t in "${CORE_TESTS[@]}"; do
  run "core-${t##*::}" -p nodus-core --lib -- --exact "$t" --nocapture
done

# --- classification -------------------------------------------------------
# A report is "ours" if any frame in it names a Rust source file from this repo
# (crates/...) or a nodus/graphblas Rust symbol. Everything else is engine- or
# runtime-internal (libomp, libgraphblas C, libsystem).
OURS=0
for f in "$OUT"/*.log; do
  if awk '/WARNING: ThreadSanitizer|ERROR: AddressSanitizer/{inr=1} inr&&/crates\/(nodus|graphblas)/{print FILENAME": "$0; found=1} /^SUMMARY:/{inr=0} END{exit !found}' "$f"; then
    OURS=1
  fi
done

echo "--- $SAN / OpenMP=$OMP: reports naming our code: $([ $OURS -eq 1 ] && echo YES || echo none)" \
  | tee -a "$OUT/summary.txt"
[ "$OURS" -eq 0 ] || exit 1
echo "sanitizer gate ($SAN, OpenMP=$OMP): PASS"
