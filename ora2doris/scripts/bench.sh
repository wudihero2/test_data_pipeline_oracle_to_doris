#!/usr/bin/env bash
# End-to-end Oracle -> Doris benchmark: ora2doris (OCI, IC 19 / 23) vs ora2doris-ref
# (rust-oracle / ODPI-C thick) vs the earlier best thin-mode program (rust-fast).
# usage: scripts/bench.sh [rounds] [workers]
set -euo pipefail
cd "$(dirname "$0")/.."
ROUNDS=${1:-3}
WORKERS=${2:-8}
OUT=results/bench_$(date +%Y%m%d_%H%M%S).jsonl
mkdir -p results
NET=test_doris_pipeline_pipeline
DSN=oracle:1521/FREEPDB1
URL=http://doris-be:8040/api/bench/bench_wide/_stream_load
ARGS="--dsn $DSN --user app --password app --table bench_wide --workers $WORKERS --doris-url $URL --doris-fe http://doris-fe:8030"

doris() { docker exec doris-fe mysql -uroot -P9030 -h127.0.0.1 -N -e "$1"; }
CHECKSUM_SQL="SELECT COUNT(*), SUM(amount), SUM(score), SUM(LENGTH(address)), COUNT(remark), COUNT(delivered_at),
  MAX(created_at), SUM(UNIX_TIMESTAMP(order_date)) FROM bench.bench_wide"
cooldown() {  # Doris compacts for a while after each load; wait for BE CPU < 25% x3
  local ok=0 c
  for _ in $(seq 1 30); do
    c=$(docker stats --no-stream --format '{{.CPUPerc}}' doris-be | tr -d '%')
    if awk -v c="$c" 'BEGIN{exit !(c<25)}'; then ok=$((ok + 1)); [ $ok -ge 3 ] && return; else ok=0; fi
  done
}
dev() { docker run --rm -v "$PWD":/src -e LD_LIBRARY_PATH=/opt/oracle/ic$1 --network $NET ora2doris-dev "${@:2}"; }
cmd() {
  case $1 in
    ora2doris-ic19) dev 19 /src/target/release/ora2doris $ARGS ;;
    ora2doris-ic23) dev 23 /src/target/release/ora2doris $ARGS ;;
    rust-oracle-ref) dev 19 /src/target/release/ora2doris-ref $ARGS ;;
    rust-fast-thin) docker run --rm --network $NET -e WORKERS="$WORKERS" -e ARRAY_SIZE=1000 doris-bench ./bench-rust --fast ;;
  esac
}
IMPLS=(ora2doris-ic19 ora2doris-ic23 rust-oracle-ref rust-fast-thin)
echo "SELECT /*+ FULL(b) */ COUNT(*), SUM(LENGTH(remark)) FROM bench_wide b;" \
  | docker exec -i oracle sqlplus -s app/app@//localhost/FREEPDB1 >/dev/null
n=${#IMPLS[@]}
for r in $(seq 1 "$ROUNDS"); do
  for i in $(seq 0 $((n - 1))); do
    impl=${IMPLS[$(( (i + r - 1) % n ))]}
    doris "TRUNCATE TABLE bench.bench_wide FORCE"
    cooldown
    out=$(cmd "$impl" 2>/dev/null | tail -1)
    sum=$(doris "$CHECKSUM_SQL" | tr '\t' ' ')
    python3 -c 'import json,sys; d=json.loads(sys.argv[1]); d["impl"]=sys.argv[2]; d["round"]=int(sys.argv[3]); d["workers"]=int(sys.argv[5]); d["doris_checksum"]=sys.argv[4]; print(json.dumps(d))' \
      "$out" "$impl" "$r" "$sum" "$WORKERS" | tee -a "$OUT" | cut -c1-160
  done
done
python3 - "$OUT" <<'PY'
import json, statistics, sys
rows = [json.loads(l) for l in open(sys.argv[1])]
print(f"\nmedian of {max(r['round'] for r in rows)} rounds, {rows[0]['workers']} workers, 1,000,000 rows x 30 cols")
print(f"{'impl':<18}{'total_s':>9}{'rows/s':>12}{'min':>8}{'max':>8}")
for impl in dict.fromkeys(r["impl"] for r in rows):
    ts = [r["total_s"] for r in rows if r["impl"] == impl]
    m = statistics.median(ts)
    print(f"{impl:<18}{m:>9.3f}{1e6/m:>12,.0f}{min(ts):>8.3f}{max(ts):>8.3f}")
s = {r["doris_checksum"] for r in rows}
print("doris checksum identical across all runs:", len(s) == 1, *s, sep="\n  ")
PY
echo "results: $OUT"
