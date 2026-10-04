#!/usr/bin/env bash
# Licence gate for CI: (1) cargo-deny's licence check over the Rust crate graph,
# (2) the vendored-C licence check and NOTICE freshness check in scripts/gen-notice.sh.
# Fails on any licence outside deny.toml's allow list and on a stale NOTICE.
# No exceptions are ever added by this script.
set -euo pipefail
cd "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cargo deny check licenses
scripts/gen-notice.sh --check
