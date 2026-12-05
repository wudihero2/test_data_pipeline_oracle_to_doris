//! The PostgreSQL store (cargo feature `pg`, `--backend pg`); schema in sql/schema_pg.sql.
//!
//! Every value goes in as a bind parameter, always typed as text (`$n::text::jsonb`) so a Rust
//! String can be sent whatever type PostgreSQL would otherwise infer for it. cfg is JSONB, so true / false stay booleans.
//! Timestamps are timestamptz (absolute); they are handed to the pages as text in the viewer's
//! zone, and the optimistic-lock version is the UTC text with microseconds.

use super::{AUDIT_ACTIONS, AuditFilter, AuditRow, NewRequest, REQUEST_STATUSES, Request, Res, Store, SyncRow, like_contains, valid_date};
use postgres::types::ToSql;
use postgres::{Client, NoTls};
use std::sync::Mutex;

pub struct Pg {
    conninfo: String,
    /// schema of --table: web_session and login_failure live there (--shared-sessions)
    schema: String,
    /// idle connections; a connection that errored is dropped instead of returned
    idle: Mutex<Vec<Client>>,
    table: String,
    audit_table: String,
    request_table: String,
}

const UTC_TEXT: &str = "'YYYY-MM-DD HH24:MI:SS.US'";

fn err(e: postgres::Error) -> String {
    match e.as_db_error() {
        Some(d) => format!("PostgreSQL: {} ({})", d.message(), d.code().code()),
        None => format!("PostgreSQL: {e}"),
    }
}

/// Positional parameters collected while building a statement.
#[derive(Default)]
struct Params(Vec<Box<dyn ToSql + Sync>>);

impl Params {
    /// adds a value, returns its placeholder ($n)
    fn add<T: ToSql + Sync + 'static>(&mut self, v: T) -> String {
        self.0.push(Box::new(v));
        format!("${}", self.0.len())
    }
    fn refs(&self) -> Vec<&(dyn ToSql + Sync)> {
        self.0.iter().map(|b| b.as_ref()).collect()
    }
}

impl Pg {
    /// `host` = host[:port]. Connecting happens on first use.
    pub fn open(host: &str, db: &str, user: &str, password: &str, table: &str, audit_table: &str) -> Res<Pg> {
        let (h, port) = host.split_once(':').unwrap_or((host, "5432"));
        // libpq-style conninfo; quote values so spaces or quotes in the password are safe
        let q = |v: &str| format!("'{}'", v.replace('\\', "\\\\").replace('\'', "\\'"));
        let conninfo = format!(
            "host={} port={} dbname={} user={} password={} application_name='doris-loader' connect_timeout=10",
            q(h),
            q(port),
            q(db),
            q(user),
            q(password)
        );
        let request_table = format!("{}.change_request", table.split('.').next().unwrap_or("cdc_meta"));
        let schema = table.split('.').next().unwrap_or("cdc_meta").to_string();
        Ok(Pg { conninfo, schema, idle: Mutex::new(Vec::new()), table: table.to_string(), audit_table: audit_table.to_string(), request_table })
    }

    /// `purge-audit`: deletes audit events older than `months` months; returns how many.
    /// Run with an account that may DELETE from the audit table (the page's own account may not).
    pub fn purge_audit(&self, months: u32) -> Res<u64> {
        let months = i32::try_from(months).map_err(|_| "--keep-months is too large".to_string())?;
        let sql = format!("DELETE FROM {} WHERE event_time < now() - make_interval(months => $1)", self.audit_table);
        self.with(|c| c.execute(&sql, &[&months]))
    }

    /// Runs `f` on a pooled connection (session time zone UTC).
    fn with<T>(&self, f: impl FnOnce(&mut Client) -> Result<T, postgres::Error>) -> Res<T> {
        let pooled = self.idle.lock().unwrap().pop();
        let mut c = match pooled {
            Some(c) if !c.is_closed() => c,
            _ => {
                let mut c = Client::connect(&self.conninfo, NoTls).map_err(err)?;
                c.batch_execute("SET TIME ZONE 'UTC'").map_err(err)?;
                c
            }
        };
        match f(&mut c) {
            Ok(v) => {
                let mut idle = self.idle.lock().unwrap();
                if idle.len() < 4 {
                    idle.push(c);
                }
                Ok(v)
            }
            Err(e) => Err(err(e)),
        }
    }

