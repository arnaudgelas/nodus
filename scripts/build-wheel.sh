#!/usr/bin/env bash
# T-017: build a *self-contained* nodus wheel.
#
# `maturin build --release` on its own does NOT produce a usable wheel: the
# extension keeps `@rpath/libgraphblas.10.dylib` (Linux: `libgraphblas.so.10`)
# and the only rpath is the Cargo build tree, so the wheel imports on the
# machine that built it and on no other. The repair step is what bundles the
# dependencies; this script makes it the default, and verifies the result
# instead of trusting it.
#
# D-03: the OpenMP runtime is *dynamic* in library builds and bundled into the
# wheel -- never statically linked, and never two runtimes in one process. With
# GRAPHBLAS_OPENMP=on the repair step therefore has to bundle `libomp.dylib`
# (macOS) / `libgomp.so.1` (Linux) alongside `libgraphblas`; the verification
# below fails the build if it did not.
#
# Usage:
#   scripts/build-wheel.sh [-o OUTDIR]
#
# Environment:
#   GRAPHBLAS_OPENMP        on|off|auto   (default: on -- release builds are fail-loud)
#   MACOSX_DEPLOYMENT_TARGET              (default: 11.0, matching pyo3's abi3-py39 floor)
#   PYTHON                                interpreter maturin builds against
#
# Prerequisites: maturin >= 1.5, and on macOS `brew install libomp`.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUTDIR="${REPO_ROOT}/wheels"
while [ $# -gt 0 ]; do
  case "$1" in
    -o|--out) OUTDIR="$2"; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

export GRAPHBLAS_OPENMP="${GRAPHBLAS_OPENMP:-on}"
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}"
PYTHON="${PYTHON:-python3}"

mkdir -p "${OUTDIR}"
# maturin runs from crates/nodus-py, so -o must be absolute.
OUTDIR="$(cd "${OUTDIR}" && pwd)"
echo "==> building wheel (GRAPHBLAS_OPENMP=${GRAPHBLAS_OPENMP}) into ${OUTDIR}"
rm -f "${OUTDIR}"/nodus-*.whl

# `--auditwheel=repair` is maturin's own name for the repair step on every
# platform: delocate-equivalent on macOS, auditwheel on Linux. It is NOT the
# default, which is the whole reason this script exists.
( cd "${REPO_ROOT}/crates/nodus-py" \
  && maturin build --release --auditwheel=repair --interpreter "${PYTHON}" -o "${OUTDIR}" )

WHEEL="$(ls -1 "${OUTDIR}"/nodus-*.whl 2>/dev/null | head -1 || true)"
if [ -z "${WHEEL}" ]; then
  echo "no wheel produced in ${OUTDIR}" >&2; exit 1
fi
echo "==> built ${WHEEL}"

# ---------------------------------------------------------------------------
# Verify self-containment. A wheel that still references a path outside itself
# (other than the platform's own system libraries) is not shippable.
# ---------------------------------------------------------------------------
TMP="$(mktemp -d)"
trap 'rm -rf "${TMP}"' EXIT
"${PYTHON}" -m zipfile -e "${WHEEL}" "${TMP}"

fail=0
case "$(uname -s)" in
Darwin)
  EXT="${TMP}/nodus/nodus.abi3.so"
  echo "==> otool -L ${EXT}"
  otool -L "${EXT}"
  # Every non-system load command must resolve inside the wheel.
  while read -r dep; do
    case "${dep}" in
      /usr/lib/*|/System/*|@loader_path/*|@rpath/nodus.abi3.so) ;;
      *) echo "NOT SELF-CONTAINED: extension still loads ${dep}" >&2; fail=1 ;;
    esac
  done < <(otool -L "${EXT}" | tail -n +2 | awk '{print $1}')

  GB="$(ls -1 "${TMP}"/nodus.dylibs/libgraphblas*.dylib 2>/dev/null | head -1 || true)"
  if [ -z "${GB}" ]; then
    echo "NOT SELF-CONTAINED: no libgraphblas in nodus.dylibs/" >&2; fail=1
  else
    echo "==> otool -L ${GB}"
    otool -L "${GB}"
    while read -r dep; do
      case "${dep}" in
        /usr/lib/*|/System/*|@loader_path/*|/DLC/*) ;;
        *) echo "NOT SELF-CONTAINED: libgraphblas still loads ${dep}" >&2; fail=1 ;;
      esac
    done < <(otool -L "${GB}" | tail -n +2 | awk '{print $1}')
  fi

  if [ "${GRAPHBLAS_OPENMP}" = "on" ]; then
    if ! ls "${TMP}"/nodus.dylibs/libomp*.dylib >/dev/null 2>&1; then
      echo "D-03 VIOLATION: GRAPHBLAS_OPENMP=on but no libomp bundled in nodus.dylibs/" >&2
      fail=1
    else
      echo "==> bundled OpenMP runtime: $(ls -1 "${TMP}"/nodus.dylibs/libomp*.dylib)"
    fi
  fi
  ;;
Linux)
  EXT="$(ls -1 "${TMP}"/nodus/nodus.abi3.so)"
  echo "==> auditwheel show"
  auditwheel show "${WHEEL}" || true
  echo "==> ldd ${EXT}"
  ldd "${EXT}" || true
  if ! ls "${TMP}"/nodus.libs/libgraphblas*.so* >/dev/null 2>&1; then
    echo "NOT SELF-CONTAINED: no libgraphblas in nodus.libs/" >&2; fail=1
  fi
  if [ "${GRAPHBLAS_OPENMP}" = "on" ] \
     && ! ls "${TMP}"/nodus.libs/libgomp*.so* "${TMP}"/nodus.libs/libomp*.so* >/dev/null 2>&1; then
    echo "D-03 VIOLATION: GRAPHBLAS_OPENMP=on but no OpenMP runtime in nodus.libs/" >&2
    fail=1
  fi
  ;;
esac

if [ "${fail}" -ne 0 ]; then
  echo "==> FAILED self-containment check" >&2
  exit 1
fi
echo "==> self-contained: OK"
echo "${WHEEL}"
