#!/usr/bin/env bash
# Segments 1+2 (Oracle -> OCI -> CSV, no Doris): interleaved rounds, median wall + CPU.
# usage: scripts/seg12.sh ROUNDS 'name|extra args' ...   (args starting with '@old ' run target/ora2doris-old)
set -euo pipefail
cd "$(dirname "$0")/.."
R=$1; shift
printf '%s\n' "$@" > target/cmp/seg12.variants
scripts/dev.sh "
O='--dsn oracle:1521/FREEPDB1 --user app --password app --table bench_wide --workers 8'
: > /tmp/r.txt
for r in \$(seq 1 $R); do
  while IFS='|' read -r name args; do
    bin=/src/target/release/ora2doris
    case \$args in @old*) bin=/src/target/ora2doris-old; args=\${args#@old };; esac
    out=\$( { /usr/bin/time -f 'cpu %U %S' \$bin \$O \$args 2>&1; } | grep -E '^\{|^cpu|error|ORA-')
    echo \"\$name|\$out\" | tr '\n' ' ' >> /tmp/r.txt; echo >> /tmp/r.txt
    sleep 2   # let Oracle reap the previous run's server processes (ORA-12516 otherwise)
  done < /src/target/cmp/seg12.variants
done
python3 - <<'PY'
import json, statistics as st, collections
d = collections.defaultdict(list)
for l in open('/tmp/r.txt'):
    if '|' not in l: continue
    if '{' not in l or 'cpu ' not in l:
        print('SKIPPED:', l.strip()[:200]); continue
    name, rest = l.split('|', 1)
    j = json.loads(rest[rest.index('{'):rest.rindex('}') + 1])
    u, s = rest[rest.index('cpu ') + 4:].split()[:2]
    d[name].append((j['total_s'], j['oracle_read_s'], j['transform_s'], float(u) + float(s)))
print(f\"{'variant':<30}{'wall s':>8}{'fetch busy':>12}{'format busy':>13}{'client CPU':>12}\")
for n, v in d.items():
    m = lambda i: st.median(x[i] for x in v)
    print(f'{n:<30}{m(0):>8.3f}{m(1):>12.2f}{m(2):>13.2f}{m(3):>12.2f}')
PY"
