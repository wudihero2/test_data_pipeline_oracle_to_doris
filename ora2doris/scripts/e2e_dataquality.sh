#!/usr/bin/env bash
# Cost of the data-quality features, end to end on bench_wide (interleaved rounds + checksum):
#   full     schema check + per-value checks + strict mode + two-phase commit (defaults + --doris-fe)
#   no-fe    no target schema / value checks (strict mode, 2PC still on)
#   no-2pc   --no-atomic: each worker commits on its own
set -euo pipefail
cd "$(dirname "$0")/.."
ROUNDS=${ROUNDS:-5}
URL=http://doris-be:8040/api/bench/bench_wide/_stream_load
doris() { docker exec doris-fe mysql -uroot -P9030 -h127.0.0.1 -N -e "$1"; }
cooldown() { local ok=0 c; for _ in $(seq 1 40); do c=$(docker stats --no-stream --format '{{.CPUPerc}}' doris-be | tr -d '%'); if awk -v c="$c" 'BEGIN{exit !(c<25)}'; then ok=$((ok+1)); [ $ok -ge 3 ] && return; else ok=0; fi; done; }
CHK="SELECT COUNT(*), SUM(amount), SUM(score), SUM(LENGTH(address)), COUNT(remark), COUNT(delivered_at), MAX(created_at), SUM(UNIX_TIMESTAMP(order_date)) FROM bench.bench_wide"
args_for() { case $1 in full) echo "--doris-fe http://doris-fe:8030" ;; no-2pc) echo "--no-atomic --no-schema-check" ;; *) echo "--no-schema-check" ;; esac; }
: > results/e2e_dataquality.txt
for r in $(seq 1 "$ROUNDS"); do
  for v in full no-fe no-2pc; do
    doris "TRUNCATE TABLE bench.bench_wide FORCE"; cooldown
    # shellcheck disable=SC2086
    out=$(docker run --rm -v "$PWD":/src --network test_doris_pipeline_pipeline ora2doris-dev \
      /src/target/release/ora2doris --dsn oracle:1521/FREEPDB1 --user app --password app --table bench_wide --workers 8 --doris-url $URL $(args_for $v) 2>/dev/null | tail -1)
    t=$(echo "$out" | python3 -c 'import json,sys; print(json.load(sys.stdin)["total_s"])')
    echo "$v|$t|$(doris "$CHK" | tr '\t' ' ')" | tee -a results/e2e_dataquality.txt
  done
done
python3 - <<'PY'
import statistics as st, collections
d = collections.defaultdict(list); sums = set()
for l in open("results/e2e_dataquality.txt"):
    n, t, s = l.rstrip("\n").split("|"); d[n].append(float(t)); sums.add(s)
for n, t in d.items():
    m = st.median(t); print(f"{n:<8} median {m:.3f}s  {1e6/m:>9,.0f} rows/s  {567.7/m:>4.0f} MB/s   runs {' '.join(f'{x:.2f}' for x in t)}")
print("checksum identical:", len(sums) == 1, *sums, sep="\n  ")
PY
