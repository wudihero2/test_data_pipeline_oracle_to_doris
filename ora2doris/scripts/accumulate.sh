#!/usr/bin/env bash
# Does buffering more CSV before sending to Doris help? End-to-end time + peak RSS per --block-size.
# 128 MB > each worker's whole output (~71 MB) = accumulate everything, send once at the end.
set -euo pipefail
cd "$(dirname "$0")/.."
URL=http://doris-be:8040/api/bench/bench_wide/_stream_load
doris() { docker exec doris-fe mysql -uroot -P9030 -h127.0.0.1 -N -e "$1"; }
cooldown() { local ok=0 c; for _ in $(seq 1 30); do c=$(docker stats --no-stream --format '{{.CPUPerc}}' doris-be | tr -d '%'); if awk -v c="$c" 'BEGIN{exit !(c<25)}'; then ok=$((ok+1)); [ $ok -ge 3 ] && return; else ok=0; fi; done; }
for r in 1 2 3; do
  for b in 1048576 8388608 33554432 134217728; do
    doris "TRUNCATE TABLE bench.bench_wide FORCE"; cooldown
    docker run --rm -v "$PWD":/src --network test_doris_pipeline_pipeline ora2doris-dev bash -c \
      "/usr/bin/time -f 'rss %M' /src/target/release/ora2doris --dsn oracle:1521/FREEPDB1 --user app --password app --table bench_wide --workers 8 --block-size $b --doris-url $URL --no-schema-check 2>&1 | grep -E '^\{|^rss'" \
      | python3 -c "
import sys, json
d = {}; rss = 0
for l in sys.stdin:
    if l.startswith('{'): d = json.loads(l)
    else: rss = int(l.split()[1]) // 1024
print('round $r block %4d MB  total %.3f s  rows %s  rss %d MB' % ($b >> 20, d['total_s'], d['rows_loaded'], rss))"
  done
done
