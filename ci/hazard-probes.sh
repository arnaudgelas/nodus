#!/usr/bin/env bash
#
# §29.5 gate (b): the concurrency regression job.
#
# Runs the `openmp_hazard` probes **one process per test** (so a SIGSEGV/SIGTRAP is
# counted rather than taking the rest of the file down -- the way the T-034 hazard
# should have been caught and was not), for both `GRAPHBLAS_OPENMP=on` and `off`,
# then the normal workspace suite for each setting.
#
# Any signal death (exit code >= 128, or a `signal:` line from cargo) fails the run.
#
# Environment knobs:
#   ITERATIONS   number of runs of each probe per OpenMP setting (default 5)
#   OMP_SETTINGS space-separated list of GRAPHBLAS_OPENMP values (default "on off")
#   HAZARD_NNZ / HAZARD_ROUNDS  probe size (default 200 / 5000 -- the small, tight
#                setting that reproduced the pre-fix crash every time; see §29.2)
#   SKIP_SUITE=1 probes only (used when iterating locally)
#
# This script is the tested artefact; `.github/workflows/concurrency.yml` is a thin
# wrapper that calls it.

set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT" || exit 1

ITERATIONS="${ITERATIONS:-5}"
OMP_SETTINGS="${OMP_SETTINGS:-on off}"
export HAZARD_NNZ="${HAZARD_NNZ:-200}"
export HAZARD_ROUNDS="${HAZARD_ROUNDS:-5000}"
export RUST_BACKTRACE="${RUST_BACKTRACE:-1}"

PROBES=(
  counter_24000_independent_matrices_no_lifecycle
  lifecycle_vs_unrelated_readers_unguarded
  lifecycle_vs_readers_of_superseded_generation_unguarded
)
# The guarded variant only exists while the T-034 database-wide guard does; it is
# run when present so the probe file stays self-describing either way.
if grep -q 'fn lifecycle_vs_readers_of_superseded_generation_guarded' \
     crates/graphblas/tests/openmp_hazard.rs 2>/dev/null; then
  PROBES+=(lifecycle_vs_readers_of_superseded_generation_guarded)
fi

# The nodus-core concurrency tests (T-034's own), also one process per test.
CORE_TESTS=(
  snapshot::tests::readers_share_one_arc_snapshot_concurrent_graphblas_accessors_are_correct
  snapshot::tests::concurrent_first_column_reads_build_each_transpose_once_with_correct_results
)

FAILURES=0
SIGNALS=0

note() { printf '\n== %s\n' "$*"; }

# run_one <description> <command...>
run_one() {
  local desc="$1"; shift
  local out rc
  out="$("$@" 2>&1)"
  rc=$?
  if [ "$rc" -ge 128 ] || printf '%s' "$out" | grep -q 'signal: [0-9]'; then
    SIGNALS=$((SIGNALS + 1))
    FAILURES=$((FAILURES + 1))
    printf 'SIGNAL DEATH rc=%s  %s\n' "$rc" "$desc"
    printf '%s\n' "$out" | tail -40
  elif [ "$rc" -ne 0 ]; then
    FAILURES=$((FAILURES + 1))
    printf 'FAIL rc=%s  %s\n' "$rc" "$desc"
    printf '%s\n' "$out" | tail -40
  else
    printf 'ok   rc=0  %s\n' "$desc"
  fi
}

for omp in $OMP_SETTINGS; do
  note "GRAPHBLAS_OPENMP=$omp"
  export GRAPHBLAS_OPENMP="$omp"
  # One target dir per setting: the vendored C differs, and cargo cannot tell.
  export CARGO_TARGET_DIR="$REPO_ROOT/target-ci-$omp"

  cargo test --workspace --locked --no-run || { echo "build failed for GRAPHBLAS_OPENMP=$omp"; exit 1; }

  for probe in "${PROBES[@]}"; do
    for i in $(seq 1 "$ITERATIONS"); do
      run_one "openmp=$omp probe=$probe iter=$i" \
        cargo test --locked -p graphblas --test openmp_hazard -- --ignored --exact "$probe"
    done
  done

  for t in "${CORE_TESTS[@]}"; do
    for i in $(seq 1 "$ITERATIONS"); do
      run_one "openmp=$omp core=${t##*::} iter=$i" \
        cargo test --locked -p nodus-core --lib -- --exact "$t"
    done
  done

  if [ "${SKIP_SUITE:-0}" != "1" ]; then
    run_one "openmp=$omp workspace suite (serial)" \
      cargo test --workspace --locked -- --test-threads=1 --skip generated_bindings_match_committed_snapshot
    run_one "openmp=$omp workspace suite (parallel)" \
      cargo test --workspace --locked -- --skip generated_bindings_match_committed_snapshot
  fi
done

note "summary: failures=$FAILURES signal-deaths=$SIGNALS"
[ "$FAILURES" -eq 0 ] || exit 1
echo "concurrency gate: PASS"
