#!/usr/bin/env bash
#
# `cargo geiger` gate (docs/unsafe-audit.md sec. 8.3). Prints a per-package table of
# `unsafe` actually used by the `nodus` facade's build, and compares the workspace crates
# that matter against ci/geiger-baseline.json:
#   - `nodus` (the facade) must stay at 0 unsafe and keep `forbid(unsafe_code)`;
#   - `nodus-algo` must not exceed its baseline in any category (counts may fall, not rise).
# Everything else (the FFI layer, third-party crates) is reported, not gated.
#
#   usage: ci/geiger.sh            compare against the baseline (exit 1 on regression)
#          ci/geiger.sh --update   rewrite the baseline from the current tree
#
# Needs: cargo-geiger (cargo install cargo-geiger --version 0.13.0 --locked), python3, and
# the build prerequisites of the workspace (vendor/GraphBLAS submodule, cmake, libclang).
# cargo-geiger requires a real package, not the virtual workspace manifest, so it is run
# from crates/nodus; and it runs `cargo clean` on the workspace's own packages first, so
# expect a full rebuild afterwards. Set GRAPHBLAS_OPENMP=off to avoid needing libomp.

set -euo pipefail
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BASELINE="${REPO_ROOT}/ci/geiger-baseline.json"
MODE="${1:-compare}"
JSON="$(mktemp)"
trap 'rm -f "${JSON}"' EXIT

( cd "${REPO_ROOT}/crates/nodus" && cargo geiger --output-format Json > "${JSON}" )

python3 - "${JSON}" "${BASELINE}" "${MODE}" <<'PYEOF'
import json, sys
jpath, bpath, mode = sys.argv[1:4]
CATS = ["functions", "exprs", "item_impls", "item_traits", "methods"]
GATED = ["nodus", "nodus-algo"]
cur = {}
for p in json.load(open(jpath))["packages"]:
    name = p["package"]["id"]["name"]
    used = p["unsafety"]["used"]
    cur[name] = {"forbids_unsafe": p["unsafety"]["forbids_unsafe"],
                 **{c: used[c]["unsafe_"] for c in CATS}}

print("%-16s %s" % ("package", "  ".join("%-11s" % c for c in CATS) + "  forbids"))
for name in sorted(cur):
    c = cur[name]
    print("%-16s %s  %s%s" % (name, "  ".join("%-11d" % c[k] for k in CATS), c["forbids_unsafe"],
                              "   <- gated" if name in GATED else ""))

for g in GATED:
    if g not in cur:
        sys.exit("geiger: package %r missing from the report" % g)

if mode == "--update":
    json.dump({g: cur[g] for g in GATED}, open(bpath, "w"), indent=2, sort_keys=True)
    open(bpath, "a").write("\n")
    print("baseline written:", bpath)
    sys.exit(0)

base = json.load(open(bpath))
bad = []
if cur["nodus"]["forbids_unsafe"] is not True:
    bad.append("nodus no longer forbids unsafe_code")
for c in CATS:
    if cur["nodus"][c] != 0:
        bad.append("nodus (facade) has unsafe %s: %d (must be 0)" % (c, cur["nodus"][c]))
    if cur["nodus-algo"][c] > base["nodus-algo"][c]:
        bad.append("nodus-algo unsafe %s rose: %d > baseline %d" % (c, cur["nodus-algo"][c], base["nodus-algo"][c]))
if bad:
    print("\nGEIGER REGRESSION:", *bad, sep="\n  ", file=sys.stderr)
    print("If intentional, justify it in docs/unsafe-audit.md and run ci/geiger.sh --update.", file=sys.stderr)
    sys.exit(1)
for c in CATS:
    if cur["nodus-algo"][c] < base["nodus-algo"][c]:
        print("note: nodus-algo %s fell below baseline; run --update to ratchet" % c)
print("\ngeiger: OK (nodus facade 0 unsafe; nodus-algo within baseline)")
PYEOF
