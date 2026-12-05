//! The Doris store: cdc_meta.sync_table and audit_log over the MySQL text protocol.
//!
//! No bind parameters: every value is checked first (names by `valid_name`, cfg is produced by
//! serde_json, dates by `valid_date`, sort keys from a whitelist) and then written as an
//! escaped string literal.
//! `_doris_updated_at` is the optimistic lock: an update only applies if the row still has the
//! timestamp the form was loaded with.

use super::{AUDIT_ACTIONS, AuditFilter, AuditRow, NewRequest, REQUEST_STATUSES, Request, Res, Store, SyncRow, like_contains, valid_date};
use mysql::prelude::Queryable;

pub struct Doris {
    pool: mysql::Pool,
    table: String,
    audit_table: String,
    request_table: String,
}

/// UTC column -> text in display zone `tz` (a value from i18n::ZONES).
fn local(col: &str, tz: &str) -> String {
    format!("CAST(CONVERT_TZ({col}, '+00:00', {}) AS STRING)", lit(tz))
}

/// Doris string literal (MySQL rules: backslash escapes are on).
fn lit(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('\'');
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '\'' => o.push_str("\\'"),
            '\0' => o.push_str("\\0"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            _ => o.push(c),
        }
    }
    o.push('\'');
    o
}

impl Doris {
    /// Every connection runs in UTC, so what Doris fills in (_doris_updated_at, audit
    /// event_time) is stored as UTC whatever the server's own time_zone is. Pages convert to
    /// the viewer's zone with CONVERT_TZ.
    pub fn open(host: &str, port: u16, user: &str, password: &str, table: &str, audit_table: &str) -> Res<Doris> {
        let opts = mysql::OptsBuilder::new()
            .init(vec!["SET time_zone = '+00:00'"])
            .ip_or_hostname(Some(host))
            .tcp_port(port)
            .user(Some(user))
            .pass(Some(password))
            .prefer_socket(false)
            .pool_opts(mysql::PoolOpts::default().with_constraints(mysql::PoolConstraints::new(0, 4).unwrap()));
        let pool = mysql::Pool::new(opts).map_err(|e| format!("Doris {host}:{port}: {e}"))?;
        let request_table = format!("{}.change_request", table.split('.').next().unwrap_or("cdc_meta"));
        Ok(Doris { pool, table: table.to_string(), audit_table: audit_table.to_string(), request_table })
    }

    fn conn(&self) -> Res<mysql::PooledConn> {
        self.pool.get_conn().map_err(|e| format!("Doris connection: {e}"))
    }

    /// Every value as text, NULL as "".
    fn rows(&self, sql: &str) -> Res<Vec<Vec<String>>> {
        let rows: Vec<mysql::Row> = self.conn()?.query(sql).map_err(|e| format!("Doris: {e}"))?;
        Ok(rows
            .into_iter()
            .map(|r| {
                r.unwrap()
                    .into_iter()
                    .map(|v| match v {
                        mysql::Value::Bytes(b) => String::from_utf8_lossy(&b).into_owned(),
                        mysql::Value::NULL => String::new(),
                        other => other.as_sql(true).trim_matches('\'').to_string(),
                    })
                    .collect()
            })
            .collect())
    }

    fn select(&self, filter: &str, tz: &str) -> Res<Vec<SyncRow>> {
        let sql = format!(
            "SELECT name, enabled, CAST(cfg AS STRING), CAST(_doris_updated_at AS STRING), {} FROM {} {filter} ORDER BY name",
            local("_doris_updated_at", tz),
            self.table
        );
        Ok(self.rows(&sql)?.into_iter().map(SyncRow::from_texts).collect())
    }

    /// Runs one write and returns how many rows it changed.
    fn exec(&self, sql: &str) -> Res<u64> {
        let mut c = self.conn()?;
        c.query_drop(sql).map_err(|e| format!("Doris: {e}"))?;
        Ok(c.affected_rows())
    }

