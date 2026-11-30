"""Runs test_case.json against ora2doris: per case one Oracle table + one Doris table, the tool,
then the expectation (exact / null / reject / plan_error / exact_from_oracle); then the
reconciliation checks. Run inside the ora2doris-test image:

  docker run --rm --network test_doris_pipeline_pipeline -v "$PWD":/src ora2doris-test \
      python /src/scripts/run_test_cases.py [ID-prefix ...]
"""
import hashlib, json, math, os, re, struct, subprocess, sys, time, uuid
import oracledb, pymysql

SPEC = json.load(open("/src/test_case.json"))
TOOL = os.environ.get("TOOL", "/src/target/release/ora2doris")
ORA = dict(user="app", password="app", dsn="oracle:1521/FREEPDB1")
RUN = uuid.uuid4().hex[:6]
oracledb.defaults.fetch_lobs = False


def ora():
    return oracledb.connect(**ORA)


def doris(session=None):
    c = pymysql.connect(host="doris-fe", port=9030, user="root", password="", autocommit=True, charset="utf8mb4")
    with c.cursor() as cur:
        cur.execute("CREATE DATABASE IF NOT EXISTS tc")
        for k, v in (session or {}).items():
            cur.execute(f"SET {k} = {v}")
    return c


def dq(conn, sql, args=None):
    with conn.cursor() as cur:
        cur.execute(sql, args)
        return cur.fetchall() if cur.description else None


def oexec(conn, sql, args=None, ignore=()):
    cur = conn.cursor()
    try:
        cur.execute(sql, args or [])
    except oracledb.DatabaseError as e:
        if not any(code in str(e) for code in ignore):
            raise


# ---------------------------------------------------------------------------------------------
# Oracle side
TYPE_SETUP = [
    "CREATE OR REPLACE TYPE tc_obj AS OBJECT (a NUMBER, b VARCHAR2(10))",
    "CREATE OR REPLACE TYPE tc_varr AS VARRAY(3) OF NUMBER",
    "CREATE OR REPLACE TYPE tc_ntab AS TABLE OF NUMBER",
]
SPECIAL_TYPES = {
    "user-defined OBJECT TYPE": "tc_obj",
    "VARRAY": "tc_varr",
    "NESTED TABLE": "tc_ntab",
    "VECTOR": "VECTOR(3, FLOAT32)",
}


def gen_value(g):
    if "hex_repeat" in g:
        return bytes.fromhex(g["hex_repeat"]) * g["count"]
    return g.get("prefix", "") + g["unit"] * g["count"] + g.get("suffix", "")


def bind_type(otype):
    t = otype.upper()
    for k, v in [("NCLOB", oracledb.DB_TYPE_NCLOB), ("CLOB", oracledb.DB_TYPE_CLOB), ("BLOB", oracledb.DB_TYPE_BLOB),
                 ("LONG RAW", oracledb.DB_TYPE_LONG_RAW), ("LONG", oracledb.DB_TYPE_LONG), ("NVARCHAR2", oracledb.DB_TYPE_NVARCHAR),
                 ("RAW", oracledb.DB_TYPE_RAW)]:
        if t.startswith(k):
            return v
    return None


