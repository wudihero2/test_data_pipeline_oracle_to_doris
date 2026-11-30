#!/usr/bin/env bash
# Where does stream load time go? Doris-only loads of pre-made CSV (various load counts / chunk
# sizes), with CPU seconds used by the Doris BE and Oracle containers during each run.
set -euo pipefail
cd "$(dirname "$0")/.."
NET=test_doris_pipeline_pipeline
URL=http://doris-be:8040/api/bench/bench_wide/_stream_load
doris() { docker exec doris-fe mysql -uroot -P9030 -h127.0.0.1 -N -e "$1"; }
cooldown() { local ok=0 c; for _ in $(seq 1 30); do c=$(docker stats --no-stream --format '{{.CPUPerc}}' doris-be | tr -d '%'); if awk -v c="$c" 'BEGIN{exit !(c<25)}'; then ok=$((ok+1)); [ $ok -ge 3 ] && return; else ok=0; fi; done; }
cpu() { docker exec "$1" sh -c 'grep usage_usec /sys/fs/cgroup/cpu.stat | cut -d" " -f2'; }
measure() {  # label, command...
  doris "TRUNCATE TABLE bench.bench_wide FORCE"; cooldown
  local b0 o0 b1 o1 t0 t1 out
  b0=$(cpu doris-be); o0=$(cpu oracle); t0=$(date +%s.%N)
  out=$("${@:2}" 2>/dev/null | tail -1)
  t1=$(date +%s.%N); b1=$(cpu doris-be); o1=$(cpu oracle)
  python3 - "$1" "$out" "$b0" "$b1" "$o0" "$o1" "$t0" "$t1" <<'PY'
import sys, json
label, out, b0, b1, o0, o1, t0, t1 = sys.argv[1], sys.argv[2], *map(float, sys.argv[3:])
wall = t1 - t0
if out.startswith("{"):
    d = json.loads(out); out = "total %.3fs %s rows/s %d MB/s" % (d["total_s"], format(int(d["rows_read"] / d["total_s"]), ","), d["csv_bytes"] / d["total_s"] / 1e6)
print("%-34s %s | BE cpu %.1f core-s, Oracle cpu %.1f core-s" % (label, out, (b1 - b0) / 1e6, (o1 - o0) / 1e6))
PY
}
py() { docker run --rm --network $NET -v "$PWD":/w doris-bench python /w/scripts/doris_only.py "$@"; }
files() { ls target/cmp/wide$1.*.csv | sed 's#^#/w/#'; }

echo "== Doris only (pre-made CSV, 568 MB, 1M rows)"
for n in 1 4 8 16; do measure "doris-only loads=$n chunk=1MB" py $URL 1048576 $(files $n); done
for c in 65536 8388608 0; do measure "doris-only loads=8 chunk=$c" py $URL $c $(files 8); done
echo "== ora2doris end to end"
for w in 4 8 16; do measure "ora2doris workers=$w" docker run --rm -v "$PWD":/src --network $NET ora2doris-dev /src/target/release/ora2doris --dsn oracle:1521/FREEPDB1 --user app --password app --table bench_wide --workers $w --doris-url $URL --no-schema-check; done
for b in 262144 8388608; do measure "ora2doris workers=8 block=$b" docker run --rm -v "$PWD":/src --network $NET ora2doris-dev /src/target/release/ora2doris --dsn oracle:1521/FREEPDB1 --user app --password app --table bench_wide --workers 8 --block-size $b --doris-url $URL --no-schema-check; done
measure "ora2doris workers=8 --output null" docker run --rm -v "$PWD":/src --network $NET ora2doris-dev /src/target/release/ora2doris --dsn oracle:1521/FREEPDB1 --user app --password app --table bench_wide --workers 8 --output null
