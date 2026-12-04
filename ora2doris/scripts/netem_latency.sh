#!/usr/bin/env bash
# Network-latency matrix for ora2doris (results: results/netem_*.log).
# Needs colima (tc netem runs inside its VM via `colima ssh` + nsenter).
# Delay is added with tc netem on the client container's
# egress, filtered by destination IP, so "rtt X" = X ms added to every round trip to that host.
#   A: delay to Oracle only, --output null (no Doris writes)
#   B: delay to Doris (BE+FE) only, real 2PC stream loads, different --block-size
#   (results/netem_latency.log was produced with array 256 explicitly; B ran on the old default 256)
set -uo pipefail
cd "$(dirname "$0")/.."
NET=test_doris_pipeline_pipeline
ip() { docker inspect -f "{{(index .NetworkSettings.Networks \"$NET\").IPAddress}}" "$1"; }
ORA=$(ip oracle); BE=$(ip doris-be); FE=$(ip doris-fe)
URL=http://doris-be:8040/api/bench/bench_wide/_stream_load
C=netlab
vm() { colima ssh -- sudo "$@"; }
doris() { docker exec doris-fe mysql -uroot -P9030 -h127.0.0.1 -N -e "$1"; }

docker rm -f $C >/dev/null 2>&1
docker run -d --name $C --network $NET -v "$PWD":/src ora2doris-dev sleep infinity >/dev/null
trap 'docker rm -f $C >/dev/null 2>&1' EXIT
PID=$(docker inspect -f '{{.State.Pid}}' $C)
ns() { vm nsenter -t "$PID" -n "$@"; }

# $1 = ms, rest = destination IPs
setdelay() {
  ns tc qdisc del dev eth0 root 2>/dev/null
  [ "$1" = 0 ] && return
  local d=$1; shift
  ns tc qdisc add dev eth0 root handle 1: prio bands 4 priomap 1 1 1 1 1 1 1 1 1 1 1 1 1 1 1 1
  ns tc qdisc add dev eth0 parent 1:4 handle 40: netem delay ${d}ms limit 1000000
  for ip in "$@"; do ns tc filter add dev eth0 parent 1: protocol ip prio 1 u32 match ip dst $ip/32 flowid 1:4; done
}

# connect time to a port ~= 1 round trip (sanity check that netem is active)
probe() {
  docker exec $C bash -c "s=\$(date +%s%N); exec 3<>/dev/tcp/$1/$2; e=\$(date +%s%N); echo \$(( (e-s)/100000 ))" \
    | awk '{printf "%.1f ms", $1/10}'
}

# prints the JSON summary fields we care about
run() {
  docker exec $C timeout 300 /src/target/release/ora2doris --dsn oracle:1521/FREEPDB1 --user app --password app \
    --table bench_wide --no-schema-check "$@" 2>&1 | python3 -c '
import sys, json
d = None; err = []
for l in sys.stdin:
    if l.startswith("{"): d = json.loads(l)
    else: err.append(l.strip())
if not d: print("FAILED", " | ".join(err)[-300:]); sys.exit()
print("total %6.2f s  rows %7d  ora_read %6.1f  transform %5.1f  doris_tail %5.1f" % (
    d["total_s"], d["rows_loaded"] or d["rows_read"], d["oracle_read_s"], d["transform_s"], d["stream_load_s"]))'
}

if [ -n "${SMOKE:-}" ]; then setdelay 5 $ORA; echo "probe oracle $(probe oracle 1521), doris $(probe doris-be 8040)"; run --workers 1 --array-size 256 --output null; setdelay 0; echo "probe after clear $(probe oracle 1521)"; exit; fi
echo "== A: delay to Oracle only (output null) =="
for rtt in 0 1 5 20; do
  setdelay $rtt $ORA
  echo "-- rtt +$rtt ms (probe oracle $(probe oracle 1521), doris $(probe doris-be 8040))"
  for w in 1 8; do
    for a in 256 1000 5000; do
      printf 'workers %d array %5d  ' $w $a
      run --workers $w --array-size $a --output null
    done
  done
done

echo "== B: delay to Doris only (2PC stream load, workers 8, array 256) =="
for rtt in 0 5 20; do
  setdelay $rtt $BE $FE
  echo "-- rtt +$rtt ms (probe oracle $(probe oracle 1521), doris $(probe doris-be 8040))"
  for b in 65536 1048576 8388608; do
    doris "TRUNCATE TABLE bench.bench_wide FORCE"
    printf 'block %5d KB  ' $((b >> 10))
    run --workers 8 --block-size $b --doris-url $URL
  done
done
setdelay 0
echo done
