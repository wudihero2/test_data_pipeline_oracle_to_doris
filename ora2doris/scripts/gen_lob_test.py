"""LOB_TEST (CLOB/NCLOB/BLOB), LONG_TEST (LONG), LONGRAW_TEST (LONG RAW) with awkward content."""
import os, random, sys
import oracledb

N = int(sys.argv[1]) if len(sys.argv) > 1 else 20000
rnd = random.Random(7)
conn = oracledb.connect(user="app", password="app", dsn=os.environ.get("ORA_DSN", "oracle:1521/FREEPDB1"))
cur = conn.cursor()
for t in ("lob_test", "long_test", "longraw_test"):
    try: cur.execute(f"DROP TABLE {t} PURGE")
    except oracledb.DatabaseError: pass
cur.execute("CREATE TABLE lob_test (id NUMBER(10) PRIMARY KEY, c CLOB, nc NCLOB, b BLOB, note VARCHAR2(100))")
cur.execute("CREATE TABLE long_test (id NUMBER(10) PRIMARY KEY, l LONG)")
cur.execute("CREATE TABLE longraw_test (id NUMBER(10) PRIMARY KEY, lr LONG RAW)")

WORDS = ["alpha", "beta", "中文", "資料", "測試", "line\nbreak", "tab\there", "quote\"d", "back\\slash", "ctrl\x01sep",
         "emoji😀", "Ω", "x" * 50, "  ", "\r\n"]
def size():
    k = rnd.random()
    return rnd.randint(0, 900) if k < 0.7 else rnd.randint(1000, 20000) if k < 0.95 else rnd.randint(20000, 300000)
def text(n):
    out, l = [], 0
    while l < n:
        w = rnd.choice(WORDS); out.append(w); l += len(w.encode())
    return " ".join(out)[: max(n, 1)]

rows = []
for i in range(1, N + 1):
    c = None if rnd.random() < 0.05 else text(size())
    nc = None if rnd.random() < 0.3 else "王小明的備註 " + text(rnd.randint(0, 3000))
    b = None if rnd.random() < 0.2 else rnd.randbytes(rnd.choice([0, 1, 16, 500, 5000, 60000]) or 1)
    rows.append((i, c, nc, b, f"row {i}"))
cur.setinputsizes(None, oracledb.DB_TYPE_CLOB, oracledb.DB_TYPE_NCLOB, oracledb.DB_TYPE_BLOB, None)
for k in range(0, len(rows), 500):
    cur.executemany("INSERT INTO lob_test VALUES (:1, :2, :3, :4, :5)", rows[k:k + 500])
cur.setinputsizes(None, oracledb.DB_TYPE_LONG)
cur.executemany("INSERT INTO long_test VALUES (:1, :2)", [(i, None if i % 17 == 0 else text(size())) for i in range(1, 5001)])
cur.setinputsizes(None, oracledb.DB_TYPE_LONG_RAW)
cur.executemany("INSERT INTO longraw_test VALUES (:1, :2)", [(i, None if i % 13 == 0 else rnd.randbytes(rnd.randint(1, 40000))) for i in range(1, 2001)])
conn.commit()
# one oversized CLOB (2 MB) in a separate table to test --lob-max-bytes
try: cur.execute("DROP TABLE lob_big PURGE")
except oracledb.DatabaseError: pass
cur.execute("CREATE TABLE lob_big (id NUMBER, c CLOB)")
cur.setinputsizes(oracledb.DB_TYPE_CLOB)
cur.execute("INSERT INTO lob_big VALUES (1, :1)", ["A" * 2_000_000])
cur.execute("INSERT INTO lob_big VALUES (2, :1)", ["small"])
conn.commit()
for t in ("lob_test", "long_test", "longraw_test", "lob_big"):
    print(t, cur.execute(f"SELECT COUNT(*) FROM {t}").fetchone()[0])
print("clob MB", round(cur.execute("SELECT SUM(DBMS_LOB.GETLENGTH(c)) FROM lob_test").fetchone()[0] / 1e6, 1))