    /// WHERE clause of an audit filter (dates are days in the viewer's zone, turned into UTC).
    fn audit_where(&self, f: &AuditFilter) -> String {
        let mut w = vec!["1 = 1".to_string()];
        if !f.user.is_empty() {
            w.push(format!("user_name = {}", lit(&f.user)));
        }
        if AUDIT_ACTIONS.contains(&f.action.as_str()) {
            w.push(format!("action = {}", lit(&f.action)));
        }
        if !f.target.is_empty() {
            w.push(format!("target LIKE {}", lit(&like_contains(&f.target))));
        }
        if !f.target_exact.is_empty() {
            w.push(format!("target = {}", lit(&f.target_exact)));
        }
        if !f.ip.is_empty() {
            w.push(format!("client_ip LIKE {}", lit(&like_contains(&f.ip))));
        }
        let tz = f.tz_or_utc();
        if valid_date(&f.from) {
            w.push(format!("event_time >= CONVERT_TZ({}, {}, '+00:00')", lit(&format!("{} 00:00:00", f.from)), lit(tz)));
        }
        if valid_date(&f.to) {
            w.push(format!("event_time < CONVERT_TZ(DATE_ADD({}, INTERVAL 1 DAY), {}, '+00:00')", lit(&f.to), lit(tz)));
        }
        w.join(" AND ")
    }
}

impl Doris {
    fn request_select(&self, filter: &str, tz: &str, limit: u64) -> Res<Vec<Request>> {
        let sql = format!(
            "SELECT id, {}, requester, source, client_ip, status, kind, summary, CAST(ops AS STRING), decided_by, {}, note, result \
             FROM {} {filter} ORDER BY id DESC LIMIT {limit}",
            local("created_at", tz),
            local("decided_at", tz),
            self.request_table
        );
        Ok(self.rows(&sql)?.into_iter().map(Request::from_texts).collect())
    }
}

