"""Check ora2doris quote-mode CSV (enclose '"', escape '\\') for LOB_TEST/LONG_TEST/LONGRAW_TEST
against python-oracledb. usage: python verify_lob.py DIR"""
import glob, sys
import oracledb

def parse(data):
    """Doris CSV with enclose='"' escape='\\', column sep \\x01, line sep \\n."""
    rows, row, i, n = [], [], 0, len(data)
    while i < n:
        if data[i:i + 1] == b'"':
            i += 1; buf = bytearray()
            while True:
                c = data[i]
                if c == 0x5C: buf.append(data[i + 1]); i += 2
                elif c == 0x22: i += 1; break
                else: buf.append(c); i += 1
            val = bytes(buf)
        else:
            j = i
            while j < n and data[j] not in (1, 10): j += 1
            val = data[i:j]; i = j
            if val == b"\\N": val = None
        row.append(val)
        if i >= n or data[i] == 10: rows.append(row); row = []
        i += 1
    return rows

oracledb.defaults.fetch_lobs = False
conn = oracledb.connect(user="app", password="app", dsn="oracle:1521/FREEPDB1")
d = sys.argv[1]
for table, sql, conv in [
    ("lob_test", "SELECT id, c, nc, b, note FROM lob_test", lambda r: [str(r[0]), r[1], r[2], r[3].hex().upper() if r[3] is not None else None, r[4]]),
    ("long_test", "SELECT id, l FROM long_test", lambda r: [str(r[0]), r[1]]),
    ("longraw_test", "SELECT id, lr FROM longraw_test", lambda r: [str(r[0]), r[1].hex().upper() if r[1] is not None else None]),
]:
    cur = conn.cursor(); cur.arraysize = 500
    ref = {r[0]: conv(r) for r in cur.execute(sql)}
    got, bad = 0, 0
    for f in glob.glob(f"{d}/{table}.*.csv"):
        for row in parse(open(f, "rb").read()):
            vals = [None if v is None else v.decode() for v in row]
            want = ref[int(vals[0])]; got += 1
            if vals != want:
                bad += 1
                if bad <= 3:
                    k = next(i for i in range(len(want)) if vals[i] != want[i])
                    print(f"  {table} id={vals[0]} col {k}: got {vals[k]!r:.80} want {want[k]!r:.80}")
    print(f"{table}: {got}/{len(ref)} rows, {bad} mismatches")