def setup_oracle(conn, case, tname):
    otype = SPECIAL_TYPES.get(case["oracle_type"], case["oracle_type"])
    oexec(conn, f"DROP TABLE {tname} PURGE", ignore=("ORA-00942",))
    ddl = f"CREATE TABLE {tname} (id NUMBER(10) PRIMARY KEY, c {otype})"
    if case["oracle_type"] == "NESTED TABLE":
        ddl += f" NESTED TABLE c STORE AS {tname}_nt"
    if case.get("oracle_requires") == "index-organized table":
        ddl += " ORGANIZATION INDEX OVERFLOW"
    try:
        oexec(conn, ddl)
    except oracledb.DatabaseError as e:
        if otype != "SDO_GEOMETRY":
            return f"environment: cannot create {otype}: {str(e).splitlines()[0]}"
        # Oracle Free without Spatial: a same-named object type stands in for MDSYS.SDO_GEOMETRY
        oexec(conn, "CREATE OR REPLACE TYPE sdo_geometry AS OBJECT (sdo_gtype NUMBER, sdo_srid NUMBER)", ignore=("ORA-02303",))
        oexec(conn, ddl)
    for k, v in (case.get("oracle_insert_session") or {}).items():
        oexec(conn, f"ALTER SESSION SET {k} = '{v}'")
    cur = conn.cursor()
    if "oracle_value_gen" in case:
        bt = bind_type(case["oracle_type"])
        if bt:
            cur.setinputsizes(None, bt)
        cur.execute(f"INSERT INTO {tname} (id, c) VALUES (:1, :2)", [1, gen_value(case["oracle_value_gen"])])
    elif case.get("oracle_value_sql") is None:
        cur.execute(f"INSERT INTO {tname} (id) VALUES (1)")
        if case["oracle_type"] in ("ROWID", "UROWID"):
            cur.execute(f"UPDATE {tname} SET c = ROWID")
    else:
        cur.execute(f"INSERT INTO {tname} (id, c) VALUES (1, {case['oracle_value_sql']})")
    conn.commit()
    oexec(conn, "ALTER SESSION SET TIME_ZONE = DBTIMEZONE")
    return None


# ---------------------------------------------------------------------------------------------
# tool
def tool_args(case, tname, dtable, label):
    args = ["--dsn", ORA["dsn"], "--user", ORA["user"], "--password", ORA["password"], "--table", tname,
            "--doris-url", f"http://doris-be:8040/api/tc/{dtable}/_stream_load", "--doris-fe", "http://doris-fe:8030",
            "--label", label]
    opts = dict(SPEC["conventions"]["default_tool_args"])
    opts.update(case.get("tool_args") or {})
    for k, v in opts.items():
        v = v.replace("<COL>", "C")
        if k == "--eudc-map":
            v = "/src/" + v
        args += [k, v]
    if "extract_sql" in case:
        args += ["--columns", f"id, {case['extract_sql']} c"]
    return args


def run_tool(args):
    for attempt in range(4):
        p = subprocess.run([TOOL] + args, capture_output=True, text=True, timeout=600)
        if "ORA-12516" in p.stderr or "ORA-12519" in p.stderr:
            time.sleep(3)  # Oracle Free process limit right after many connections
            continue
        break
    stats = {}
    for line in p.stdout.splitlines():
        if line.startswith("{"):
            stats = json.loads(line)
    return p.returncode, stats, p.stderr


# ---------------------------------------------------------------------------------------------
# checks
def bits(s, width):
    v = float(s)
    if math.isnan(v):
        return "NaN"
    return struct.pack(">f" if width == 4 else ">d", v).hex().upper()


