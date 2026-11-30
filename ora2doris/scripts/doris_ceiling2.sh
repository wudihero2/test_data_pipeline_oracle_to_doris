#!/usr/bin/env bash
# Chunked vs Content-Length stream loads, repeated (Doris only, 8 parallel streams).
set -euo pipefail
cd "$(dirname "$0")/.."
URL=http://doris-be:8040/api/bench/bench_wide/_stream_load
doris() { docker exec doris-fe mysql -uroot -P9030 -h127.0.0.1 -N -e "$1"; }
cooldown() { local ok=0 c; for _ in $(seq 1 30); do c=$(docker stats --no-stream --format '{{.CPUPerc}}' doris-be | tr -d '%'); if awk -v c="$c" 'BEGIN{exit !(c<25)}'; then ok=$((ok+1)); [ $ok -ge 3 ] && return; else ok=0; fi; done; }
F=$(ls target/cmp/wide8.*.csv | sed 's#^#/w/#')
for r in 1 2 3; do
  for args in "1048576" "8388608" "0" "0 --seg 32" "0 --seg 64"; do
    doris "TRUNCATE TABLE bench.bench_wide FORCE"; cooldown
    # shellcheck disable=SC2086
    docker run --rm --network test_doris_pipeline_pipeline -v "$PWD":/w doris-bench python /w/scripts/doris_only.py $URL $args $F | sed "s/^/round $r: /"
  done
done