impl Store for Doris {
    fn backend(&self) -> &'static str {
        "doris"
    }

    fn list(&self, tz: &str) -> Res<Vec<SyncRow>> {
        self.select("", tz)
    }

    fn get(&self, name: &str, tz: &str) -> Res<Option<SyncRow>> {
        Ok(self.select(&format!("WHERE name = {}", lit(name)), tz)?.pop())
    }

    /// INSERT on a UNIQUE KEY table overwrites an existing row: the caller checks `get` first.
    fn insert(&self, name: &str, enabled: bool, cfg_json: &str) -> Res<()> {
        self.exec(&format!("INSERT INTO {} (name, enabled, cfg) VALUES ({}, {enabled}, {})", self.table, lit(name), lit(cfg_json)))?;
        Ok(())
    }

    fn update(&self, name: &str, enabled: bool, cfg_json: &str, expected_updated_at: &str) -> Res<bool> {
        Ok(self.exec(&format!(
            "UPDATE {} SET enabled = {enabled}, cfg = {} WHERE name = {} AND _doris_updated_at = {}",
            self.table,
            lit(cfg_json),
            lit(name),
            lit(expected_updated_at)
        ))? == 1)
    }

    fn delete(&self, name: &str) -> Res<bool> {
        Ok(self.exec(&format!("DELETE FROM {} WHERE name = {}", self.table, lit(name)))? >= 1)
    }

    fn insert_audit(&self, action: &str, user: &str, ip: &str, source: &str, target: Option<&str>, before: Option<&str>, after: Option<&str>) -> Res<()> {
        let opt = |v: Option<&str>| v.map(lit).unwrap_or_else(|| "NULL".into());
        self.exec(&format!(
            "INSERT INTO {} (action, user_name, client_ip, source, target, before_cfg, after_cfg) VALUES ({}, {}, {}, {}, {}, {}, {})",
            self.audit_table,
            lit(action),
            lit(user),
            lit(ip),
            lit(source),
            opt(target),
            opt(before),
            opt(after)
        ))?;
        Ok(())
    }

    fn query_audit(&self, f: &AuditFilter) -> Res<Vec<AuditRow>> {
        let col = f.sort_column();
        let sql = format!(
            "SELECT {}, action, user_name, client_ip, source, target, CAST(before_cfg AS STRING), CAST(after_cfg AS STRING), \
             CAST(event_time AS STRING) FROM {} WHERE {} ORDER BY {col} {}, event_time DESC LIMIT {} OFFSET {}",
            local("event_time", f.tz_or_utc()),
            self.audit_table,
            self.audit_where(f),
            if f.asc { "ASC" } else { "DESC" },
            f.limit,
            f.offset
        );
        Ok(self.rows(&sql)?.into_iter().map(AuditRow::from_texts).collect())
    }

    fn count_audit(&self, f: &AuditFilter) -> Res<u64> {
        let sql = format!("SELECT count(*) FROM {} WHERE {}", self.audit_table, self.audit_where(f));
        Ok(self.rows(&sql)?.first().and_then(|r| r[0].parse().ok()).unwrap_or(0))
    }

    /// Ids are max + 1: one writer (the app's write lock, single replica) makes that safe.
    fn insert_request(&self, r: &NewRequest) -> Res<i64> {
        let next: i64 = self.rows(&format!("SELECT COALESCE(MAX(id), 0) + 1 FROM {}", self.request_table))?.first().and_then(|r| r[0].parse().ok()).unwrap_or(1);
        self.exec(&format!(
            "INSERT INTO {} (id, requester, source, client_ip, status, kind, summary, ops) VALUES ({next}, {}, {}, {}, 'pending', {}, {}, {})",
            self.request_table,
            lit(&r.requester),
            lit(&r.source),
            lit(&r.ip),
            lit(&r.kind),
            lit(&r.summary),
            lit(&r.ops)
        ))?;
        Ok(next)
    }

    fn list_requests(&self, status: Option<&str>, tz: &str, limit: u64) -> Res<Vec<Request>> {
        let filter = match status.filter(|s| REQUEST_STATUSES.contains(s)) {
            Some(s) => format!("WHERE status = {}", lit(s)),
            None => String::new(),
        };
        self.request_select(&filter, tz, limit)
    }

    fn get_request(&self, id: i64, tz: &str) -> Res<Option<Request>> {
        Ok(self.request_select(&format!("WHERE id = {id}"), tz, 1)?.pop())
    }

    fn decide_request(&self, id: i64, status: &str, by: &str, note: &str) -> Res<bool> {
        Ok(self.exec(&format!(
            "UPDATE {} SET status = {}, decided_by = {}, decided_at = CURRENT_TIMESTAMP(6), note = {} WHERE id = {id} AND status = 'pending'",
            self.request_table,
            lit(status),
            lit(by),
            lit(note)
        ))? == 1)
    }

    fn finish_request(&self, id: i64, status: &str, result: &str) -> Res<()> {
        self.exec(&format!("UPDATE {} SET status = {}, result = {} WHERE id = {id}", self.request_table, lit(status), lit(result)))?;
        Ok(())
    }

    fn count_pending(&self) -> Res<u64> {
        Ok(self.rows(&format!("SELECT count(*) FROM {} WHERE status = 'pending'", self.request_table))?.first().and_then(|r| r[0].parse().ok()).unwrap_or(0))
    }

    fn audit_event(&self, target: &str, action: &str, utc: &str) -> Res<Option<(String, String)>> {
        let sql = format!(
            "SELECT CAST(before_cfg AS STRING), CAST(after_cfg AS STRING) FROM {} WHERE target = {} AND action = {} AND event_time = {} LIMIT 1",
            self.audit_table,
            lit(target),
            lit(action),
            lit(utc)
        );
        Ok(self.rows(&sql)?.into_iter().next().map(|r| (r[0].clone(), r[1].clone())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal() {
        assert_eq!(lit(r#"it's \ "x""#), r#"'it\'s \\ "x"'"#);
    }
}