    fn texts(&self, sql: &str, p: &Params) -> Res<Vec<Vec<String>>> {
        self.with(|c| {
            let rows = c.query(sql, &p.refs())?;
            Ok(rows
                .iter()
                .map(|r| (0..r.len()).map(|i| r.get::<_, Option<String>>(i).unwrap_or_default()).collect())
                .collect())
        })
    }

    fn exec(&self, sql: &str, p: &Params) -> Res<u64> {
        self.with(|c| c.execute(sql, &p.refs()))
    }

    fn select(&self, where_name: Option<&str>, tz: &str) -> Res<Vec<SyncRow>> {
        let mut p = Params::default();
        let tzp = p.add(tz.to_string());
        let filter = match where_name {
            Some(n) => format!("WHERE name = {}", p.add(n.to_string())),
            None => String::new(),
        };
        let sql = format!(
            "SELECT name, enabled::text, cfg::text, to_char(updated_at AT TIME ZONE 'UTC', {UTC_TEXT}), \
             to_char(updated_at AT TIME ZONE {tzp}::text, {UTC_TEXT}) FROM {} {filter} ORDER BY name",
            self.table
        );
        Ok(self.texts(&sql, &p)?.into_iter().map(SyncRow::from_texts).collect())
    }

    fn audit_where(&self, f: &AuditFilter, p: &mut Params) -> String {
        let mut w = vec!["TRUE".to_string()];
        if !f.user.is_empty() {
            w.push(format!("user_name = {}", p.add(f.user.clone())));
        }
        if AUDIT_ACTIONS.contains(&f.action.as_str()) {
            w.push(format!("action = {}", p.add(f.action.clone())));
        }
        if !f.target.is_empty() {
            w.push(format!("target LIKE {}", p.add(like_contains(&f.target))));
        }
        if !f.target_exact.is_empty() {
            w.push(format!("target = {}", p.add(f.target_exact.clone())));
        }
        if !f.ip.is_empty() {
            w.push(format!("client_ip LIKE {}", p.add(like_contains(&f.ip))));
        }
        // dates are days in the viewer's zone
        if valid_date(&f.from) {
            let (d, z) = (p.add(f.from.clone()), p.add(f.tz_or_utc().to_string()));
            w.push(format!("event_time >= ({d}::text::date::timestamp AT TIME ZONE {z}::text)"));
        }
        if valid_date(&f.to) {
            let (d, z) = (p.add(f.to.clone()), p.add(f.tz_or_utc().to_string()));
            w.push(format!("event_time < (({d}::text::date + 1)::timestamp AT TIME ZONE {z}::text)"));
        }
        w.join(" AND ")
    }
}

impl Pg {
    fn request_select(&self, filter: &str, mut p: Params, tz: &str, limit: u64) -> Res<Vec<Request>> {
        let z = p.add(tz.to_string());
        let lim = p.add(limit as i64);
        let sql = format!(
            "SELECT id::text, to_char(created_at AT TIME ZONE {z}::text, 'YYYY-MM-DD HH24:MI:SS'), requester, source, client_ip, status, kind, \
             summary, ops::text, decided_by, to_char(decided_at AT TIME ZONE {z}::text, 'YYYY-MM-DD HH24:MI:SS'), note, result \
             FROM {} {filter} ORDER BY id DESC LIMIT {lim}",
            self.request_table
        );
        Ok(self.texts(&sql, &p)?.into_iter().map(Request::from_texts).collect())
    }
}

/// Holds the connection that holds the advisory lock; closing it releases the lock. The close
/// runs on its own thread: this value may be dropped on an async runtime thread, where the
/// client's own runtime must not run.
struct PgWriteLock(Option<Client>);

