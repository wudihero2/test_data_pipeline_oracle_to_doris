//! Where the settings and the audit log live. Two implementations of [`Store`]:
//! Doris (`doris.rs`, always built) and PostgreSQL (`pg.rs`, cargo feature `pg`).
//! Pages only talk to the trait, so both behave the same.
//!
//! Times: stored as UTC; `*_local` / `time` fields come back already converted to the viewer's
//! display zone `tz` (a value from i18n::ZONES).

pub mod doris;
#[cfg(feature = "pg")]
pub mod pg;

pub type Res<T> = Result<T, String>;

pub trait Store: Send + Sync {
    /// "doris" or "pg", shown in the start-up line
    fn backend(&self) -> &'static str;
    fn list(&self, tz: &str) -> Res<Vec<SyncRow>>;
    fn get(&self, name: &str, tz: &str) -> Res<Option<SyncRow>>;
    /// The caller checks `get` first (under its write lock): an insert must not overwrite.
    fn insert(&self, name: &str, enabled: bool, cfg_json: &str) -> Res<()>;
    /// false = the row changed (or was deleted) since `expected_updated_at` was read.
    fn update(&self, name: &str, enabled: bool, cfg_json: &str, expected_updated_at: &str) -> Res<bool>;
    fn delete(&self, name: &str) -> Res<bool>;
    /// One audit event; the store fills in the time. before / after are JSON texts.
    #[allow(clippy::too_many_arguments)]
    fn insert_audit(&self, action: &str, user: &str, ip: &str, source: &str, target: Option<&str>, before: Option<&str>, after: Option<&str>) -> Res<()>;
    fn query_audit(&self, f: &AuditFilter) -> Res<Vec<AuditRow>>;
    /// rows matching the filter (offset / limit ignored)
    fn count_audit(&self, f: &AuditFilter) -> Res<u64>;
    /// One change event, found by its table, action and UTC time (AuditRow::utc): its before /
    /// after snapshots as JSON text ("" = none). Restores read the snapshot from here, never
    /// from the browser.
    fn audit_event(&self, target: &str, action: &str, utc: &str) -> Res<Option<(String, String)>>;

    // change requests; table <db of --table>.change_request
    /// a new pending request; returns its id
    fn insert_request(&self, r: &NewRequest) -> Res<i64>;
    /// newest first; status None = all
    fn list_requests(&self, status: Option<&str>, tz: &str, limit: u64) -> Res<Vec<Request>>;
    fn get_request(&self, id: i64, tz: &str) -> Res<Option<Request>>;
    /// pending -> `status` (approved / rejected / withdrawn), only if still pending: false =
    /// someone else decided first. This is what makes an approval happen once.
    fn decide_request(&self, id: i64, status: &str, by: &str, note: &str) -> Res<bool>;
    /// after an approval: "applied" or "failed", with what happened
    fn finish_request(&self, id: i64, status: &str, result: &str) -> Res<()>;
    fn count_pending(&self) -> Res<u64>;
}

pub struct NewRequest {
    pub requester: String,
    pub source: String,
    pub ip: String,
    /// save | toggle | delete | restore | import
    pub kind: String,
    /// the tables it touches, for the list
    pub summary: String,
    /// JSON array of change::Op
    pub ops: String,
}

#[derive(Clone, Debug)]
pub struct Request {
    pub id: i64,
    /// display zone, seconds
    pub created: String,
    pub requester: String,
    pub source: String,
    pub ip: String,
    /// pending | approved (being applied) | applied | failed | rejected | withdrawn
    pub status: String,
    pub kind: String,
    pub summary: String,
    pub ops: String,
    pub decided_by: String,
    pub decided: String,
    pub note: String,
    pub result: String,
}

impl Request {
    /// columns: id, created, requester, source, ip, status, kind, summary, ops, decided_by, decided, note, result
    pub(crate) fn from_texts(v: Vec<String>) -> Request {
        let mut it = v.into_iter();
        let mut n = || it.next().unwrap_or_default();
        Request {
            id: n().parse().unwrap_or(0),
            created: n(),
            requester: n(),
            source: n(),
            ip: n(),
            status: n(),
            kind: n(),
            summary: n(),
            ops: n(),
            decided_by: n(),
            decided: n(),
            note: n(),
            result: n(),
        }
    }
}

pub const REQUEST_STATUSES: &[&str] = &["pending", "approved", "applied", "failed", "rejected", "withdrawn"];

#[derive(Clone, Debug)]
pub struct SyncRow {
    pub name: String,
    pub enabled: bool,
    /// the VARIANT column as JSON text
    pub cfg: String,
    /// UTC timestamp as text, e.g. "2026-12-04 16:44:03.364583": the optimistic-lock version
    pub updated_at: String,
    /// the same moment in the viewer's time zone, for display
    pub updated_local: String,
}