def evaluate(case, rc, stats, err, dconn, dtable, oconn, tname):
    exp = case["expect"]
    rows = dq(dconn, f"SELECT CAST(c AS STRING), HEX(CAST(c AS STRING)), CHAR_LENGTH(CAST(c AS STRING)), "
                     f"LENGTH(CAST(c AS STRING)), MD5(CAST(c AS STRING)), c IS NULL FROM tc.{dtable}")
    n = len(rows)
    last_err = (err.strip().splitlines() or [""])[-1]
    if exp == "plan_error":
        if rc != 3:
            return False, f"expected plan error (exit 3), got exit {rc}: {last_err[:200]}"
        if n:
            return False, f"plan error but Doris has {n} rows"
        if not re.search(r"\bC\b", err):
            return False, f"plan error does not name the column: {last_err[:200]}"
        return True, last_err[:160]
    if exp == "reject":
        if rc == 0:
            return False, f"expected the job to fail; it succeeded and Doris has {n} row(s): {rows[:1]}"
        if n:
            return False, f"job failed but Doris kept {n} row(s) (not atomic)"
        if not re.search(r"\bcolumn C\b|\bC\b", err):
            return False, f"error does not name the column: {last_err[:200]}"
        return True, (last_err if rc != 3 else "plan: " + last_err)[:160]
    if rc != 0:
        return False, f"exit {rc}: {last_err[:300]}"
    if n != 1:
        return False, f"Doris has {n} rows, expected 1"
    sval, shex, chars, nbytes, md5, isnull = rows[0]
    if exp == "null":
        return (bool(isnull), "NULL" if isnull else f"expected NULL, got {sval!r}")
    if isnull:
        return False, "got NULL"
    if exp == "exact_from_oracle":
        want = oconn.cursor().execute(f"SELECT {case['expected_oracle_sql']} FROM {tname} WHERE id = 1").fetchone()[0]
        return (sval == want, f"{sval!r}" if sval == want else f"got {sval!r}, Oracle says {want!r}")
    if "expected_invalid_count" in case and stats.get("invalid_text") != case["expected_invalid_count"]:
        return False, f"invalid count {stats.get('invalid_text')} != {case['expected_invalid_count']}"
    if "expected_bits" in case:
        w = 4 if case["doris_type"].upper().startswith("FLOAT") else 8
        got = bits(sval, w)
        want = "NaN" if case["doris_value"] == "NaN" else case["expected_bits"].upper()
        return got == want, f"{sval} bits {got}" + ("" if got == want else f" != {want}")
    if case.get("doris_value_check"):
        chk = case["doris_value_check"]
        ok = chars == chk["chars"] and nbytes == chk["utf8_bytes"] and md5 == chk["md5_utf8"]
        return ok, f"chars {chars} bytes {nbytes} md5 {md5}" + ("" if ok else f" != {chk}")
    if case["doris_type"].upper() == "JSON":
        ok = json.loads(sval) == json.loads(case["doris_value"])
        return ok, f"{sval}" + ("" if ok else f" != {case['doris_value']}")
    if case.get("doris_value_utf8_hex") is not None:
        ok = shex.upper() == case["doris_value_utf8_hex"].upper()
        return ok, f"hex {shex}" + ("" if ok else f" != {case['doris_value_utf8_hex']}")
    alts = [case["doris_value"]] + (case.get("accept_alternatives") or [])
    return sval in alts, f"{sval!r}" + ("" if sval in alts else f" != {case['doris_value']!r}")


def run_case(case, oconn):
    tname = "TC_" + case["id"].replace("-", "_")
    dtable = tname.lower()
    dconn = doris(case.get("doris_session"))
    dtype = case["doris_type"] if case["doris_type"] != "-" else "STRING"
    dq(dconn, f"DROP TABLE IF EXISTS tc.{dtable} FORCE")
    dq(dconn, f"CREATE TABLE tc.{dtable} (id BIGINT, c {dtype}) DUPLICATE KEY(id) DISTRIBUTED BY HASH(id) BUCKETS 1 "
              f"PROPERTIES ('replication_num' = '1')")
    env_problem = setup_oracle(oconn, case, tname)
    if env_problem:
        return "SKIP", env_problem, None
    rc, stats, err = run_tool(tool_args(case, tname, dtable, f"{dtable}_{RUN}"))
    ok, detail = evaluate(case, rc, stats, err, dconn, dtable, oconn, tname)
    return ("PASS" if ok else "FAIL"), detail, err


# ---------------------------------------------------------------------------------------------
# reconciliation (RECON-001..007) on multi-column, multi-row tables
RECON_ORA = """CREATE TABLE TC_RECON (id NUMBER(10), n NUMBER, s VARCHAR2(100 CHAR), d DATE,
  ts TIMESTAMP(6), f BINARY_DOUBLE)"""
RECON_DORIS = """CREATE TABLE tc.{t} (id BIGINT, n DECIMAL(12,2), s VARCHAR(400), d DATETIME, ts DATETIME(6), f DOUBLE)
  {keys} DISTRIBUTED BY HASH(id) BUCKETS 4 PROPERTIES ('replication_num' = '1')"""


