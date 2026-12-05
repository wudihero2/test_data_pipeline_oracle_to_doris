//! The PostgreSQL store (cargo feature `pg`, `--backend pg`); schema in sql/schema_pg.sql.
//!
//! Every value goes in as a bind parameter, always typed as text (`$n::text::jsonb`) so a Rust
//! String can be sent whatever type PostgreSQL would otherwise infer for it. cfg is JSONB, so true / false stay booleans.
//! Timestamps are timestamptz (absolute); they are handed to the pages as text in the viewer's
//! zone, and the optimistic-lock version is the UTC text with microseconds.

use super::{AUDIT_ACTIONS, AuditFilter, AuditRow, Res, Store, SyncRow, like_contains, valid_date};
use postgres::types::ToSql;
use postgres::{Client, NoTls};
use std::sync::Mutex;

pub struct Pg {
    conninfo: String,
    /// idle connections; a connection that errored is dropped instead of returned
    idle: Mutex<Vec<Client>>,
    table: String,
    audit_table: String,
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
        Ok(Pg { conninfo, idle: Mutex::new(Vec::new()), table: table.to_string(), audit_table: audit_table.to_string() })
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

    fn set_enabled(&self, name: &str, enabled: bool) -> Res<bool> {
        let mut p = Params::default();
        let sql = format!("UPDATE {} SET enabled = {} WHERE name = {}", self.table, p.add(enabled), p.add(name.to_string()));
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
             before_cfg::text, after_cfg::text FROM {} WHERE {w} ORDER BY {} {}, event_time DESC, id DESC LIMIT {} OFFSET {}",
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
}
