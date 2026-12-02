#!/usr/bin/env bash
# report2: end to end (Oracle -> ora2doris -> Doris), old binary vs SIMD build, Doris table
# layouts and --compress. Interleaved rounds, median wall + Doris BE CPU + checksum per run.
# Needs sql/seg2_tables.sql and target/ora2doris-old (build of the previous commit).
set -euo pipefail
cd "$(dirname "$0")/.."
ROUNDS=${ROUNDS:-7}
OUT=${OUT:-results/e2e_report2.txt}
doris() { docker exec doris-fe mysql -uroot -P9030 -h127.0.0.1 -N -e "$1"; }
cooldown() { local ok=0 c; for _ in $(seq 1 40); do c=$(docker stats --no-stream --format '{{.CPUPerc}}' doris-be | tr -d '%'); if awk -v c="$c" 'BEGIN{exit !(c<25)}'; then ok=$((ok+1)); [ $ok -ge 3 ] && return; else ok=0; fi; done; }
cpu() { docker exec doris-be sh -c 'grep usage_usec /sys/fs/cgroup/cpu.stat | cut -d" " -f2'; }
chk() { doris "SELECT COUNT(*), SUM(amount), SUM(score), SUM(LENGTH(address)), COUNT(remark), MAX(created_at), SUM(UNIX_TIMESTAMP(order_date)) FROM seg.$1" | tr '\t' ' '; }
OLD=/src/target/ora2doris-old NEW=/src/target/release/ora2doris
VARIANTS=(${VARIANTS:-
"old|$OLD|w2_base|"
"new(SIMD)|$NEW|w2_base|"
"new+body-lz4|$NEW|w2_base|--compress@lz4"
"new+body-zstd|$NEW|w2_base|--compress@zstd"
"new+table-nokey-lz4|$NEW|w2_nklz4|"
"new+random-nokey-single|$NEW|w2_randnk|--header@load_to_single_tablet:true"
})
: > "$OUT"
for r in $(seq 1 "$ROUNDS"); do
  for v in "${VARIANTS[@]}"; do
    IFS='|' read -r name bin table extra <<<"$v"
    extra=${extra//@/ }
    doris "TRUNCATE TABLE seg.$table FORCE"; cooldown
    c0=$(cpu)
    # shellcheck disable=SC2086
    out=$(docker run --rm -v "$PWD":/src --network test_doris_pipeline_pipeline ora2doris-dev \
      $bin --dsn oracle:1521/FREEPDB1 --user app --password app --table bench_wide --workers 8 \
      --doris-url http://doris-be:8040/api/seg/$table/_stream_load --no-schema-check $extra 2>/dev/null | tail -1)
    c1=$(cpu)
    t=$(echo "$out" | python3 -c 'import json,sys; print(json.load(sys.stdin)["total_s"])')
    echo "$name|$t|$(( (c1 - c0) / 1000 ))|$(chk "$table")" | tee -a "$OUT"
  done
done
python3 - "$OUT" <<'PY'
import statistics as st, collections, sys
d = collections.defaultdict(lambda: ([], [])); sums = set()
for l in open(sys.argv[1]):
    n, t, c, s = l.rstrip("\n").split("|"); d[n][0].append(float(t)); d[n][1].append(int(c) / 1000); sums.add(s)
base = st.median(d["new(SIMD)"][0]) if "new(SIMD)" in d else None
print(f"\n{'variant':<26}{'median s':>9}{'rows/s':>11}{'MB/s':>7}{'vs new':>8}{'BE core-s':>11}   runs")
for n, (t, c) in d.items():
    m = st.median(t)
    print(f"{n:<26}{m:>9.3f}{1e6/m:>11,.0f}{567.7/m:>7.0f}{(m/base-1)*100 if base else 0:>+7.0f}%{st.median(c):>11.1f}   {' '.join(f'{x:.2f}' for x in t)}")
print("Doris checksum identical across all runs and tables:", len(sums) == 1, *sums, sep="\n  ")
PY