def recon(oconn):
    res = []
    add = lambda i, ok, d: res.append((i, "PASS" if ok else "FAIL", d))
    oexec(oconn, "DROP TABLE TC_RECON PURGE", ignore=("ORA-00942",))
    oexec(oconn, RECON_ORA)
    cur = oconn.cursor()
    cur.execute("""INSERT INTO TC_RECON
      SELECT level, ROUND(DBMS_RANDOM.VALUE(-1e9, 1e9), 2), 'row ' || level || CASE WHEN MOD(level, 7) = 0 THEN ' 中文' END,
             DATE '2000-01-01' + level / 1440, TIMESTAMP '2000-01-01 00:00:00' + NUMTODSINTERVAL(level * 1.000001, 'SECOND'),
             level / 3 FROM dual CONNECT BY level <= 300000""")
    cur.execute("INSERT INTO TC_RECON (id) VALUES (900001)")                      # all NULL except id
    cur.execute("INSERT INTO TC_RECON VALUES (900002, 1.5, 'dup', DATE '2024-01-01', TIMESTAMP '2024-01-01 00:00:00', 0.5)")
    cur.execute("INSERT INTO TC_RECON VALUES (900002, 1.5, 'dup', DATE '2024-01-01', TIMESTAMP '2024-01-01 00:00:00', 0.5)")
    cur.execute("INSERT INTO TC_RECON (id, n, s, d, ts, f) VALUES (NULL, NULL, NULL, NULL, NULL, NULL)")  # every column NULL
    oconn.commit()
    d = doris()
    dq(d, "DROP TABLE IF EXISTS tc.tc_recon FORCE")
    dq(d, RECON_DORIS.format(t="tc_recon", keys="DUPLICATE KEY(id)"))
    label = f"tc_recon_{RUN}"
    args = ["--dsn", ORA["dsn"], "--user", "app", "--password", "app", "--table", "TC_RECON", "--workers", "4",
            "--doris-url", "http://doris-be:8040/api/tc/tc_recon/_stream_load", "--doris-fe", "http://doris-fe:8030",
            "--label", label, "--on-invalid", "error", "--on-delimiter", "quote"]
    rc, st, err = run_tool(args)
    ocount = cur.execute("SELECT COUNT(*) FROM TC_RECON").fetchone()[0]
    dcount = dq(d, "SELECT COUNT(*) FROM tc.tc_recon")[0][0]
    add("RECON-001", rc == 0 and ocount == dcount == st.get("rows_read") == st.get("rows_loaded"),
        f"exit {rc}, oracle {ocount}, doris {dcount}, tool read {st.get('rows_read')} loaded {st.get('rows_loaded')}")
    allnull = dq(d, "SELECT COUNT(*) FROM tc.tc_recon WHERE id IS NULL AND n IS NULL AND s IS NULL AND d IS NULL AND ts IS NULL AND f IS NULL")[0][0]
    add("RECON-002", allnull == 1, f"all-NULL rows in Doris: {allnull}")
    dup = dq(d, "SELECT COUNT(*) FROM tc.tc_recon WHERE id = 900002")[0][0]
    dq(d, "DROP TABLE IF EXISTS tc.tc_recon_uniq FORCE")
    dq(d, RECON_DORIS.format(t="tc_recon_uniq", keys="UNIQUE KEY(id)"))
    _, _, err_u = run_tool([a.replace("tc_recon/_stream_load", "tc_recon_uniq/_stream_load").replace(label, label + "_u") for a in args])
    add("RECON-003", dup == 2 and "UNIQUE_KEYS" in err_u, f"duplicate rows in DUPLICATE KEY table: {dup}; UNIQUE KEY target warned: {'UNIQUE_KEYS' in err_u}")
    o = cur.execute("SELECT SUM(n), MIN(n), MAX(n), SUM(LENGTH(s)), COUNT(*) - COUNT(s), MIN(d), MAX(ts), SUM(f) FROM TC_RECON").fetchone()
    r = dq(d, "SELECT SUM(n), MIN(n), MAX(n), SUM(CHAR_LENGTH(s)), COUNT(*) - COUNT(s), MIN(d), MAX(ts), SUM(f) FROM tc.tc_recon")[0]
    same = [str(o[0]) == str(r[0]).rstrip("0").rstrip(".") or float(o[0]) == float(r[0]), float(o[1]) == float(r[1]), float(o[2]) == float(r[2]),
            int(o[3]) == int(r[3]), int(o[4]) == int(r[4]), o[5] == r[5], o[6] == r[6], abs(float(o[7]) - float(r[7])) < 1e-6 * abs(float(o[7]))]
    add("RECON-004", all(same), f"oracle {o} | doris {r} | per-aggregate match {same}")
    rc2, st2, _ = run_tool(args)
    dcount2 = dq(d, "SELECT COUNT(*) FROM tc.tc_recon")[0][0]
    add("RECON-005", rc2 == 0 and dcount2 == dcount and st2.get("skipped_workers", 0) > 0, f"rerun exit {rc2}, rows {dcount} -> {dcount2}, skipped workers {st2.get('skipped_workers')}")
    # RECON-007 row hash, by id (rows with NULL id / duplicates excluded from the join)
    def norm(v):
        if v is None:
            return "\\N"
        if hasattr(v, "strftime"):
            return v.strftime("%Y-%m-%d %H:%M:%S.%f")
        if isinstance(v, float):
            return repr(v)
        return str(v)
    def h(row):
        return hashlib.md5("\x01".join(norm(x) for x in row).encode()).hexdigest()
    cur.arraysize = 10000
    ohash = {r[0]: h(r) for r in cur.execute("SELECT id, TO_CHAR(n, 'FM9999999999990.00'), s, CAST(d AS TIMESTAMP), ts, f FROM TC_RECON WHERE id < 900000")}
    dh = {}
    with d.cursor() as dc:
        dc.execute("SELECT id, CAST(n AS STRING), s, d, ts, f FROM tc.tc_recon WHERE id < 900000")
        for row in dc.fetchall():
            row = list(row)
            row[3] = row[3].replace(microsecond=0) if row[3] else None
            dh[row[0]] = h(row)
    bad = [k for k in ohash if ohash[k] != dh.get(k)]
    add("RECON-007", not bad and len(ohash) == len(dh), f"{len(ohash)} rows hashed, mismatches {len(bad)} {bad[:3]}")
    # RECON-006: one bad value in a later ROWID range -> whole job fails, nothing visible
    cur.execute("UPDATE TC_RECON SET n = 1.239 WHERE id = 299000")  # 3 decimals into DECIMAL(12,2)
    oconn.commit()
    dq(d, "TRUNCATE TABLE tc.tc_recon")
    rc3, st3, err3 = run_tool([a.replace(label, label + "_bad") for a in args])
    dcount3 = dq(d, "SELECT COUNT(*) FROM tc.tc_recon")[0][0]
    last = (err3.strip().splitlines() or [""])
    named = any("column N" in l and "ROWID" in l for l in last)
    add("RECON-006", rc3 != 0 and dcount3 == 0 and named, f"exit {rc3}, Doris rows after failure {dcount3}, error names column+ROWID: {named} :: "
        + next((l.strip() for l in last if "column N" in l), last[-1])[:200])
    return res


