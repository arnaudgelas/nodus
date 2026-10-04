#!/bin/sh
# Largest dataset (soc-LiveJournal1, 4.8M vertices / 69M edges). Identified and the ER control
# are skipped: 206 B/edge of side tables would be ~14 GB, and the ER generator's rejection
# HashSet is several GB more, on a 24 GiB machine.
set -u
cd "$(dirname "$0")/.."
B=${B:-$PWD/target-bench/release/nodus-bench}; f=data/real/soc-LiveJournal1.txt; O=docs/measurements/real-datasets
LIBP=${LIBP:-$(dirname "$(find "$PWD"/target-bench/release/build -name libgraphblas.10.dylib | head -1)"):/opt/homebrew/opt/libomp/lib}
bench() { DYLD_FALLBACK_LIBRARY_PATH="$LIBP" "$B" "$@"; }
{ bench memory --json --kind structural --path $f --policy every --commits 1
  bench memory --json --kind structural --path $f --policy every --commits 1 --transpose
  bench memory --json --kind incidence --path $f --policy every --commits 1; } > $O/memory-lj.jsonl
bench split --json --path $f --policy every --commits 1 --calls 200 --hops 3 > $O/split-lj-1level.jsonl
bench readpath --path $f --calls 64 --hops 3 > $O/readpath-lj.jsonl
bench checkpoint --json --kind structural --path $f > $O/checkpoint-lj.jsonl
