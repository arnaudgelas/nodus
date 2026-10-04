#!/usr/bin/env bash
#
# Runs INSIDE a quay.io/pypa/manylinux_2_28_* container (see .github/workflows/wheels.yml;
# local equivalent in docs/design/07 sec. 3.4). Installs the toolchain, then defers to
# scripts/build-wheel.sh -- the build/verify logic lives there, not here.
#
#   usage (in the container, repo mounted at /io): /io/scripts/manylinux-build.sh <on|off> <outdir>

set -euo pipefail
OMP="${1:?usage: manylinux-build.sh <on|off> <outdir>}"
OUT="${2:?usage: manylinux-build.sh <on|off> <outdir>}"
cd /io

# cmake: GraphBLAS needs >= 3.20 (the pip wheel is current; AlmaLinux 8's is older).
# clang-devel: bindgen's libclang. gcc-toolset's libgomp is what OpenMP-on bundles.
dnf install -y clang-devel
PYBIN=/opt/python/cp39-cp39/bin
"$PYBIN/pip" install --quiet maturin cmake auditwheel
export PATH="$PYBIN:$PATH"
curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
# shellcheck disable=SC1091
. "$HOME/.cargo/env"

export CARGO_TARGET_DIR="/io/target-wheel-$OMP"
GRAPHBLAS_OPENMP="$OMP" PYTHON="$PYBIN/python" scripts/build-wheel.sh -o "$OUT"
# Files were written as root; hand them back to the host user (the runner).
[ -z "${HOST_UID:-}" ] || chown -R "$HOST_UID:${HOST_GID:-$HOST_UID}" "$OUT" "$CARGO_TARGET_DIR" 2>/dev/null || true
