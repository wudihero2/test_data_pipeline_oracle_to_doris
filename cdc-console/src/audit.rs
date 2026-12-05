//! Fallback for the audit log. Audit events go to the database table (`<db>.audit_log`); when
//! that insert fails, the event is appended here as one JSON line, so nothing is lost while
//! the database is unreachable. Load these lines back once it is up again.
//!   {"ts":"2026-12-05T08:00:00Z","db_error":"...","action":"update","user":"stan",...}

use serde_json::Value;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub struct Fallback {
    path: String,
    file: Mutex<File>,
}

impl Fallback {
    pub fn open(path: &str) -> Result<Fallback, String> {
        let file = OpenOptions::new().create(true).append(true).open(path).map_err(|e| format!("audit fallback file {path}: {e}"))?;
        Ok(Fallback { path: path.to_string(), file: Mutex::new(file) })
    }

    pub fn write(&self, mut rec: Value, db_error: &str) {
        rec["ts"] = Value::String(now_utc());
        rec["db_error"] = Value::String(db_error.to_string());
        let line = rec.to_string();
        eprintln!("error: audit event not stored in the database ({db_error}); written to {}", self.path);
        let mut f = self.file.lock().unwrap();
        if let Err(e) = writeln!(f, "{line}").and_then(|_| f.flush()) {
            eprintln!("error: cannot write audit fallback file either: {e}; event: {line}");
        }
    }
}

/// RFC 3339 UTC, without pulling in a date crate.
fn now_utc() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem / 60 % 60, rem % 60)
}