impl SyncRow {
    /// columns: name, enabled, cfg, updated_at (UTC), updated_local
    pub(crate) fn from_texts(v: Vec<String>) -> SyncRow {
        SyncRow { enabled: v[1] == "1" || v[1] == "true" || v[1] == "t", name: v[0].clone(), cfg: v[2].clone(), updated_at: v[3].clone(), updated_local: v[4].clone() }
    }
}

#[derive(Clone, Debug)]
pub struct AuditRow {
    pub time: String,
    pub action: String,
    pub user: String,
    pub ip: String,
    pub source: String,
    pub target: String,
    pub before: String,
    pub after: String,
    /// the event's time in UTC with microseconds: with target and action it finds the event again
    pub utc: String,
}

impl AuditRow {
    /// columns: time (display zone), action, user, ip, source, target, before, after, utc
    pub(crate) fn from_texts(v: Vec<String>) -> AuditRow {
        AuditRow {
            time: v[0].clone(),
            action: v[1].clone(),
            user: v[2].clone(),
            ip: v[3].clone(),
            source: v[4].clone(),
            target: v[5].clone(),
            before: v[6].clone(),
            after: v[7].clone(),
            utc: v[8].clone(),
        }
    }
}

/// Audit page filters. Every field is checked by the caller or escaped here.
#[derive(Default)]
pub struct AuditFilter {
    pub user: String,
    /// must be one of AUDIT_ACTIONS or empty
    pub action: String,
    /// substring of the setting name
    pub target: String,
    /// exactly this setting name (the table's history page)
    pub target_exact: String,
    /// substring of the client IP
    pub ip: String,
    /// sort column: one of AUDIT_SORTS (anything else = time); newest first unless asc
    pub sort: String,
    pub asc: bool,
    /// YYYY-MM-DD in the display zone, inclusive, empty = open
    pub from: String,
    pub to: String,
    /// display zone (i18n::ZONES): shown times and the from / to dates are in it
    pub tz: String,
    pub offset: u64,
    pub limit: u64,
}

/// audit page sort keys -> columns
impl AuditFilter {
    pub fn tz_or_utc(&self) -> &str {
        if self.tz.is_empty() { "UTC" } else { &self.tz }
    }
    /// column to sort by (from the AUDIT_SORTS whitelist)
    pub fn sort_column(&self) -> &'static str {
        AUDIT_SORTS.iter().find(|(k, _)| *k == self.sort).map(|(_, c)| *c).unwrap_or("event_time")
    }
}

pub const AUDIT_SORTS: &[(&str, &str)] =
    &[("time", "event_time"), ("action", "action"), ("user", "user_name"), ("ip", "client_ip"), ("target", "target")];

pub const AUDIT_ACTIONS: &[&str] =
    &["login", "login_failed", "login_locked", "logout", "create", "update", "enable", "disable", "delete", "import", "restore", "request", "approve", "reject", "withdraw"];

/// "2026-12-05 06:31:32.123456" (UTC event time as the stores print it)
pub fn valid_utc(s: &str) -> bool {
    s.len() >= 19 && s.len() <= 26 && s.bytes().all(|b| b.is_ascii_digit() || b" -:.".contains(&b))
}

/// YYYY-MM-DD
pub fn valid_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10 && b[4] == b'-' && b[7] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

/// LIKE pattern for "contains s": escapes the LIKE wildcards (the literal escaping comes after).
pub fn like_contains(s: &str) -> String {
    let mut o = String::from("%");
    for c in s.chars() {
        if matches!(c, '%' | '_' | '\\') {
            o.push('\\');
        }
        o.push(c);
    }
    o.push('%');
    o
}

/// `OWNER.TABLE` with Oracle identifier characters only.
pub fn valid_name(s: &str) -> bool {
    let ok = |p: &str| !p.is_empty() && p.len() <= 128 && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"_$#".contains(&b));
    matches!(s.split_once('.'), Some((a, b)) if ok(a) && ok(b))
}

/// `db.table` for the --table option.
pub fn valid_table_ref(s: &str) -> bool {
    let ok = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    matches!(s.split_once('.'), Some((a, b)) if ok(a) && ok(b))
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(valid_name("ERP.ORDERS"));
        assert!(valid_name("HR.EMP$HIST#1"));
        assert!(!valid_name("ERP"));
        assert!(!valid_name("ERP.ORDERS.X"));
        assert!(!valid_name("ERP.OR'DERS"));
        assert!(!valid_name("ERP. ORDERS"));
        assert!(!valid_name(".ORDERS"));
    }

    #[test]
    fn dates_and_like() {
        assert!(valid_date("2026-12-05"));
        assert!(!valid_date("2026-12-5"));
        assert!(!valid_date("2026-12-05' OR 1=1"));
        assert_eq!(like_contains("A_B%"), r"%A\_B\%%");
    }
}