def main():
    only = sys.argv[1:]
    oconn = ora()
    for sql in TYPE_SETUP:
        oexec(oconn, sql, ignore=("ORA-02303",))  # already there with dependent tables
    results = []
    cases = [c for c in SPEC["cases"] if not only or any(c["id"].startswith(o) for o in only)]
    for i, case in enumerate(cases):
        t = time.time()
        try:
            status, detail, err = run_case(case, oconn)
        except Exception as e:  # harness problem, reported as such
            status, detail, err = "ERROR", f"{type(e).__name__}: {e}", ""
        results.append({"id": case["id"], "status": status, "detail": detail, "expect": case["expect"],
                        "oracle_type": case["oracle_type"], "doris_type": case["doris_type"],
                        "simulated_charset": case.get("oracle_db_charset") not in (None, "AL32UTF8"),
                        "stderr_tail": (err or "").strip().splitlines()[-3:], "secs": round(time.time() - t, 2)})
        print(f"[{i + 1:3}/{len(cases)}] {status:5} {case['id']:<13} {case['expect']:<17} {detail[:110]}", flush=True)
    if not only or any(o.startswith("RECON") for o in only):
        for rid, status, detail in recon(oconn):
            results.append({"id": rid, "status": status, "detail": detail, "expect": "recon"})
            print(f"[recon] {status:5} {rid:<13} {detail[:150]}", flush=True)
    os.makedirs("/src/results", exist_ok=True)
    with open("/src/results/test_case_results.json", "w") as f:
        json.dump(results, f, ensure_ascii=False, indent=1)
    from collections import Counter
    print("\nsummary:", dict(Counter(r["status"] for r in results)))


if __name__ == "__main__":
    main()