impl Drop for PgWriteLock {
    fn drop(&mut self) {
        if let Some(c) = self.0.take() {
            std::thread::spawn(move || drop(c));
        }
    }
}

/// any constant: the advisory lock id for "writes to the table list"
const WRITE_LOCK_KEY: i64 = 0x000D_0E15_10AD;

impl crate::auth::Shared for Pg {
    fn session_put(&self, token_hash: &str, id: &crate::auth::Identity) -> Res<()> {
        let mut p = Params::default();
        let sql = format!(
            "INSERT INTO {}.web_session (token_hash, user_name, role, source) VALUES ({}, {}, {}, {})",
            self.schema,
            p.add(token_hash.to_string()),
            p.add(id.user.clone()),
            p.add(id.role.code().to_string()),
            p.add(id.source.code().to_string())
        );
        self.exec(&sql, &p).map(|_| ())
    }

    fn session_get(&self, token_hash: &str, idle_secs: u64, max_secs: u64) -> Res<Option<crate::auth::Identity>> {
        use crate::auth::{AuthSource, Identity, Role};
        let mut p = Params::default();
        // one statement: only a live session is found, and it is marked as used now
        let sql = format!(
            "UPDATE {}.web_session SET last_seen = clock_timestamp() WHERE token_hash = {} \
             AND last_seen > clock_timestamp() - make_interval(secs => {}) AND created_at > clock_timestamp() - make_interval(secs => {}) \
             RETURNING user_name, role, source",
            self.schema,
            p.add(token_hash.to_string()),
            p.add(idle_secs as f64),
            p.add(max_secs as f64)
        );
        Ok(self.texts(&sql, &p)?.into_iter().next().and_then(|r| {
            Some(Identity { user: r[0].clone(), role: Role::parse(&r[1])?, source: if r[2] == "oidc" { AuthSource::Oidc } else { AuthSource::Local } })
        }))
    }

    fn session_delete(&self, token_hash: &str) -> Res<()> {
        let mut p = Params::default();
        let sql = format!("DELETE FROM {}.web_session WHERE token_hash = {}", self.schema, p.add(token_hash.to_string()));
        self.exec(&sql, &p).map(|_| ())
    }

    fn session_purge(&self, idle_secs: u64, max_secs: u64) -> Res<()> {
        let mut p = Params::default();
        let sql = format!(
            "DELETE FROM {}.web_session WHERE last_seen <= clock_timestamp() - make_interval(secs => {}) OR created_at <= clock_timestamp() - make_interval(secs => {})",
            self.schema,
            p.add(idle_secs as f64),
            p.add(max_secs as f64)
        );
        self.exec(&sql, &p).map(|_| ())
    }

    fn fail_locked(&self, key: &str, max: u32, lock_secs: u64) -> Res<bool> {
        let mut p = Params::default();
        let sql = format!(
            "SELECT count(*)::text FROM {}.login_failure WHERE key = {} AND fails >= {} AND last_at > clock_timestamp() - make_interval(secs => {})",
            self.schema,
            p.add(key.to_string()),
            p.add(max as i32),
            p.add(lock_secs as f64)
        );
        Ok(self.texts(&sql, &p)?.first().is_some_and(|r| r[0] != "0"))
    }

    fn fail_add(&self, key: &str, lock_secs: u64) -> Res<()> {
        let mut p = Params::default();
        let (k, lock) = (p.add(key.to_string()), p.add(lock_secs as f64));
        let sql = format!(
            "INSERT INTO {s}.login_failure AS f (key, fails, last_at) VALUES ({k}, 1, clock_timestamp()) \
             ON CONFLICT (key) DO UPDATE SET fails = CASE WHEN f.last_at <= clock_timestamp() - make_interval(secs => {lock}) THEN 1 ELSE f.fails + 1 END, \
             last_at = clock_timestamp()",
            s = self.schema
        );
        self.exec(&sql, &p).map(|_| ())
    }

    fn fail_clear(&self, key: &str) -> Res<()> {
        let mut p = Params::default();
        let sql = format!("DELETE FROM {}.login_failure WHERE key = {}", self.schema, p.add(key.to_string()));
        self.exec(&sql, &p).map(|_| ())
    }

