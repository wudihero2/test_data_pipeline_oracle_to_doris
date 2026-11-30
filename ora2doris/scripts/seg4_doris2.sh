#!/usr/bin/env bash
# Segment 4 shortlist, interleaved rounds (each round runs every variant once) to cancel drift.
set -euo pipefail
cd "$(dirname "$0")/.."
ROUNDS=${ROUNDS:-5}
doris() { docker exec doris-fe mysql -uroot -P9030 -h127.0.0.1 -N -e "$1"; }
cooldown() { local ok=0 c; for _ in $(seq 1 40); do c=$(docker stats --no-stream --format '{{.CPUPerc}}' doris-be | tr -d '%'); if awk -v c="$c" 'BEGIN{exit !(c<25)}'; then ok=$((ok+1)); [ $ok -ge 3 ] && return; else ok=0; fi; done; }
cpu() { docker exec doris-be sh -c 'grep usage_usec /sys/fs/cgroup/cpu.stat | cut -d" " -f2'; }
CSV=$(ls target/cmp/wide8.*.csv | sed 's#^#/w/#')
VARIANTS=("base|seg.w_base|" "lz4|seg.w_lz4|" "sink|seg.w_base|memtable_on_sink_node:true" "lz4+sink|seg.w_lz4|memtable_on_sink_node:true")
: > /tmp/seg4b.txt
for r in $(seq 1 "$ROUNDS"); do
  for v in "${VARIANTS[@]}"; do
    IFS='|' read -r name table hdrs <<<"$v"
    doris "TRUNCATE TABLE $table FORCE"; cooldown
    c0=$(cpu)
    out=$(docker run --rm --network test_doris_pipeline_pipeline -e HDRS="$hdrs" -v "$PWD":/w doris-bench \
          python /w/scripts/doris_only.py "http://doris-be:8040/api/${table%%.*}/${table#*.}/_stream_load" 1048576 $CSV)
    c1=$(cpu)
    echo "$name $(echo "$out" | grep -o 'wall=[0-9.]*' | cut -d= -f2) $(( (c1 - c0) / 1000 ))" | tee -a /tmp/seg4b.txt
  done
done
python3 - <<'PY'
import statistics as s, collections
d = collections.defaultdict(lambda: ([], []))
for l in open("/tmp/seg4b.txt"):
    n, t, c = l.split(); d[n][0].append(float(t)); d[n][1].append(int(c) / 1000)
print(f"\n{'variant':<10}{'median s':>10}{'min':>7}{'max':>7}{'BE core-s':>11}")
for n, (t, c) in d.items():
    print(f"{n:<10}{s.median(t):>10.3f}{min(t):>7.2f}{max(t):>7.2f}{s.median(c):>11.1f}")
PY
