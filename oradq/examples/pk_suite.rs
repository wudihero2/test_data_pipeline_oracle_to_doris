//! End-to-end test of oradq against real Oracle + Doris, one table per primary-key type
//! (integer, 38-digit, decimal, VARCHAR2 with CJK/quotes/backslash/emoji, CHAR, NVARCHAR2,
//! DATE, TIMESTAMP, TIMESTAMP WITH LOCAL TIME ZONE, composite keys).
//!
//! Per case: create the Oracle table (DQPK_*), load it into Doris (dqpk.pk_*) with ora2doris,
//! then
//!   1. full compare and sample compare must both find nothing (and no checksum difference:
//!      the canonical text of every key type matches on both sides);
//!   2. plant differences in Doris: 2 rows deleted, 1 extra row, 1 duplicated row, 1 row with
//!      changed values;
//!   3. full compare and a sample larger than the table must find exactly those;
//!   4. a small sample must report nothing that was not planted.
//!
//! Large scale (--rows N > 100000): steps 1-3 with a 100k-key sample instead of the complete
//! and small samples, timings per step, and the execution plans checked: Oracle sample via a
//! SAMPLE scan, Oracle lookups via an index (no full scan), Doris lookups using the short-key
//! index (profile RowsKeyRangeFiltered > 0). --drop removes each table pair after its case.
//!
//! run in the dev container:
//!   ./dev.sh "cargo run --release --example pk_suite [case ...]"
//!   ./dev.sh "cargo run --release --example pk_suite -- --rows 10000000 --drop [case ...]"
//! --workers N: sessions for oradq / ora2doris (default 8); --pause S: rest S seconds between
//! cases; STEP_TIMEOUT (default 180 s): a step running longer is killed with its Oracle
//! sessions (WATCHDOG line), so a query that lost its index cannot keep the machine busy.
use std::process::Command;

use mysql::prelude::Queryable;
use ora2doris::oci::{Conn, Env};

struct Case {
    name: &'static str,
    /// Oracle key columns: (name, type, value expression of `level`)
    keys: &'static [(&'static str, &'static str, &'static str)],
    /// Doris key column types, in order
    doris: &'static [&'static str],
    /// Doris expressions making a new, unused key from the row's key (the planted extra row)
    extra: &'static [&'static str],
}

