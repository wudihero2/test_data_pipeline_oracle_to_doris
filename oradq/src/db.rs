//! Database access: Oracle through ora2doris (OCI), Doris through the MySQL protocol.
use std::sync::Mutex;

use mysql::prelude::Queryable;
use ora2doris::oci::{Conn, Env};

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type Rows = Vec<Vec<Option<String>>>;

pub struct Oracle {
    env: &'static Env,
    connect: String,
    user: String,
    password: String,
    pool: Mutex<Vec<Conn<'static>>>,
    pub server_version: String,
    pub major: u32,
    pub db_charset: String,
    pub nchar_charset: String,
    pub max_string: usize,
}

impl Oracle {
    /// `client_charset`: None = AL32UTF8 (Oracle converts text to UTF-8 and binds from it);
    /// the database charset itself when the stored bytes are not what that charset says
    /// (bind values then reach the database unconverted, as UTF-8 bytes, for CONVERT()).
    pub fn open(connect: &str, user: &str, password: &str, client_charset: Option<&str>) -> Result<Oracle, BoxError> {
        let env: &'static Env = Box::leak(Box::new(Env::new(Some(client_charset.unwrap_or("AL32UTF8")), Some("AL32UTF8"))?));
        let mut o = Oracle {
            env,
            connect: connect.to_string(),
            user: user.to_string(),
            password: password.to_string(),
            pool: Mutex::new(Vec::new()),
            server_version: String::new(),
            major: 0,
            db_charset: String::new(),
            nchar_charset: String::new(),
            max_string: 4000,
        };
        let c = o.conn()?;
        o.server_version = c.server_version();
        o.major = o.server_version.split(|ch: char| !ch.is_ascii_digit()).find(|s| !s.is_empty()).and_then(|s| s.parse().ok()).unwrap_or(0);
        for r in c.query_strings(
            "SELECT parameter, value FROM nls_database_parameters WHERE parameter IN ('NLS_CHARACTERSET', 'NLS_NCHAR_CHARACTERSET')",
            &[],
        )? {
            match r[0].as_deref() {
                Some("NLS_CHARACTERSET") => o.db_charset = r[1].clone().unwrap_or_default(),
                _ => o.nchar_charset = r[1].clone().unwrap_or_default(),
            }
        }
        // v$parameter needs a grant; without it assume the default (STANDARD = 4000 bytes)
        if let Ok(r) = c.query_strings("SELECT value FROM v$parameter WHERE name = 'max_string_size'", &[]) {
            if r.first().and_then(|x| x[0].as_deref()) == Some("EXTENDED") {
                o.max_string = 32767;
            }
        }
        o.put(c);
        Ok(o)
    }

    fn conn(&self) -> Result<Conn<'static>, BoxError> {
        if let Some(c) = self.pool.lock().unwrap().pop() {
            return Ok(c);
        }
        let c = Conn::connect(self.env, &self.user, &self.password, &self.connect)?;
        // canonical text must not depend on the session: '.' decimal point, UTC for LOCAL TZ
        c.execute("ALTER SESSION SET NLS_NUMERIC_CHARACTERS = '.,' NLS_CALENDAR = 'GREGORIAN' TIME_ZONE = '+00:00'")?;
        Ok(c)
    }

    fn put(&self, c: Conn<'static>) {
        self.pool.lock().unwrap().push(c);
    }

    pub fn query(&self, sql: &str, binds: &[&str]) -> Result<Rows, BoxError> {
        let c = self.conn()?;
        let r = c.query_strings(sql, binds).map_err(|e| format!("{e}\n  in Oracle query:\n{sql}"))?;
        self.put(c);
        Ok(r)
    }

    /// Runs the queries on up to `workers` sessions at once.
    pub fn query_all(&self, sqls: &[String], workers: usize) -> Result<Vec<Rows>, BoxError> {
        par(sqls, workers, |s| self.query(s, &[]))
    }

    /// One statement, many sets of bind values (always the same SQL text: one shared cursor
    /// in the shared pool, parsed once), on up to `workers` sessions at once.
    pub fn query_bound(&self, sql: &str, binds: &[Vec<String>], workers: usize) -> Result<Vec<Rows>, BoxError> {
        par(binds, workers, |b| {
            let refs: Vec<&str> = b.iter().map(String::as_str).collect();
            self.query(sql, &refs)
        })
    }

    /// The optimizer's plan (EXPLAIN PLAN + DBMS_XPLAN, operations and objects only).
    pub fn explain(&self, sql: &str) -> Result<Vec<String>, BoxError> {
        let c = self.conn()?;
        let id = "oradq";
        let r = (|| -> Result<Vec<String>, BoxError> {
            c.execute(&format!("EXPLAIN PLAN SET STATEMENT_ID = '{id}' FOR {sql}"))?;
            let rows = c.query_strings(&format!("SELECT plan_table_output FROM TABLE(DBMS_XPLAN.DISPLAY('PLAN_TABLE', '{id}', 'BASIC ROWS'))"), &[])?;
            c.execute(&format!("DELETE FROM plan_table WHERE statement_id = '{id}'"))?;
            Ok(rows.into_iter().filter_map(|r| r[0].clone()).collect())
        })();
        self.put(c);
        r
    }
}

