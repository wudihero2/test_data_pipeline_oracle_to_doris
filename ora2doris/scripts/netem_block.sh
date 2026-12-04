#!/usr/bin/env bash
# Network-latency matrix for ora2doris (results: results/netem_*.log).
# Needs colima (tc netem runs inside its VM via `colima ssh` + nsenter).
# Block sizes 1-128 MB with delay + 1 Gbit to Doris. Delay is added with tc netem on the client container's
# egress, filtered by destination IP, so "rtt X" = X ms added to every round trip to that host.
#   A: delay to Oracle only, --output null (no Doris writes)
#   B: delay to Doris (BE+FE) only, real 2PC stream loads, different --block-size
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
  [ "$1" = 0 ] && [ -z "${RATE:-}" ] && return
  local d=$1; shift
  ns tc qdisc add dev eth0 root handle 1: prio bands 4 priomap 1 1 1 1 1 1 1 1 1 1 1 1 1 1 1 1
  ns tc qdisc add dev eth0 parent 1:4 handle 40: netem delay ${d}ms ${RATE:-} limit 1000000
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


RATE="rate 1gbit"
echo "== C: delay + 1gbit to Doris only (2PC, workers 8, array 256), 2 rounds =="
for rtt in 0 20; do
  setdelay $rtt $BE $FE
  echo "-- rtt +$rtt ms, 1gbit (probe doris $(probe doris-be 8040))"
  for r in 1 2; do
    for b in 1048576 8388608 33554432 134217728; do
      doris "TRUNCATE TABLE bench.bench_wide FORCE"
      printf 'round %d block %4d MB  ' $r $((b >> 20))
      docker exec $C bash -c "/usr/bin/time -f 'rss %M' timeout 300 /src/target/release/ora2doris --dsn oracle:1521/FREEPDB1 --user app --password app --table bench_wide --no-schema-check --workers 8 --block-size $b --doris-url $URL 2>&1" | python3 -c '
import sys, json
d=None; rss=0; err=[]
for l in sys.stdin:
    if l.startswith("{"): d=json.loads(l)
    elif l.startswith("rss"): rss=int(l.split()[1])//1024
    else: err.append(l.strip())
if not d: print("FAILED", " | ".join(err)[-300:]); sys.exit()
print("total %6.2f s  rows %7d  mb/s %5.0f  rss %4d MB" % (d["total_s"], d["rows_loaded"], d["mb_per_s"], rss))'
    done
  done
done
unset RATE; setdelay 0
echo done
