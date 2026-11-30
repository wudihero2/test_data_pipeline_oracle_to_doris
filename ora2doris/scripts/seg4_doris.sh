#!/usr/bin/env bash
# Segment 4 (Doris write) alone: pre-made files -> 8 concurrent stream loads, 3 rounds per variant.
# Prints median wall time and BE CPU seconds.
set -euo pipefail
cd "$(dirname "$0")/.."
ROUNDS=${ROUNDS:-3}
doris() { docker exec doris-fe mysql -uroot -P9030 -h127.0.0.1 -N -e "$1"; }
cooldown() { local ok=0 c; for _ in $(seq 1 40); do c=$(docker stats --no-stream --format '{{.CPUPerc}}' doris-be | tr -d '%'); if awk -v c="$c" 'BEGIN{exit !(c<25)}'; then ok=$((ok+1)); [ $ok -ge 3 ] && return; else ok=0; fi; done; }
cpu() { docker exec doris-be sh -c 'grep usage_usec /sys/fs/cgroup/cpu.stat | cut -d" " -f2'; }
becfg() { docker exec doris-be curl -s -X POST "http://127.0.0.1:8040/api/update_config?$1" >/dev/null; }
CSV=$(ls target/cmp/wide8.*.csv | sed 's#^#/w/#'); ARW=$(ls target/cmp/wide8.*.arrow | sed 's#^#/w/#')
run() {  # name table format hdrs files
  local name=$1 table=$2 fmt=$3 hdrs=$4; shift 4
  local ts=() cs=()
  for _ in $(seq 1 "$ROUNDS"); do
    doris "TRUNCATE TABLE $table FORCE"; cooldown
    local c0 c1 out; c0=$(cpu)
    out=$(docker run --rm --network test_doris_pipeline_pipeline -e FORMAT="$fmt" -e HDRS="$hdrs" -v "$PWD":/w doris-bench \
          python /w/scripts/doris_only.py "http://doris-be:8040/api/${table%%.*}/${table#*.}/_stream_load" 1048576 "$@")
    c1=$(cpu)
    [[ $out == *"ok=True"* ]] || { echo "$name FAILED: $out"; return; }
    ts+=("$(echo "$out" | grep -o 'wall=[0-9.]*' | cut -d= -f2)"); cs+=("$(( (c1 - c0) / 1000 ))")
  done
  python3 -c "import statistics as s,sys; t=[float(x) for x in sys.argv[2].split()]; c=[int(x)/1000 for x in sys.argv[3].split()]; print(f'{sys.argv[1]:<34} median {s.median(t):.3f}s  (runs {\" \".join(f\"{x:.2f}\" for x in t)})  BE cpu {s.median(c):.1f} core-s')" "$name" "${ts[*]}" "${cs[*]}"
}
run "csv  base (8 buckets, default)" seg.w_base csv "" $CSV
run "csv  compression LZ4"           seg.w_lz4  csv "" $CSV
run "csv  compression ZSTD"          seg.w_zstd csv "" $CSV
run "csv  4 buckets"                 seg.w_b4   csv "" $CSV
run "csv  16 buckets"                seg.w_b16  csv "" $CSV
run "csv  memtable_on_sink_node"     seg.w_base csv "memtable_on_sink_node:true" $CSV
becfg "memtable_flush_running_count_limit=8"
run "csv  BE flush running limit 8"  seg.w_base csv "" $CSV
becfg "memtable_flush_running_count_limit=2"
run "arrow base"                     seg.w_base arrow "" $ARW
run "arrow compression LZ4"          seg.w_lz4  arrow "" $ARW
