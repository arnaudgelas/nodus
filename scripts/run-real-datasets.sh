#!/bin/sh
# Re-run every measurement in docs/lane-notes/real-datasets.md. Needs target-bench built
# (CARGO_TARGET_DIR=$PWD/target-bench cargo build --release -p nodus-bench).
set -u
cd "$(dirname "$0")/.."
B=${B:-$PWD/target-bench/release/nodus-bench}; D=data/real; O=docs/measurements/real-datasets
# SIP strips DYLD_* across /bin/sh, so set it per invocation.
LIBP=${LIBP:-$(dirname "$(find "$PWD"/target-bench/release/build -name libgraphblas.10.dylib | head -1)"):/opt/homebrew/opt/libomp/lib}
bench() { DYLD_FALLBACK_LIBRARY_PATH="$LIBP" "$B" "$@"; }
mkdir -p $O
BIN="grqc:ca-GrQc.txt epinions:soc-Epinions1.txt google:web-Google.txt road:roadNet-CA/roadNet-CA.mtx ${EXTRA:-}"
for pair in $BIN; do
  n=${pair%%:*}; f=$D/${pair#*:}
  V=$(bench load --path $f | sed 's/.*vertices=\([0-9]*\) edges=\([0-9]*\)/\1 \2/')
  set -- $V; nv=$1; ne=$2
  for k in structural identified incidence; do
    for t in "" --transpose; do
      bench memory --json --kind $k --path $f --policy every --commits 1 $t
    done
  done > $O/memory-$n.jsonl
  # ER control at the same (vertices, edges)
  for k in structural identified incidence; do
    for t in "" --transpose; do
      bench memory --json --kind $k --family er --vertices $nv --edges $ne --policy every --commits 1 $t
    done
  done > $O/memory-$n-er.jsonl
  bench split --json --path $f --policy every --commits 1 --calls 200 --hops 3 > $O/split-$n-1level.jsonl
  bench split --json --path $f --policy tiered:1:8 --commits 5 --calls 200 --hops 3 > $O/split-$n-5levels.jsonl
  bench split --json --family er --vertices $nv --edges $ne --policy every --commits 1 --calls 200 --hops 3 > $O/split-$n-er-1level.jsonl
  bench readpath --path $f --calls 64 --hops 3 > $O/readpath-$n.jsonl
  bench readpath --family er --vertices $nv --edges $ne --calls 64 --hops 3 > $O/readpath-$n-er.jsonl
  bench checkpoint --json --kind structural --path $f > $O/checkpoint-$n.jsonl
  bench checkpoint --json --kind structural --family er --vertices $nv --edges $ne > $O/checkpoint-$n-er.jsonl
done
for pair in contacts:contacts_high_school.hif.json enron:email-enron.json pubs:publications.hif.json; do
  n=${pair%%:*}; f=$D/${pair#*:}
  for t in "" --transpose; do bench memory --json --kind hyper --path $f --policy every --commits 1 $t; done > $O/memory-hif-$n.jsonl
  bench checkpoint --json --kind hyper --path $f > $O/checkpoint-hif-$n.jsonl
done