    fn fail_purge(&self, lock_secs: u64) -> Res<()> {
        let mut p = Params::default();
        let sql = format!("DELETE FROM {}.login_failure WHERE last_at <= clock_timestamp() - make_interval(secs => {})", self.schema, p.add(lock_secs as f64));
        self.exec(&sql, &p).map(|_| ())
    }

    /// A session-level advisory lock on a connection of its own (not returned to the pool).
    /// Waits at most 15 s for another replica's write to finish.
    fn lock_writes(&self) -> Res<Box<dyn std::any::Any + Send>> {
        let mut c = Client::connect(&self.conninfo, NoTls).map_err(err)?;
        c.batch_execute("SET lock_timeout = '15s'").map_err(err)?;
        c.execute("SELECT pg_advisory_lock($1)", &[&WRITE_LOCK_KEY]).map_err(err)?;
        Ok(Box::new(PgWriteLock(Some(c))))
    }
}

impl Store for Pg {
    fn backend(&self) -> &'static str {
        "pg"
    }

    fn list(&self, tz: &str) -> Res<Vec<SyncRow>> {
        self.select(None, tz)
    }

    fn get(&self, name: &str, tz: &str) -> Res<Option<SyncRow>> {
        Ok(self.select(Some(name), tz)?.pop())
    }

    fn insert(&self, name: &str, enabled: bool, cfg_json: &str) -> Res<()> {
        let mut p = Params::default();
        let sql = format!(
            "INSERT INTO {} (name, enabled, cfg) VALUES ({}, {}, {}::text::jsonb)",
            self.table,
            p.add(name.to_string()),
            p.add(enabled),
            p.add(cfg_json.to_string())
        );
        self.exec(&sql, &p)?;
        Ok(())
    }

    fn update(&self, name: &str, enabled: bool, cfg_json: &str, expected_updated_at: &str) -> Res<bool> {
        let mut p = Params::default();
        let sql = format!(
            "UPDATE {} SET enabled = {}, cfg = {}::text::jsonb WHERE name = {} AND updated_at = ({}::text::timestamp AT TIME ZONE 'UTC')",
            self.table,
            p.add(enabled),
            p.add(cfg_json.to_string()),
            p.add(name.to_string()),
            p.add(expected_updated_at.to_string())
        );
        Ok(self.exec(&sql, &p)? == 1)
    }

    fn delete(&self, name: &str) -> Res<bool> {
        let mut p = Params::default();
        let sql = format!("DELETE FROM {} WHERE name = {}", self.table, p.add(name.to_string()));
        Ok(self.exec(&sql, &p)? >= 1)
    }

    fn insert_audit(&self, action: &str, user: &str, ip: &str, source: &str, target: Option<&str>, before: Option<&str>, after: Option<&str>) -> Res<()> {
        let mut p = Params::default();
        let sql = format!(
            "INSERT INTO {} (action, user_name, client_ip, source, target, before_cfg, after_cfg) \
             VALUES ({}, {}, {}, {}, {}, {}::text::jsonb, {}::text::jsonb)",
            self.audit_table,
            p.add(action.to_string()),
            p.add(user.to_string()),
            p.add(ip.to_string()),
            p.add(source.to_string()),
            p.add(target.map(str::to_string)),
            p.add(before.map(str::to_string)),
            p.add(after.map(str::to_string))
        );
        self.exec(&sql, &p)?;
        Ok(())
    }

    fn query_audit(&self, f: &AuditFilter) -> Res<Vec<AuditRow>> {
        let mut p = Params::default();
        let tzp = p.add(f.tz_or_utc().to_string());
        let w = self.audit_where(f, &mut p);
        let sql = format!(
            "SELECT to_char(event_time AT TIME ZONE {tzp}::text, {UTC_TEXT}), action, user_name, client_ip, source, target, \
             before_cfg::text, after_cfg::text, to_char(event_time AT TIME ZONE 'UTC', {UTC_TEXT}) FROM {} WHERE {w} ORDER BY {} {}, event_time DESC, id DESC LIMIT {} OFFSET {}",
            self.audit_table,
            f.sort_column(),
            if f.asc { "ASC NULLS FIRST" } else { "DESC NULLS LAST" },
            p.add(f.limit as i64),
            p.add(f.offset as i64)
        );
        Ok(self.texts(&sql, &p)?.into_iter().map(AuditRow::from_texts).collect())
    }

    fn count_audit(&self, f: &AuditFilter) -> Res<u64> {
        let mut p = Params::default();
        let w = self.audit_where(f, &mut p);
        let sql = format!("SELECT count(*)::text FROM {} WHERE {w}", self.audit_table);
        Ok(self.texts(&sql, &p)?.first().and_then(|r| r[0].parse().ok()).unwrap_or(0))
    }

    fn insert_request(&self, r: &NewRequest) -> Res<i64> {
        let mut p = Params::default();
        let sql = format!(
            "INSERT INTO {} (requester, source, client_ip, status, kind, summary, ops) VALUES ({}, {}, {}, 'pending', {}, {}, {}::text::jsonb) RETURNING id::text",
            self.request_table,
            p.add(r.requester.clone()),
            p.add(r.source.clone()),
            p.add(r.ip.clone()),
            p.add(r.kind.clone()),
            p.add(r.summary.clone()),
            p.add(r.ops.clone())
        );
        self.texts(&sql, &p)?.first().and_then(|r| r[0].parse().ok()).ok_or_else(|| "PostgreSQL: INSERT returned no id".to_string())
    }

    fn list_requests(&self, status: Option<&str>, tz: &str, limit: u64) -> Res<Vec<Request>> {
        let mut p = Params::default();
        let filter = match status.filter(|s| REQUEST_STATUSES.contains(s)) {
            Some(s) => format!("WHERE status = {}", p.add(s.to_string())),
            None => String::new(),
        };
        self.request_select(&filter, p, tz, limit)
    }

    fn get_request(&self, id: i64, tz: &str) -> Res<Option<Request>> {
        let mut p = Params::default();
        let filter = format!("WHERE id = {}", p.add(id));
        Ok(self.request_select(&filter, p, tz, 1)?.pop())
    }

    fn decide_request(&self, id: i64, status: &str, by: &str, note: &str) -> Res<bool> {
        let mut p = Params::default();
        let sql = format!(
            "UPDATE {} SET status = {}, decided_by = {}, decided_at = clock_timestamp(), note = {} WHERE id = {} AND status = 'pending'",
            self.request_table,
            p.add(status.to_string()),
            p.add(by.to_string()),
            p.add(note.to_string()),
            p.add(id)
        );
        Ok(self.exec(&sql, &p)? == 1)
    }

    fn finish_request(&self, id: i64, status: &str, result: &str) -> Res<()> {
        let mut p = Params::default();
        let sql = format!("UPDATE {} SET status = {}, result = {} WHERE id = {}", self.request_table, p.add(status.to_string()), p.add(result.to_string()), p.add(id));
        self.exec(&sql, &p)?;
        Ok(())
    }

    fn count_pending(&self) -> Res<u64> {
        let sql = format!("SELECT count(*)::text FROM {} WHERE status = 'pending'", self.request_table);
        Ok(self.texts(&sql, &Params::default())?.first().and_then(|r| r[0].parse().ok()).unwrap_or(0))
    }

    fn audit_event(&self, target: &str, action: &str, utc: &str) -> Res<Option<(String, String)>> {
        let mut p = Params::default();
        let sql = format!(
            "SELECT before_cfg::text, after_cfg::text FROM {} WHERE target = {} AND action = {} \
             AND event_time = ({}::text::timestamp AT TIME ZONE 'UTC') ORDER BY id LIMIT 1",
            self.audit_table,
            p.add(target.to_string()),
            p.add(action.to_string()),
            p.add(utc.to_string())
        );
        Ok(self.texts(&sql, &p)?.into_iter().next().map(|r| (r[0].clone(), r[1].clone())))
    }
}
