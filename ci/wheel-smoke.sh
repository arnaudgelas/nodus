#!/usr/bin/env bash
#
# Import smoke test for a built nodus wheel, run in a fresh venv so nothing from the build
# tree can satisfy the import. Run it on a machine/container that does NOT have the build
# toolchain or an OpenMP runtime installed -- that is what proves self-containment beyond
# scripts/build-wheel.sh's static check.
#
#   usage: ci/wheel-smoke.sh <wheel> [python]
#
# Environment: EXPECT_OPENMP=on|off (default off) -- with `off`, fails if the process maps
# any OpenMP runtime after import (D-03: the default wheel carries none).

set -euo pipefail
WHEEL="$(cd "$(dirname "${1:?usage: ci/wheel-smoke.sh <wheel> [python]}")" && pwd)/$(basename "$1")"
PY="${2:-python3}"
EXPECT_OPENMP="${EXPECT_OPENMP:-off}"
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

VENV="$(mktemp -d)"
trap 'rm -rf "$VENV"' EXIT
"$PY" -m venv "$VENV/v"
"$VENV/v/bin/python" -m pip install --quiet --upgrade pip
"$VENV/v/bin/python" -m pip install --quiet --no-deps "$WHEEL"
"$VENV/v/bin/python" -m pip install --quiet numpy scipy pytest

# Run from a scratch dir so the repo's crates/ tree cannot shadow the installed module.
cd "$VENV"
"$VENV/v/bin/python" - "$EXPECT_OPENMP" <<'PYEOF'
import sys, os
expect = sys.argv[1]
import nodus
print("imported", nodus.__file__)
assert "site-packages" in nodus.__file__, "nodus imported from outside site-packages"
maps = ""
if os.path.exists("/proc/self/maps"):
    maps = open("/proc/self/maps").read()
    omp = sorted({l.split("/")[-1] for l in maps.splitlines()
                  if "libgomp" in l or "libomp" in l or "libiomp" in l})
    print("openmp runtimes mapped:", omp or "none")
    if expect == "off" and omp:
        sys.exit("D-03: OpenMP-OFF wheel maps an OpenMP runtime: %s" % omp)
    if expect == "on" and not omp:
        sys.exit("OpenMP-ON wheel maps no OpenMP runtime")
PYEOF
echo "== pytest crates/nodus-py/tests against the installed wheel"
"$VENV/v/bin/python" -m pytest "$REPO_ROOT/crates/nodus-py/tests" -q -p no:cacheprovider
echo "wheel smoke: PASS"
