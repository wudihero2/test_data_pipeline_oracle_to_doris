#!/usr/bin/env bash
# Run every Oracle -> Doris implementation (python thin/thick, rust thin; rows/Arrow) with identical settings.
# Usage: ./run_bench.sh [rounds] [impl ...]   (env: THREADS, ARRAY_SIZE, LOAD_BATCH_ROWS, GZIP_LEVEL,
#        FAST_ARRAY_SIZE, COMPRESS, CHUNKS_PER_WORKER for the *-fast impls)
set -euo pipefail
cd "$(dirname "$0")"

ROUNDS=${1:-3}
shift || true
ALL_IMPLS=(python-thin python-thick python-thin-arrow python-thick-arrow rust-thin rust-thin-arrow python-fast rust-fast)
IMPLS=("${@:-${ALL_IMPLS[@]}}")
ARRAY_SIZE=${ARRAY_SIZE:-10000}
LOAD_BATCH_ROWS=${LOAD_BATCH_ROWS:-100000}
GZIP_LEVEL=${GZIP_LEVEL:-1}
FAST_ARRAY_SIZE=${FAST_ARRAY_SIZE:-1000}
COMPRESS=${COMPRESS:-none}
CHUNKS_PER_WORKER=${CHUNKS_PER_WORKER:-4}
THREADS=${THREADS:-1 2 4 8 16}
RESULTS=results/results_$(date +%Y%m%d_%H%M%S).jsonl
mkdir -p results

doris() { docker exec doris-fe mysql -uroot -P9030 -h127.0.0.1 -N -e "$1"; }
CHECKSUM_SQL="SELECT COUNT(*), SUM(amount), SUM(score), SUM(LENGTH(address)), COUNT(remark), COUNT(delivered_at),
  MAX(created_at), SUM(UNIX_TIMESTAMP(order_date)) FROM bench.bench_wide"

command_for() {
  case $1 in
    python-thin)        echo "python bench.py --mode thin" ;;
    python-thick)       echo "python bench.py --mode thick" ;;
    python-thin-arrow)  echo "python bench.py --mode thin --fetch arrow" ;;
    python-thick-arrow) echo "python bench.py --mode thick --fetch arrow" ;;
    rust-thin)          echo "./bench-rust" ;;
    rust-thin-arrow)    echo "./bench-rust --arrow" ;;
    python-fast)        echo "python bench.py --mode thin --fast" ;;
    rust-fast)          echo "./bench-rust --fast" ;;
    *) echo "unknown impl: $1" >&2; exit 1 ;;
  esac
}

# Doris keeps compacting / cleaning for a few seconds after each load; starting the next run
# on top of that adds 1-2 s of noise. Wait for 3 consecutive samples of BE CPU < 25 %.
cooldown() {
  local ok=0 c
  for _ in $(seq 1 30); do
    c=$(docker stats --no-stream --format '{{.CPUPerc}}' doris-be | tr -d '%')
    if awk -v c="$c" 'BEGIN{exit !(c<25)}'; then ok=$((ok + 1)); [ $ok -ge 3 ] && return; else ok=0; fi
  done
}

run() {
  local impl=$1 arr=$ARRAY_SIZE
  [[ $impl == *-fast ]] && arr=$FAST_ARRAY_SIZE
  # FORCE: skip the recycle bin, otherwise every run leaves ~600 MB on disk for a day
  doris "TRUNCATE TABLE bench.bench_wide FORCE"
  cooldown
  local out
  # shellcheck disable=SC2046
  out=$(docker run --rm --network test_doris_pipeline_pipeline \
    -e ARRAY_SIZE="$arr" -e LOAD_BATCH_ROWS="$LOAD_BATCH_ROWS" -e GZIP_LEVEL="$GZIP_LEVEL" -e WORKERS="$WORKERS" \
    -e COMPRESS="$COMPRESS" -e CHUNKS_PER_WORKER="$CHUNKS_PER_WORKER" \
    doris-bench $(command_for "$impl"))
  local checksum
  checksum=$(doris "$CHECKSUM_SQL" | tr '\t' ' ')
  echo "$out" | python3 -c 'import json,sys; d=json.loads(sys.stdin.read()); d["round"]=int(sys.argv[1]); d["doris_checksum"]=sys.argv[2]; print(json.dumps(d))' \
    "$ROUND" "$checksum" | tee -a "$RESULTS"
}

# Warm Oracle buffer cache once so the first implementation isn't penalised.
echo "SELECT /*+ FULL(b) */ COUNT(*), SUM(LENGTH(remark)) FROM bench_wide b;" \
  | docker exec -i oracle sqlplus -s app/app@//localhost/FREEPDB1 >/dev/null

n=${#IMPLS[@]}
for WORKERS in $THREADS; do
  for ROUND in $(seq 1 "$ROUNDS"); do
    # Rotate order each round to spread any ordering bias.
    for i in $(seq 0 $((n - 1))); do
      run "${IMPLS[$(( (i + ROUND - 1) % n ))]}"
    done
  done
done

echo "results: $RESULTS"
python3 - "$RESULTS" <<'EOF'
import json, statistics, sys
rows = [json.loads(l) for l in open(sys.argv[1])]
cols = ["connect_s", "oracle_read_s", "transform_s", "compress_s", "stream_load_s", "total_s"]
r0 = rows[0]
print(f"\nmedian of {max(r['round'] for r in rows)} rounds, array_size={r0['array_size']}, "
      f"load_batch_rows={r0['load_batch_rows']}, gzip_level={r0['gzip_level']}")
print("stage columns are summed over threads; total_s is wall clock")
print("*-fast impls overlap stages: their stage columns are busy time and stream_load_s is only the")
print("wait for Doris after the last byte, so stage columns do not add up to total_s")
print(f"{'impl':<20}{'threads':>8}" + "".join(f"{c:>15}" for c in cols) + f"{'rows/s':>12}")
impls = list(dict.fromkeys(r["impl"] for r in rows))
for w in sorted({r["workers"] for r in rows}):
    for impl in impls:
        rs = [r for r in rows if r["impl"] == impl and r["workers"] == w]
        med = {c: statistics.median(r[c] for r in rs) for c in cols}
        print(f"{impl:<20}{w:>8}" + "".join(f"{med[c]:>15.3f}" for c in cols)
              + f"{rs[0]['rows_loaded'] / med['total_s']:>12,.0f}")
    print()
sums = {r["doris_checksum"] for r in rows}
print("\ndoris checksum identical across all runs:", len(sums) == 1, *sums, sep="\n  ")
EOF