const CASES: &[Case] = &[
    Case { name: "int", keys: &[("K", "NUMBER(10)", "level * 7 - 50000")], doris: &["BIGINT"], extra: &["k + 100000000"] },
    Case {
        name: "num38",
        keys: &[("K", "NUMBER(38)", "POWER(10, 30) + level * 10000000000")],
        doris: &["DECIMAL(38,0)"],
        extra: &["k + 1"],
    },
    Case { name: "dec", keys: &[("K", "NUMBER(12,3)", "level / 8 - 100")], doris: &["DECIMAL(12,3)"], extra: &["k + 10000000"] },
    Case {
        name: "varchar",
        keys: &[(
            "K",
            "VARCHAR2(60 CHAR)",
            "'k_' || level || CASE MOD(level, 5) WHEN 0 THEN TO_CHAR(UNISTR('\\4E2D\\6587')) WHEN 1 THEN 'it''s' WHEN 2 THEN '\\x\\' WHEN 3 THEN ' sp ' ELSE TO_CHAR(UNISTR('\\D83D\\DE00')) END",
        )],
        doris: &["VARCHAR(240)"],
        extra: &["concat(k, '_extra')"],
    },
    Case { name: "char", keys: &[("K", "CHAR(12)", "'C' || level")], doris: &["VARCHAR(12)"], extra: &["concat('Z', substr(k, 1, 10))"] },
    Case {
        name: "nvarchar",
        keys: &[("K", "NVARCHAR2(30)", "'n_' || level || UNISTR('\\4E2D')")],
        doris: &["VARCHAR(120)"],
        extra: &["concat(k, 'x')"],
    },
    Case { name: "date", keys: &[("K", "DATE", "DATE '1990-01-01' + level * 7 / 86400")], doris: &["DATETIME"], extra: &["date_add(k, interval 100 year)"] },
    Case {
        name: "timestamp",
        keys: &[("K", "TIMESTAMP(6)", "TIMESTAMP '2000-01-01 00:00:00' + NUMTODSINTERVAL(level * 1.000123, 'SECOND')")],
        doris: &["DATETIME(6)"],
        extra: &["date_add(k, interval 100 year)"],
    },
    Case {
        // TIMESTAMP WITH TIME ZONE cannot be a key in Oracle (ORA-02329); LOCAL TIME ZONE can
        name: "tsltz",
        keys: &[(
            "K",
            "TIMESTAMP(6) WITH LOCAL TIME ZONE",
            "CAST(FROM_TZ(TIMESTAMP '2000-01-01 00:00:00' + NUMTODSINTERVAL(level * 1.000123, 'SECOND'), CASE MOD(level, 3) WHEN 0 THEN '+08:00' WHEN 1 THEN '-05:00' ELSE '+00:00' END) AS TIMESTAMP WITH LOCAL TIME ZONE)",
        )],
        doris: &["DATETIME(6)"],
        extra: &["date_add(k, interval 100 year)"],
    },
    Case {
        name: "comp2",
        keys: &[("A", "VARCHAR2(20)", "'g' || MOD(level, 50)"), ("B", "NUMBER(10)", "level")],
        doris: &["VARCHAR(80)", "BIGINT"],
        extra: &["a", "b + 100000000"],
    },
    Case {
        name: "comp3",
        keys: &[
            ("A", "NUMBER(5)", "MOD(level, 7)"),
            ("B", "DATE", "DATE '2020-01-01' + MOD(level, 100)"),
            ("C", "VARCHAR2(30 CHAR)", "'c' || level || UNISTR('\\4E2D')"),
        ],
        doris: &["SMALLINT", "DATETIME", "VARCHAR(120)"],
        extra: &["a", "b", "concat(c, 'x')"],
    },
];

#[derive(Debug, Default, PartialEq)]
struct Counts {
    missing: u32,
    extra: u32,
    dup: u32,
    value: u32,
}

struct Run {
    rc: i32,
    out: String,
    counts: Counts,
    seg_diff: Option<u64>,
}

fn env(k: &str, d: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| d.to_string())
}

/// Watchdog for one child process: past STEP_TIMEOUT seconds (default 180; a step normally
/// takes seconds) the child is killed and so are the test user's other Oracle sessions (a
/// query keeps running in Oracle after its client dies), so a runaway plan cannot keep the
/// machine busy. Returns (exit code, stdout+stderr); exit code -9 = killed.
fn run_guarded(cmd: &mut Command, what: &str) -> (i32, String) {
    use std::io::Read;
    let limit = std::time::Duration::from_secs(env("STEP_TIMEOUT", "180").parse().unwrap_or(180));
    let mut child = cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().expect("spawn");
    // drain the pipes in threads so a chatty child cannot block on a full pipe
    let mut so = child.stdout.take().unwrap();
    let mut se = child.stderr.take().unwrap();
    let ho = std::thread::spawn(move || {
        let mut b = String::new();
        let _ = so.read_to_string(&mut b);
        b
    });
    let he = std::thread::spawn(move || {
        let mut b = String::new();
        let _ = se.read_to_string(&mut b);
        b
    });
    let t = std::time::Instant::now();
    let code = loop {
        if let Some(st) = child.try_wait().expect("wait") {
            break st.code().unwrap_or(-1);
        }
        if t.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            kill_app_sessions();
            println!("WATCHDOG {what}: still running after {} s, killed it and its Oracle sessions", limit.as_secs());
            break -9;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    (code, ho.join().unwrap_or_default() + &he.join().unwrap_or_default())
}

/// Kills every active session of the test user except the harness's own (OWN_SID).
fn kill_app_sessions() {
    let Ok(sys) = Conn::connect(env_static(), "system", &env("ORA_SYSTEM_PASSWORD", "oracle"), "oracle:1521/FREEPDB1") else { return };
    let own = OWN_SID.get().cloned().unwrap_or_else(|| "0".into());
    let q = "'";
    let _ = sys.execute(&format!(
        "BEGIN FOR s IN (SELECT sid, serial# FROM v$session WHERE username = 'APP' AND status = 'ACTIVE' AND sid <> {own}) LOOP \
         BEGIN EXECUTE IMMEDIATE 'ALTER SYSTEM KILL SESSION {q}{q}{q} || s.sid || {q},{q} || s.serial# || {q}{q}{q} IMMEDIATE'; \
         EXCEPTION WHEN OTHERS THEN NULL; END; END LOOP; END;"
    ));
}

static OWN_SID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
static ENV: std::sync::OnceLock<&'static Env> = std::sync::OnceLock::new();

fn env_static() -> &'static Env {
    ENV.get_or_init(|| Box::leak(Box::new(Env::new(Some("AL32UTF8"), Some("AL32UTF8")).unwrap())))
}

