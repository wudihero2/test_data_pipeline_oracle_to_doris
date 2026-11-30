#!/usr/bin/env bash
# End to end, before vs after the segment optimisations, interleaved rounds + Doris checksum.
set -euo pipefail
cd "$(dirname "$0")/.."
ROUNDS=${ROUNDS:-5}
URL=http://doris-be:8040/api/bench/bench_wide/_stream_load
doris() { docker exec doris-fe mysql -uroot -P9030 -h127.0.0.1 -N -e "$1"; }
cooldown() { local ok=0 c; for _ in $(seq 1 40); do c=$(docker stats --no-stream --format '{{.CPUPerc}}' doris-be | tr -d '%'); if awk -v c="$c" 'BEGIN{exit !(c<25)}'; then ok=$((ok+1)); [ $ok -ge 3 ] && return; else ok=0; fi; done; }
CHK="SELECT COUNT(*), SUM(amount), SUM(score), SUM(LENGTH(address)), COUNT(remark), COUNT(delivered_at), MAX(created_at), SUM(UNIX_TIMESTAMP(order_date)) FROM bench.bench_wide"
VARIANTS=(${VARIANTS_OVERRIDE:-"before|ora2doris|--array-size 1000 --sdu 0 --header memtable_on_sink_node:false" "after|ora2doris|" "rust-oracle ref|ora2doris-ref|"})
: > results/${OUT:-e2e_before_after}.txt
for r in $(seq 1 "$ROUNDS"); do
  for v in "${VARIANTS[@]}"; do
    IFS='|' read -r name bin extra <<<"$v"
    W=8; [[ $name == w* ]] && W=${name#w}
    doris "TRUNCATE TABLE bench.bench_wide FORCE"; cooldown
    out=$(docker run --rm -v "$PWD":/src --network test_doris_pipeline_pipeline ora2doris-dev \
      /src/target/release/$bin --dsn oracle:1521/FREEPDB1 --user app --password app --table bench_wide --workers ${W:-8} --doris-url $URL --no-schema-check $extra 2>/dev/null | tail -1)
    sum=$(doris "$CHK" | tr '\t' ' ')
    t=$(echo "$out" | python3 -c 'import json,sys; print(json.load(sys.stdin)["total_s"])')
    echo "$name|$t|$sum" | tee -a results/${OUT:-e2e_before_after}.txt
  done
done
RESULT_FILE=results/${OUT:-e2e_before_after}.txt python3 - <<'PY'
import statistics as st, collections
d = collections.defaultdict(list); sums = set()
for l in open(__import__('os').environ.get('RESULT_FILE', 'results/e2e_before_after.txt')):
    n, t, s = l.rstrip("\n").split("|"); d[n].append(float(t)); sums.add(s)
print(f"\n{'variant':<18}{'median s':>10}{'rows/s':>12}{'MB/s':>8}   runs")
for n, t in d.items():
    m = st.median(t)
    print(f"{n:<18}{m:>10.3f}{1e6/m:>12,.0f}{567.7/m:>8.0f}   {' '.join(f'{x:.2f}' for x in t)}")
print("doris checksum identical across all runs:", len(sums) == 1, *sums, sep="\n  ")
PY
