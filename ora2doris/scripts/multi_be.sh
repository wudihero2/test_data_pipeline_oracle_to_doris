#!/usr/bin/env bash
# report2: several Doris BEs. Every BE container is CPU-limited per variant (docker update --cpus)
# so that each one stands in for a separate machine, then ora2doris loads end to end.
# Needs ../docker-compose.multi-be.yml running and tables seg.m_1be (9 tablets on BE1 only)
# , seg.m_3be (3 tablets on each BE) and seg.m_3be_rand (RANDOM, 3 per BE); see report2.html for how they were created.
set -euo pipefail
cd "$(dirname "$0")/.."
ROUNDS=${ROUNDS:-5}
OUT=${OUT:-results/multi_be.txt}
BES=(doris-be pipe-be2 pipe-be3)
B1=http://doris-be:8040 B2=http://pipe-be2:8040 B3=http://pipe-be3:8040
doris() { docker exec doris-fe mysql -uroot -P9030 -h127.0.0.1 -N -e "$1"; }
idle() { local ok=0 c; for _ in $(seq 1 40); do c=$(docker stats --no-stream --format '{{.CPUPerc}}' "${BES[@]}" | tr -d '%' | awk '{s+=$1} END{print s}'); if awk -v c="$c" 'BEGIN{exit !(c<40)}'; then ok=$((ok+1)); [ $ok -ge 2 ] && return; else ok=0; fi; done; }
cpu() { local b; for b in "${BES[@]}"; do docker exec "$b" sh -c 'grep usage_usec /sys/fs/cgroup/cpu.stat | cut -d" " -f2'; done | paste -sd' ' -; }
chk() { doris "SELECT COUNT(*), SUM(amount), SUM(score), SUM(LENGTH(address)), COUNT(remark), MAX(created_at), SUM(UNIX_TIMESTAMP(order_date)) FROM seg.$1" | tr '\t' ' '; }
# name | cpus for doris-be,pipe-be2,pipe-be3 | table | urls | extra args (@ = space)
VARIANTS=(
"1 BE x 2 cores|2,2,2|m_1be|$B1"
"1 BE x 6 cores|6,2,2|m_1be|$B1"
"3 BE x 2 cores, all to BE1|2,2,2|m_3be|$B1"
"3 BE x 2 cores, round-robin|2,2,2|m_3be|$B1,$B2,$B3"
"3 BE rr, sink node off|2,2,2|m_3be|$B1,$B2,$B3|--header@memtable_on_sink_node:false"
"3 BE rr, RANDOM single tablet|2,2,2|m_3be_rand|$B1,$B2,$B3|--header@load_to_single_tablet:true"
)
: > "$OUT"
for r in $(seq 1 "$ROUNDS"); do
  for v in "${VARIANTS[@]}"; do
    IFS='|' read -r name cpus table urls extra <<<"$v"; extra=${extra//@/ }
    IFS=, read -r c1 c2 c3 <<<"$cpus"
    docker update --cpus "$c1" doris-be >/dev/null; docker update --cpus "$c2" pipe-be2 >/dev/null; docker update --cpus "$c3" pipe-be3 >/dev/null
    doris "TRUNCATE TABLE seg.$table FORCE"; idle
    u=$(echo "$urls" | tr ',' '\n' | sed "s#\$#/api/seg/$table/_stream_load#" | paste -sd, -)
    c0=$(cpu)
    set +e
    out=$(docker run --rm -v "$PWD":/src --network test_doris_pipeline_pipeline ora2doris-dev \
      /src/target/release/ora2doris --dsn oracle:1521/FREEPDB1 --user app --password app --table bench_wide --workers 9 \
      --doris-url "$u" --no-schema-check $extra 2>/tmp/multi_be.err | tail -1; exit "${PIPESTATUS[0]}")
    rc=$?
    set -e
    c1=$(cpu)
    sum=$(chk "$table")
    # a run counts only if the tool exited 0 AND Doris holds exactly the 1,000,000 source rows
    if [ "$rc" -ne 0 ] || [ "${sum%% *}" != 1000000 ]; then
      echo "$name|FAIL rc=$rc rows=${sum%% *}: $(grep -o '"Message":"[^"]*' /tmp/multi_be.err | head -1 | cut -c1-160)" | tee -a "$OUT"; continue
    fi
    t=$(echo "$out" | python3 -c 'import json,sys; print(json.load(sys.stdin)["total_s"])')
    per=$(paste -d' ' <(echo "$c0" | tr ' ' '\n') <(echo "$c1" | tr ' ' '\n') | awk '{printf "%s%.2f", (NR>1?"/":""), ($2-$1)/1e6}')
    tot=$(echo "$per" | tr '/' '\n' | awk '{s+=$1} END{printf "%d", s*1000}')
    echo "$name|$t|$tot|$per|$sum" | tee -a "$OUT"
  done
done
docker update --cpus 0 doris-be pipe-be2 pipe-be3 >/dev/null   # back to unlimited
python3 - "$OUT" <<'PY'
import statistics as st, collections, sys
d = collections.defaultdict(lambda: ([], [], [])); sums = set()
for l in open(sys.argv[1]):
    if "|FAIL" in l:
        print("failed run:", l.strip()[:200]); continue
    n, t, c, per, s = l.rstrip("\n").split("|"); d[n][0].append(float(t)); d[n][1].append(int(c) / 1000); d[n][2].append([float(x) for x in per.split("/")]); sums.add(s)
b = st.median(next(iter(d.values()))[0])
print(f"\n{'variant':<32}{'median s':>9}{'rows/s':>11}{'MB/s':>7}{'vs 1BE':>8}{'BE core-s':>11}  {'per BE (1/2/3)':<16} runs")
for n, (t, c, per) in d.items():
    m = st.median(t)
    pb = "/".join(f"{st.median(p[i] for p in per):.1f}" for i in range(3))
    print(f"{n:<32}{m:>9.3f}{1e6/m:>11,.0f}{567.7/m:>7.0f}{(m/b-1)*100:>+7.0f}%{st.median(c):>11.1f}  {pb:<16} {' '.join(f'{x:.2f}' for x in t)}")
print("Doris checksum identical across all runs and tables:", len(sums) == 1, *sums, sep="\n  ")
PY