fn oradq(table: &str, dtable: &str, extra: &[&str]) -> Run {
    let bin = env("ORADQ", "/work/oradq/target/release/oradq");
    let mut args = vec![
        "--dsn", "oracle:1521/FREEPDB1", "--user", "app", "--password", "app", "--table", table, "--doris-host", "doris-fe",
        "--doris-table", dtable, "--recheck-delay", "0",
    ];
    args.extend_from_slice(extra);
    let (code, out) = run_guarded(Command::new(bin).args(&args), &format!("oradq {table} {}", extra.join(" ")));
    let num = |k: &str| -> u32 {
        out.split(&format!("{k}=")).nth(1).and_then(|s| s.split(|c: char| !c.is_ascii_digit()).next()).and_then(|s| s.parse().ok()).unwrap_or(0)
    };
    let counts = Counts { missing: num("missing_in_doris"), extra: num("extra_in_doris"), dup: num("duplicate_in_doris"), value: num("value_diff") };
    let seg_diff = out
        .split(" at level 0, ")
        .nth(1)
        .and_then(|s| s.split(' ').next())
        .and_then(|s| s.replace(',', "").parse().ok());
    Run { rc: code, out, counts, seg_diff }
}

/// "oracle     N full table scan(s)" of an oradq report.
fn ora_scans(out: &str) -> String {
    out.split(" full table scan(s)").next().and_then(|s| s.rsplit(' ').next()).unwrap_or("?").to_string()
}

/// Text of one "plan:" section of oradq --show-plans output.
fn plan_section<'a>(out: &'a str, title: &str) -> &'a str {
    out.split("  plan: ").find(|s| s.starts_with(title)).unwrap_or("")
}

fn secs(out: &str, marker: &str) -> String {
    // "looked up ... in 2.6 s (...)" / "sampled ..., 0.2 s" -> the seconds on the marker's line
    let Some(l) = out.lines().find(|l| l.trim_start().starts_with(marker)) else { return String::new() };
    let tail = match l.rfind(" in ") {
        Some(i) => &l[i + 4..],
        None => l.rsplit(", ").next().unwrap_or(""),
    };
    tail.split_whitespace().next().unwrap_or("").to_string()
}

fn total_secs(out: &str) -> f64 {
    out.lines().find(|l| l.trim_start().starts_with("time")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse().ok()).unwrap_or(0.0)
}

