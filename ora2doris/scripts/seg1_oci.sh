#!/usr/bin/env bash
# Segment 1 (Oracle -> OCI, nothing formatted): SDU, prefetch, text define type. Interleaved rounds.
set -euo pipefail
cd "$(dirname "$0")/.."
desc() { echo "(DESCRIPTION=(SDU=$1)(ADDRESS=(PROTOCOL=TCP)(HOST=oracle)(PORT=1521))(CONNECT_DATA=(SERVICE_NAME=FREEPDB1)))"; }
scripts/dev.sh "
: > /tmp/r.txt
for r in \$(seq 1 ${ROUNDS:-5}); do
  for v in 'ezconnect|oracle:1521/FREEPDB1|' 'SDU 64K|$(desc 65535)|' 'SDU 2M|$(desc 2097152)|' 'prefetch 256|oracle:1521/FREEPDB1|--prefetch 256' 'text LVC|oracle:1521/FREEPDB1|LVC'; do
    IFS='|' read -r name dsn extra <<<\"\$v\"
    envs=''; [ \"\$extra\" = LVC ] && envs='ORA2DORIS_TEXT_LVC=1' && extra=''
    out=\$( { env \$envs /usr/bin/time -f 'cpu %U %S' /src/target/release/ora2doris --dsn \"\$dsn\" --user app --password app --table bench_wide --workers 8 --output fetch-only \$extra 2>&1; } | grep -E '^\{|^cpu|error')
    echo \"\$name|\$out\" | tr '\n' ' ' >> /tmp/r.txt; echo >> /tmp/r.txt
    sleep 2
  done
done
python3 - <<'PY'
import json, statistics as st, collections
d = collections.defaultdict(list)
for l in open('/tmp/r.txt'):
    if '{' not in l: print('SKIPPED', l.strip()[:160]); continue
    name, rest = l.split('|', 1)
    j = json.loads(rest[rest.index('{'):rest.rindex('}') + 1]); u, s = rest[rest.index('cpu ') + 4:].split()[:2]
    d[name].append((j['total_s'], j['oracle_read_s'], float(u) + float(s)))
print(f\"{'variant':<16}{'wall s':>8}{'fetch busy':>12}{'client CPU':>12}\")
for n, v in d.items():
    m = lambda i: st.median(x[i] for x in v)
    print(f'{n:<16}{m(0):>8.3f}{m(1):>12.2f}{m(2):>12.2f}')
PY"
