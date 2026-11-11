#!/usr/bin/env bash
# Proves that the licence policy rejects a dependency outside its allow-list.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
FIXTURE="${ROOT}/ci/fixtures/deny-negative/Cargo.toml"
LOG="$(mktemp)"
trap 'rm -f "${LOG}"' EXIT

if cargo deny \
  --manifest-path "${FIXTURE}" \
  --config "${ROOT}/deny.toml" \
  --locked \
  --offline \
  check licenses >"${LOG}" 2>&1
then
  echo "negative licence fixture was unexpectedly accepted" >&2
  cat "${LOG}" >&2
  exit 1
fi

if ! grep -q 'GPL-3.0-only' "${LOG}"; then
  echo "cargo-deny failed without identifying the forbidden licence" >&2
  cat "${LOG}" >&2
  exit 1
fi

echo "negative licence fixture rejected GPL-3.0-only: OK"