fn main() {
    let mut only: Vec<String> = Vec::new();
    let mut rows: u64 = 20_000;
    let mut drop_after = false;
    // sessions per tool run, and a rest between cases: keep the laptop from running flat out
    let mut workers = String::from("8");
    let mut pause: u64 = 0;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--rows" => rows = args.next().and_then(|v| v.parse().ok()).expect("--rows N"),
            "--drop" => drop_after = true,
            "--workers" => workers = args.next().expect("--workers N"),
            "--pause" => pause = args.next().and_then(|v| v.parse().ok()).expect("--pause SECONDS"),
            _ => only.push(a),
        }
    }
    let big = rows > 100_000;
    ora2doris::convert::init_cp950(None).ok();
    let oenv: &'static Env = env_static();
    let oc = Conn::connect(oenv, "app", "app", "oracle:1521/FREEPDB1").expect("oracle");
    if let Ok(r) = oc.query_strings("SELECT SYS_CONTEXT('USERENV', 'SID') FROM dual", &[]) {
        let _ = OWN_SID.set(r[0][0].clone().unwrap_or_default());
    }
    // SYSTEM (local test database) to read V$SQL; skipped when it cannot connect
    let sys = Conn::connect(oenv, "system", &env("ORA_SYSTEM_PASSWORD", "oracle"), "oracle:1521/FREEPDB1").ok();
    let pool = mysql::Pool::new(mysql::OptsBuilder::new().ip_or_hostname(Some("doris-fe")).tcp_port(9030).user(Some("root"))).unwrap();
    let mut dc = pool.get_conn().expect("doris");
    dc.query_drop("CREATE DATABASE IF NOT EXISTS dqpk").unwrap();
    let ora2doris_bin = env("ORA2DORIS", "/work/ora2doris/target/release/ora2doris");
    let buckets = if big { 8 } else { 4 };
    let sample_n = if big { "100000" } else { "1000" };

    let mut failures = 0;
    let mut lines = Vec::new();
    for c in CASES.iter().filter(|c| only.is_empty() || only.iter().any(|o| o == c.name)) {
        let ot = format!("DQPK_{}", c.name.to_uppercase());
        let dt = format!("dqpk.pk_{}", c.name);
        let mut fail = |what: String, out: &str| {
            failures += 1;
            println!("FAIL {}: {what}\n{}", c.name, out.lines().map(|l| format!("    {l}")).collect::<Vec<_>>().join("\n"));
        };
        let t_case = std::time::Instant::now();
        // the Oracle and Doris volumes live on the same VM disk: stop before it fills up
        let min_free: u64 = env("MIN_FREE_GB", "7").parse().unwrap_or(7);
        let free_gb = Command::new("df")
            .args(["-Pk", "/"])
            .output()
            .ok()
            .and_then(|o| String::from_utf8_lossy(&o.stdout).lines().nth(1).and_then(|l| l.split_whitespace().nth(3)).and_then(|v| v.parse::<u64>().ok()))
            .map(|kb| kb / 1024 / 1024);
        if let Some(f) = free_gb {
            if f < min_free {
                println!("STOP: only {f} GB free on the VM disk (MIN_FREE_GB {min_free}); not starting {}", c.name);
                lines.push(format!("{:<10} NOT RUN (disk: {f} GB free)", c.name));
                break;
            }
        }

        // Oracle table: rows from a cross join of two small generators (CONNECT BY over
        // millions of rows needs a lot of memory)
        let _ = oc.execute(&format!("BEGIN EXECUTE IMMEDIATE 'DROP TABLE {ot} PURGE'; EXCEPTION WHEN OTHERS THEN NULL; END;"));
        let kdef: Vec<String> = c.keys.iter().map(|(n, t, _)| format!("{n} {t}")).collect();
        let knames: Vec<&str> = c.keys.iter().map(|k| k.0).collect();
        if let Err(e) = oc.execute(&format!(
            "CREATE TABLE {ot} ({}, RN NUMBER(10), V VARCHAR2(100), N NUMBER(12,2))",
            kdef.join(", "),
        )) {
            println!("SKIP {}: Oracle cannot create it: {e}", c.name);
            lines.push(format!("{:<10} SKIP (Oracle: {})", c.name, e.to_string().lines().next().unwrap_or("")));
            continue;
        }
        let kexpr: Vec<String> = c.keys.iter().map(|k| k.2.replace("level", "lvl")).collect();
        let t = std::time::Instant::now();
        oc.execute(&format!(
            "INSERT /*+ APPEND */ INTO {ot} SELECT {}, lvl, 'val_' || lvl || UNISTR('\\4E2D'), lvl * 1.25 FROM \
             (SELECT (a.l - 1) * 1000 + b.l AS lvl FROM (SELECT level l FROM dual CONNECT BY level <= {}) a, \
             (SELECT level l FROM dual CONNECT BY level <= 1000) b) WHERE lvl <= {rows}",
            kexpr.join(", "),
            rows.div_ceil(1000)
        ))
        .expect("insert");
        oc.execute("COMMIT").unwrap();
        // the key after the load: one index build (a sort) instead of index maintenance during
        // the insert, which writes gigabytes of undo at tens of millions of rows
        if let Err(e) = oc.execute(&format!("ALTER TABLE {ot} ADD CONSTRAINT {ot}_PK PRIMARY KEY ({})", knames.join(", "))) {
            println!("SKIP {}: Oracle cannot make it a key: {e}", c.name);
            lines.push(format!("{:<10} SKIP (Oracle: {})", c.name, e.to_string().lines().next().unwrap_or("")));
            let _ = oc.execute(&format!("DROP TABLE {ot} PURGE"));
            continue;
        }
        oc.execute(&format!("BEGIN DBMS_STATS.GATHER_TABLE_STATS(USER, '{ot}'); END;")).expect("stats");
        let insert_s = t.elapsed().as_secs_f64();

        // Doris table + load
        let dk: Vec<String> = knames.iter().map(|n| n.to_lowercase()).collect();
        let ddef: Vec<String> = dk.iter().zip(c.doris).map(|(n, t)| format!("{n} {t}")).collect();
        dc.query_drop(format!("DROP TABLE IF EXISTS {dt} FORCE")).unwrap();
        dc.query_drop(format!(
            "CREATE TABLE {dt} ({}, rn BIGINT, v VARCHAR(400), n DECIMAL(12,2)) DUPLICATE KEY({}) DISTRIBUTED BY HASH({}) BUCKETS {buckets} PROPERTIES ('replication_num' = '1')",
            ddef.join(", "),
            dk.join(", "),
            dk[0]
        ))
        .unwrap();
        let t = std::time::Instant::now();
        let (load_rc, load_out) = run_guarded(
            Command::new(&ora2doris_bin).args([
                "--dsn", "oracle:1521/FREEPDB1", "--user", "app", "--password", "app", "--table", &ot, "--workers", &workers,
                "--doris-url", &format!("http://doris-be:8040/api/dqpk/pk_{}/_stream_load", c.name), "--doris-fe", "http://doris-fe:8030",
                "--on-delimiter", "quote",
            ]),
            "ora2doris load",
        );
        let load_s = t.elapsed().as_secs_f64();
        if load_rc != 0 {
            fail("ora2doris load failed".to_string(), &load_out);
            continue;
        }

        // 1. identical: nothing found, and every checksum segment equal
        let full0 = oradq(&ot, &dt, &["--workers", &workers]);
        if full0.rc != 0 || full0.seg_diff != Some(0) {
            fail(format!("identical tables: full compare exit {} / {:?} differing segments", full0.rc, full0.seg_diff), &full0.out);
        }
        let samp0 = oradq(&ot, &dt, &["--sample", sample_n, "--workers", &workers, "--show-plans"]);
        // keys drawn on each side must all be found on the other side: both directions of
        // key translation (Oracle value -> Doris literal, Doris value -> Oracle bind) work
        let drawn = |side: &str| -> u64 {
            samp0.out.split(&format!(" from {side}")).next().and_then(|s| s.rsplit(['(', ' ']).next()).and_then(|v| v.parse().ok()).unwrap_or(0)
        };
        let (from_o, from_d) = (drawn("Oracle"), drawn("Doris"));
        if samp0.rc != 0 || !samp0.out.contains(" 0 compared row by row") || from_o == 0 || from_d == 0 {
            fail(format!("identical tables: sample exit {}, keys from Oracle {from_o}, from Doris {from_d}", samp0.rc), &samp0.out);
        }
        // shared pool: every key lookup of the run must have used one cursor (bind variables);
        // ora2doris's own reads (/*+ NO_PARALLEL */) are not lookups
        let cursors = sys
            .as_ref()
            .and_then(|sc| {
                sc.query_strings(
                    "SELECT TO_CHAR(COUNT(DISTINCT sql_id)), TO_CHAR(NVL(SUM(executions), 0)) FROM v$sql WHERE parsing_schema_name = 'APP' \
                     AND sql_fulltext NOT LIKE 'EXPLAIN%' AND sql_text NOT LIKE 'SELECT /*+ NO_PARALLEL */%' \
                     AND DBMS_LOB.INSTR(sql_fulltext, :1) > 0 AND last_active_time >= SYSDATE - :2 / 86400",
                    &[&format!("FROM {ot} t WHERE "), &format!("{}", t_case.elapsed().as_secs() + 5)],
                )
                .ok()
            })
            .and_then(|r| r.first().map(|x| (x[0].clone().unwrap_or_default(), x[1].clone().unwrap_or_default())));
        let shared_ok = cursors.as_ref().is_none_or(|(c, _)| c == "1");
        if !shared_ok {
            fail(format!("key lookups used {:?} cursors (want 1)", cursors), &samp0.out);
        }
        // execution plans
        let ol = plan_section(&samp0.out, "Oracle lookup");
        let os = plan_section(&samp0.out, "Oracle sample");
        let dl = plan_section(&samp0.out, "Doris lookup");
        let ora_lookup_ok = (ol.contains("INDEX UNIQUE SCAN") || ol.contains("INDEX RANGE SCAN")) && !ol.contains("FULL");
        let ora_sample_ok = os.contains("SAMPLE");
        let key_filtered: u64 = dl
            .split("RowsKeyRangeFiltered: ")
            .nth(1)
            .and_then(|s| s.split(['(', ')']).nth(1))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let doris_ok = key_filtered > 0;
        // on a small table the optimizer may rightly prefer a full scan to 500 index lookups:
        // the plans only count on big tables
        if big && !(ora_lookup_ok && ora_sample_ok && doris_ok) {
            fail(format!("plans: oracle lookup index {ora_lookup_ok}, oracle sample {ora_sample_ok}, doris short key {doris_ok}"), &samp0.out);
        }
        let ora_scan = os.lines().find(|l| l.contains("SAMPLE")).map(|l| l.split('|').nth(3).unwrap_or("").trim().to_string()).unwrap_or_default();

        // 2. plant: rn 5,6 deleted; extra row from rn 9; rn 7 twice; rn 8 with other values
        let cols = format!("{}, rn, v, n", dk.join(", "));
        for sql in [
            format!("DELETE FROM {dt} WHERE rn IN (5, 6)"),
            format!("INSERT INTO {dt} ({cols}) SELECT {}, rn + 100000000, v, n FROM {dt} WHERE rn = 9", c.extra.join(", ")),
            format!("INSERT INTO {dt} ({cols}) SELECT {cols} FROM {dt} WHERE rn = 7"),
            format!("INSERT INTO {dt} ({cols}) SELECT {}, -8, concat(v, '!'), n FROM {dt} WHERE rn = 8", dk.join(", ")),
            format!("DELETE FROM {dt} WHERE rn = 8"),
        ] {
            dc.query_drop(&sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        let want = Counts { missing: 2, extra: 1, dup: 1, value: 1 };

        // 3. full compare finds exactly the planted differences
        let full = oradq(&ot, &dt, &["--workers", &workers]);
        let value_cols_ok = full.out.contains("RN: oracle=8 doris=-8") && full.out.contains("V: oracle=val_8");
        if full.rc != 1 || full.counts != want || !value_cols_ok {
            fail(format!("full compare: exit {}, {:?}, value columns shown: {value_cols_ok}", full.rc, full.counts), &full.out);
        }
        let planted_ok = |r: &Run| r.rc >= 0 && r.rc <= 1 && r.counts.missing <= 2 && r.counts.extra <= 1 && r.counts.dup <= 1 && r.counts.value <= 1;
        let mut ok = full0.rc == 0 && full0.seg_diff == Some(0) && samp0.rc == 0 && full.counts == want && value_cols_ok;
        let line = if big {
            // a 100k-key sample of 10M rows: must never report more than was planted
            let samp = oradq(&ot, &dt, &["--sample", sample_n, "--workers", &workers, "--seed", "7"]);
            if !planted_ok(&samp) {
                fail(format!("sample reported more than planted: {:?}", samp.counts), &samp.out);
            }
            ok &= planted_ok(&samp) && ora_lookup_ok && ora_sample_ok && doris_ok && shared_ok && from_o > 0 && from_d > 0;
            format!(
                "{:<10} {:<4} {:<44} insert {:>4.0}s load {:>4.1}s | full {:>4.1}s ({} ora scans; with diffs {:>4.1}s, {} ora scans{}) | sample {}+{} keys {:>4.1}s (draw {:>4}s, lookup {:>4}s) | {} + index; {} cursor, {} execs | Doris key-range {}k | found {:?}",
                c.name,
                if ok { "PASS" } else { "FAIL" },
                c.keys.iter().map(|k| k.1).collect::<Vec<_>>().join(" + "),
                insert_s,
                load_s,
                total_secs(&full0.out),
                ora_scans(&full0.out),
                total_secs(&full.out),
                ora_scans(&full.out),
                full.out.lines().find(|l| l.trim_start().starts_with("key scan ")).map(|l| format!(", {}", l.trim())).unwrap_or_default(),
                from_o,
                from_d,
                total_secs(&samp0.out),
                secs(&samp0.out, "sampled"),
                secs(&samp0.out, "looked up"),
                ora_scan,
                cursors.as_ref().map(|c| c.0.clone()).unwrap_or("?".into()),
                cursors.as_ref().map(|c| c.1.clone()).unwrap_or("?".into()),
                key_filtered / 1000,
                (samp.counts.missing, samp.counts.extra, samp.counts.dup, samp.counts.value),
            )
        } else {
            let all = oradq(&ot, &dt, &["--sample", "100000"]);
            if all.rc != 1 || all.counts != want {
                fail(format!("sample of every key: exit {}, {:?}", all.rc, all.counts), &all.out);
            }
            let small = oradq(&ot, &dt, &["--sample", "300", "--seed", "7"]);
            if !planted_ok(&small) {
                fail(format!("small sample reported more than planted: {:?}", small.counts), &small.out);
            }
            ok &= all.counts == want && planted_ok(&small);
            let s = &small.counts;
            format!(
                "{:<10} {:<4} key {:<45} full {:?}  sample-all {:?}  sample-300 {:?}",
                c.name,
                if ok { "PASS" } else { "FAIL" },
                c.keys.iter().map(|k| k.1).collect::<Vec<_>>().join(" + "),
                (full.counts.missing, full.counts.extra, full.counts.dup, full.counts.value),
                (all.counts.missing, all.counts.extra, all.counts.dup, all.counts.value),
                (s.missing, s.extra, s.dup, s.value),
            )
        };
        println!("{line}   [{:.0} s]", t_case.elapsed().as_secs_f64());
        lines.push(line);
        if pause > 0 {
            std::thread::sleep(std::time::Duration::from_secs(pause));
        }
        if drop_after {
            let _ = oc.execute(&format!("BEGIN EXECUTE IMMEDIATE 'DROP TABLE {ot} PURGE'; EXCEPTION WHEN OTHERS THEN NULL; END;"));
            let _ = dc.query_drop(format!("DROP TABLE IF EXISTS {dt} FORCE"));
        }
    }
    println!("\n{rows} rows per table; (missing, extra, duplicate, value) found; planted (2, 1, 1, 1)");
    for l in &lines {
        println!("{l}");
    }
    std::process::exit(if failures > 0 { 1 } else { 0 });
}
