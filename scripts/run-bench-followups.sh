#!/bin/sh
# Benchmark follow-ups (docs/lane-notes/bench-followups.md). One section per argument:
#   hyper | repeats | ckpt | identified | all
# Env: B (binary), LIBP (DYLD_FALLBACK_LIBRARY_PATH), D (data dir with the SNAP/SuiteSparse/HIF
# files), D2 (dir with the Benson simplex dataset), CK (scratch dir for checkpoints),
# REPS (default 3), LABEL (tag for ckpt records, e.g. v1-base or v2-crc).
set -u
cd "$(dirname "$0")/.."
B=${B:?set B to the nodus-bench binary}; LIBP=${LIBP:?set LIBP}
D=${D:-data/real}; D2=${D2:-data/real}; O=${O:-docs/measurements/real-datasets}
CK=${CK:-/private/tmp/claude-501/ckpt2}; REPS=${REPS:-3}; LABEL=${LABEL:-v1-base}
TAGS=$D2/tags-stack-overflow/tags-stack-overflow-nverts.txt
bench() { DYLD_FALLBACK_LIBRARY_PATH="$LIBP" "$B" "$@"; }
mkdir -p "$O" "$CK"

hyper() {
  for f in publications.hif.json email-enron.json contacts_high_school.hif.json; do
    bench hyperpath --json --path "$D/$f" --calls 1000 --reps 5 > "$O/hyperpath-${f%%.*}.jsonl"
  done
  [ -f "$TAGS" ] && bench hyperpath --json --path "$TAGS" --calls 200 --reps 3 > "$O/hyperpath-tags-stack-overflow.jsonl"
}

repeats() {
  for pair in grqc:ca-GrQc.txt epinions:soc-Epinions1.txt google:web-Google.txt road:roadNet-CA/roadNet-CA.mtx; do
    n=${pair%%:*}; f=$D/${pair#*:}; i=1
    while [ $i -le "$REPS" ]; do
      bench split --json --path "$f" --policy every --commits 1 --calls 200 --hops 3 > "$O/rep-split-$n-$i.jsonl"
      bench readpath --json --path "$f" --calls 64 --hops 3 > "$O/rep-readpath-$n-$i.jsonl"
      i=$((i+1))
    done
    python3 scripts/aggregate-repeats.py "$O"/rep-split-$n-*.jsonl > "$O/agg-split-$n.tsv"
    python3 scripts/aggregate-repeats.py "$O"/rep-readpath-$n-*.jsonl > "$O/agg-readpath-$n.tsv"
  done
}

ckpt() {  # name file kind a-reps b-reps
  name=$1; f=$2; kind=$3
  bench ckpt2 --kind "$kind" --path "$f" --dir "$CK/$name" --a-reps "${4:-1}" --reps "${5:-$REPS}" --label "$LABEL" > "$O/ckpt2-$LABEL-$name.jsonl"
}

identified() {
  for pair in google:$D/web-Google.txt lj20m:"$D/soc-LiveJournal1.txt#sample=20000000"; do
    n=${pair%%:*}; f=${pair#*:}; i=1
    while [ $i -le "$REPS" ]; do
      bench memory --json --kind identified --path "$f" --policy every --commits 1 > "$O/rep-identified-$n-$i.jsonl"
      i=$((i+1))
    done
  done
}

for s in "$@"; do
  case $s in
    hyper) hyper ;;
    repeats) repeats ;;
    ckpt) ckpt google "$D/web-Google.txt" structural 3 5
          ckpt lj "$D/soc-LiveJournal1.txt" structural 1 3
          ckpt tags "$TAGS" hyper 1 3 ;;
    identified) identified ;;
    all) hyper; repeats; ckpt google "$D/web-Google.txt" structural 3 5; identified ;;
    *) echo "unknown section $s" >&2; exit 2 ;;
  esac
done