/// Runs `f` over the items on up to `workers` threads; results in item order.
fn par<T: Sync>(items: &[T], workers: usize, f: impl Fn(&T) -> Result<Rows, BoxError> + Sync) -> Result<Vec<Rows>, BoxError> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: Mutex<Vec<Option<Rows>>> = Mutex::new(vec![None; items.len()]);
    let err: Mutex<Option<String>> = Mutex::new(None);
    std::thread::scope(|sc| {
        for _ in 0..workers.min(items.len()).max(1) {
            sc.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if i >= items.len() || err.lock().unwrap().is_some() {
                    return;
                }
                match f(&items[i]) {
                    Ok(r) => results.lock().unwrap()[i] = Some(r),
                    Err(e) => {
                        *err.lock().unwrap() = Some(e.to_string());
                        return;
                    }
                }
            });
        }
    });
    if let Some(e) = err.into_inner().unwrap() {
        return Err(e.into());
    }
    Ok(results.into_inner().unwrap().into_iter().map(|r| r.unwrap_or_default()).collect())
}

pub struct Doris {
    pool: mysql::Pool,
}

impl Doris {
    pub fn open(host: &str, port: u16, user: &str, password: &str) -> Result<Doris, BoxError> {
        let opts = mysql::OptsBuilder::new()
            .ip_or_hostname(Some(host))
            .tcp_port(port)
            .user(Some(user))
            .pass(Some(password))
            .prefer_socket(false);
        let pool = mysql::Pool::new(opts).map_err(|e| format!("Doris {host}:{port}: {e}"))?;
        Ok(Doris { pool })
    }

    /// Text-protocol query: every value as its text bytes, NULL as None.
    pub fn query_raw(&self, sql: &str) -> Result<Vec<Vec<Option<Vec<u8>>>>, BoxError> {
        let mut c = self.pool.get_conn()?;
        let rows: Vec<mysql::Row> = c.query(sql).map_err(|e| format!("{e}\n  in Doris query:\n{sql}"))?;
        Ok(rows
            .into_iter()
            .map(|r| {
                r.unwrap()
                    .into_iter()
                    .map(|v| match v {
                        mysql::Value::NULL => None,
                        mysql::Value::Bytes(b) => Some(b),
                        other => Some(other.as_sql(true).trim_matches('\'').as_bytes().to_vec()),
                    })
                    .collect()
            })
            .collect())
    }

    pub fn query(&self, sql: &str) -> Result<Rows, BoxError> {
        Ok(self
            .query_raw(sql)?
            .into_iter()
            .map(|r| r.into_iter().map(|v| v.map(|b| String::from_utf8_lossy(&b).into_owned())).collect())
            .collect())
    }

    /// Runs the queries on up to `workers` connections at once.
    pub fn query_all(&self, sqls: &[String], workers: usize) -> Result<Vec<Rows>, BoxError> {
        par(sqls, workers, |s| self.query(s))
    }

    /// EXPLAIN text, plus (when `profile_http` is the FE's http://host:8030) the scan
    /// counters of actually running the query: how many tablets were read, rows skipped by the
    /// short-key index / zone maps, rows read.
    pub fn explain(&self, sql: &str, profile_http: Option<(&str, &str, &str)>) -> Result<Vec<String>, BoxError> {
        let mut c = self.pool.get_conn()?;
        let rows: Vec<mysql::Row> = c.query(format!("EXPLAIN {sql}"))?;
        let mut out: Vec<String> = rows
            .into_iter()
            .filter_map(|r| r.get::<String, _>(0))
            .filter(|l| {
                let t = l.trim();
                t.contains("OlapScanNode") || t.starts_with("TABLE:") || t.contains("tablets=") || t.starts_with("PREDICATES:") || t.contains("partitions=")
            })
            .map(|l| if l.len() > 160 { format!("{}...", &l[..l.char_indices().nth(157).map(|x| x.0).unwrap_or(l.len())]) } else { l })
            .collect();
        if let Some((http, user, pw)) = profile_http {
            c.query_drop("SET enable_profile = true")?;
            let _: Vec<mysql::Row> = c.query(sql)?;
            let id: Option<String> = c.query_first("SELECT last_query_id()")?;
            c.query_drop("SET enable_profile = false")?;
            if let Some(id) = id {
                let url = format!("{http}/api/profile/text?query_id={id}");
                for _ in 0..20 {
                    if let Ok((200, body)) = ora2doris::doris::request("GET", &url, user, pw, &[], b"") {
                        let text = String::from_utf8_lossy(&body);
                        let keep = ["tablets=", "RowsKeyRangeFiltered", "RowsZoneMapFiltered", "RowsStatsFiltered", "RowsBloomFilterFiltered", "RawRowsRead", "RowsRead:"];
                        let mut seen = std::collections::BTreeSet::new();
                        for l in text.lines() {
                            let t = l.trim().trim_start_matches("- ");
                            if keep.iter().any(|k| t.contains(k)) && seen.insert(t.to_string()) {
                                out.push(format!("profile: {}", if t.len() > 160 { &t[..160] } else { t }));
                            }
                        }
                        if !seen.is_empty() {
                            break;
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
            }
        }
        Ok(out)
    }

    pub fn exec(&self, sql: &str) -> Result<(), BoxError> {
        let mut c = self.pool.get_conn()?;
        c.query_drop(sql).map_err(|e| format!("{e}\n  in Doris statement:\n{}", &sql[..sql.len().min(2000)]))?;
        Ok(())
    }
}

/// Splits "DB.TABLE" (backquotes allowed) into its parts.
pub fn split_doris(t: &str) -> (String, String) {
    let (a, b) = t.split_once('.').unwrap_or(("", t));
    (a.trim_matches('`').to_string(), b.trim_matches('`').to_string())
}

/// "[OWNER.]TABLE" -> (owner or "", table), upper case unless quoted.
pub fn split_oracle(t: &str) -> (String, String) {
    let norm = |s: &str| if s.starts_with('"') { s.trim_matches('"').to_string() } else { s.to_ascii_uppercase() };
    match t.split_once('.') {
        Some((o, n)) => (norm(o), norm(n)),
        None => (String::new(), norm(t)),
    }
}
