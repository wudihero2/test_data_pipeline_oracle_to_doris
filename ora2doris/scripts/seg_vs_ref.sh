#!/usr/bin/env bash
# Segments 1 and 2 side by side for ora2doris and the rust-oracle (ODPI-C) reference, per column
# type: fetch-only = segment 1, null - fetch-only = segment 2. Interleaved rounds, medians.
set -euo pipefail
cd "$(dirname "$0")/.."
R=${ROUNDS:-3}
scripts/dev.sh "
NUM=id,cust_id,order_no,qty,status_code,region_id,flag,amount,price,discount,tax,weight,score
TXT=cust_name,email,phone,address,city,country,product_code,product_name,category,remark,tags,currency
DT=order_date,ship_date
TS=created_at,updated_at,delivered_at
: > /tmp/r.txt
for r in \$(seq 1 $R); do
  for g in ALL:'*' NUMBER:\$NUM VARCHAR2:\$TXT DATE:\$DT TIMESTAMP:\$TS; do
    name=\${g%%:*}; cols=\${g#*:}
    for b in ora2doris ora2doris-ref; do
      for mode in fetch-only null; do
        out=\$( { /usr/bin/time -f 'cpu %U %S' /src/target/release/\$b --dsn oracle:1521/FREEPDB1 --user app --password app --table bench_wide --workers 8 --columns \"\$cols\" --output \$mode 2>&1; } | grep -E '^\{|^cpu|error')
        echo \"\$name|\$b|\$mode|\$out\" | tr '\n' ' ' >> /tmp/r.txt; echo >> /tmp/r.txt
        sleep 2
      done
    done
  done
done
cp /tmp/r.txt /src/results/seg_vs_ref.raw
python3 - <<'PY'
import json, statistics as st, collections
d = collections.defaultdict(list)
for l in open('/tmp/r.txt'):
    if '{' not in l: print('SKIPPED', l[:150]); continue
    name, b, mode, rest = l.split('|', 3)
    j = json.loads(rest[rest.index('{'):rest.rindex('}') + 1]); u, s = rest[rest.index('cpu ') + 4:].split()[:2]
    d[(name, b, mode)].append((j['total_s'], float(u) + float(s)))
med = lambda k, i: st.median(x[i] for x in d[k])
print(f\"{'columns':<10}{'impl':<15}{'seg1 wall':>10}{'seg1 cpu':>10}{'seg1+2 wall':>12}{'seg1+2 cpu':>11}{'seg2 cpu':>10}\")
for name in ['ALL', 'NUMBER', 'VARCHAR2', 'DATE', 'TIMESTAMP']:
    for b in ['ora2doris', 'ora2doris-ref']:
        f, n = (name, b, 'fetch-only'), (name, b, 'null')
        if f in d and n in d:
            print(f'{name:<10}{b:<15}{med(f,0):>10.3f}{med(f,1):>10.2f}{med(n,0):>12.3f}{med(n,1):>11.2f}{med(n,1)-med(f,1):>10.2f}')
PY"
