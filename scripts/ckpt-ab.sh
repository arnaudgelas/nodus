#!/bin/sh
# Interleaved A/B of the checkpoint loader across two binaries (v1 base vs v2 CRC), so both see
# the same machine load: build+save once per binary (process A), then alternate process B
# loads. usage: ckpt-ab.sh NAME KIND FILE REPS   (env: BASE, CRC binaries, LIBP, CK)
set -u
NAME=$1; KIND=$2; FILE=$3; REPS=${4:-5}
CK=${CK:-/private/tmp/claude-501/ckpt2}; mkdir -p "$CK"
run() { DYLD_FALLBACK_LIBRARY_PATH="$LIBP" "$@"; }
run "$BASE" ckpt2 --mode a --kind "$KIND" --path "$FILE" --dir "$CK/$NAME-v1" --label v1-base | sed 's/^/{"proc":"A","label":"v1-base","rec":/; s/$/}/'
run "$CRC"  ckpt2 --mode a --kind "$KIND" --path "$FILE" --dir "$CK/$NAME-v2" --label v2-crc  | sed 's/^/{"proc":"A","label":"v2-crc","rec":/; s/$/}/'
i=1
while [ $i -le "$REPS" ]; do
  for v in 1 2; do
    if [ $v = 1 ]; then bin=$BASE; lab=v1-base; else bin=$CRC; lab=v2-crc; fi
    s=$(date +%s.%N 2>/dev/null || date +%s)
    out=$(run "$bin" ckpt2 --mode b --kind "$KIND" --path "$FILE" --dir "$CK/$NAME-v$v" --label $lab)
    e=$(date +%s.%N 2>/dev/null || date +%s)
    echo "{\"proc\":\"B\",\"label\":\"$lab\",\"iter\":$i,\"rec\":$out}"
  done
  i=$((i+1))
done
rm -rf "$CK/$NAME-v1" "$CK/$NAME-v2"
