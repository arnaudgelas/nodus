#!/usr/bin/env bash
#
# Miri over the pure-Rust half of the workspace -- exactly the commands and filters of
# docs/unsafe-audit.md section 8.2 (68 tests there). Miri cannot call foreign functions, so
# every test that reaches GraphBLAS (even transitively) is excluded by the explicit filter
# list, NOT by "the whole crate". Add a test to a filter only if it never touches
# GraphBLAS; Miri will say `can't call foreign function 'GrB_init'` if it does.
#
# Long-test exclusion: `id::tests::property_random_allocate_free_sequence_preserves_resolve_invariant`
# is O(n^2) under Miri (not finished after ~35 min) and is skipped (audit 8.2).
#
#   usage: ci/miri.sh            (needs a nightly toolchain with the `miri` component)
#
# Toolchain resolution mirrors ci/sanitizers.sh: if `rustup` exists, put the nightly bin
# dir first on PATH so `cargo-miri`, `cargo` and `rustc` all come from one toolchain
# (a Homebrew cargo rejects `+nightly`). Override with MIRI_PATH_PREFIX.

set -euo pipefail
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

if [ -z "${MIRI_PATH_PREFIX:-}" ] && command -v rustup >/dev/null 2>&1 \
   && rustup which --toolchain nightly cargo-miri >/dev/null 2>&1; then
  MIRI_PATH_PREFIX="$(dirname "$(rustup which --toolchain nightly cargo-miri)")"
fi
[ -z "${MIRI_PATH_PREFIX:-}" ] || export PATH="$MIRI_PATH_PREFIX:$PATH"

# The build scripts still run natively (graphblas-sys compiles the C library); OpenMP off
# keeps that step short. Nothing links against it under Miri.
export GRAPHBLAS_OPENMP="${GRAPHBLAS_OPENMP:-off}"
export MIRIFLAGS="${MIRIFLAGS:--Zmiri-disable-isolation}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target-miri}"

cargo-miri miri setup
echo "== nodus-core (lib)"
cargo-miri miri test -p nodus-core --lib -- \
  --skip property_random_allocate_free_sequence_preserves_resolve_invariant \
  'id::' 'columns::' \
  'level::tests::from_sorted' 'level::tests::merge_' \
  'level::tests::every_commit' 'level::tests::size_tiered' 'level::tests::exact_band' \
  'check::tests::a_live' 'check::tests::an_odd' 'check::tests::a_slot' \
  'check::tests::a_retired' 'check::tests::a_duplicated' \
  'check::tests::a_real_allocator' 'check::tests::the_report'
echo "== nodus-store (lib)"
cargo-miri miri test -p nodus-store --lib -- \
  'crc32c::' 'record::' 'segment::' 'log::' 'fsync::'
echo "miri gate: PASS"
