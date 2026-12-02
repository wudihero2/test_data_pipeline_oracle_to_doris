#!/usr/bin/env bash
# Segment 4 round 3 (report2): table layouts + compressed HTTP bodies, interleaved rounds.
# Every variant uses memtable_on_sink_node:true (the ora2doris default). Needs sql/seg2_tables.sql.
set -euo pipefail
cd "$(dirname "$0")/.."
ROUNDS=${ROUNDS:-5}
OUT=${OUT:-results/seg4_doris3.txt}
doris() { docker exec doris-fe mysql -uroot -P9030 -h127.0.0.1 -N -e "$1"; }
cooldown() { local ok=0 c; for _ in $(seq 1 40); do c=$(docker stats --no-stream --format '{{.CPUPerc}}' doris-be | tr -d '%'); if awk -v c="$c" 'BEGIN{exit !(c<25)}'; then ok=$((ok+1)); [ $ok -ge 3 ] && return; else ok=0; fi; done; }
cpu() { docker exec doris-be sh -c 'grep usage_usec /sys/fs/cgroup/cpu.stat | cut -d" " -f2'; }
S=memtable_on_sink_node:true
VARIANTS=(${VARIANTS:-
"base|w2_base|$S|csv"
"lz4-table|w2_lz4|$S|csv"
"no-compression|w2_none|$S|csv"
"no-sort-key|w2_nokey|$S|csv"
"random+single-tablet|w2_rand|$S,load_to_single_tablet:true|csv"
"random+nokey+single|w2_randnk|$S,load_to_single_tablet:true|csv"
"nokey+lz4|w2_nklz4|$S|csv"
"body-lz4|w2_base|$S,compress_type:LZ4FRAME|csv.lz4"
"body-zstd|w2_base|$S,compress_type:zstd|csv.zst"
})
: > "$OUT"
for r in $(seq 1 "$ROUNDS"); do
  for v in "${VARIANTS[@]}"; do
    IFS='|' read -r name table hdrs ext <<<"$v"
    doris "TRUNCATE TABLE seg.$table FORCE"; cooldown
    files=$(ls target/cmp/wide8.?.$ext | sed 's#^#/w/#')
    c0=$(cpu)
    # shellcheck disable=SC2086
    out=$(docker run --rm --network test_doris_pipeline_pipeline -e HDRS="$hdrs" -v "$PWD":/w doris-bench \
          python /w/scripts/doris_only.py "http://doris-be:8040/api/seg/$table/_stream_load" 1048576 $files)
    c1=$(cpu)
    n=$(doris "SELECT COUNT(*) FROM seg.$table")
    echo "$name $(echo "$out" | grep -o 'wall=[0-9.]*' | cut -d= -f2) $(( (c1 - c0) / 1000 )) $n" | tee -a "$OUT"
  done
done
python3 - "$OUT" <<'PY'
import statistics as s, collections, sys
d = collections.defaultdict(lambda: ([], [], set()))
for l in open(sys.argv[1]):
    n, t, c, rows = l.split(); d[n][0].append(float(t)); d[n][1].append(int(c) / 1000); d[n][2].add(rows)
base = s.median(d["base"][0]) if "base" in d else None
print(f"\n{'variant':<22}{'median s':>9}{'min':>7}{'max':>7}{'vs base':>9}{'BE core-s':>11}  rows")
for n, (t, c, rows) in d.items():
    m = s.median(t)
    print(f"{n:<22}{m:>9.3f}{min(t):>7.2f}{max(t):>7.2f}{(m/base-1)*100 if base else 0:>+8.0f}%{s.median(c):>11.1f}  {','.join(rows)}")
PY
