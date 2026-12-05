//! Export the whole table list as JSON, and import such a file back.
//!
//! File format (`tables` may also be given as a bare top-level array):
//!   {"format": "doris-loader/v1", "exported_at": "...",
//!    "tables": [{"name": "ERP.ORDERS", "enabled": true,
//!                "cfg": {"uk_cols": ["ORDER_ID"], "retention_days": 30, "ignore_delete": false}}]}
//!
//! Import is strict on purpose: unknown keys (a typo such as "uk_col") and values of the wrong
//! JSON type ("30" in quotes, 1 for true) are errors, not guesses. One error anywhere and nothing
//! is applied. Tables that are not in the file are left alone (never deleted or disabled).

use crate::diff;
use crate::i18n::{self, Lang};
use crate::options::{self, Kind, MODEL, MODEL_KEY, OPTIONS, Val};
use crate::store::{SyncRow, valid_name};
use serde_json::{Map, Value, json};

pub const FORMAT: &str = "doris-loader/v1";
pub const MAX_ENTRIES: usize = 10_000;
/// errors listed in the page; the rest are counted
const MAX_ERRORS: usize = 50;

/// The table list as a pretty JSON file. Only option keys are written (plus name / enabled),
/// so the file imports back as it is. A stored value that is not valid any more (say an old row
/// without retention days) is left out, and the import then reports it.
pub fn export(rows: &[SyncRow], exported_at: &str) -> String {
    let tables: Vec<Value> = rows
        .iter()
        .map(|r| {
            let stored = options::parse(&r.cfg);
            let mut cfg = Map::new();
            for o in OPTIONS {
                if let Ok(Some(v)) = o.to_json(&o.read(&stored)) {
                    cfg.insert(o.key.to_string(), v);
                }
            }
            json!({ "name": r.name, "enabled": r.enabled, "cfg": cfg })
        })
        .collect();
    let mut s = serde_json::to_string_pretty(&json!({ "format": FORMAT, "exported_at": exported_at, "tables": tables })).unwrap_or_default();
    s.push('\n');
    s
}

/// One checked table from the file.
#[derive(Debug)]
pub struct Entry {
    pub name: String,
    pub enabled: bool,
    /// option values in OPTIONS order, already validated
    pub vals: Vec<Val>,
}

fn zh() -> bool {
    i18n::current() == Lang::Zh
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "true/false",
        Value::Number(_) => if zh() { "數字" } else { "number" },
        Value::String(_) => if zh() { "字串" } else { "string" },
        Value::Array(_) => if zh() { "陣列" } else { "array" },
        Value::Object(_) => if zh() { "物件" } else { "object" },
    }
}

/// A JSON value -> the option's value, with the exact type the export writes.
fn read_strict(o: &options::Opt, v: &Value) -> Result<Val, String> {
    let z = zh();
    match (o.kind, v) {
        (Kind::Bool, Value::Bool(b)) => Ok(Val::Bool(*b)),
        (Kind::Bool, other) => Err(if z { format!("{} 要寫 true 或 false（不加引號），不是{}", o.key, type_name(other)) } else { format!("{} must be true or false (no quotes), not a {}", o.key, type_name(other)) }),
        (Kind::Columns, Value::Array(a)) => {
            let mut cols = Vec::new();
            for c in a {
                match c.as_str() {
                    Some(s) => cols.push(s.trim().to_string()),
                    None => return Err(if z { format!("{} 的每個欄位都要是字串", o.key) } else { format!("every column in {} must be a string", o.key) }),
                }
            }
            Ok(Val::Text(cols.join(", ")))
        }
        (Kind::Columns, other) => Err(if z { format!("{} 要寫成欄位陣列，例如 [\"ORDER_ID\"]，不是{}", o.key, type_name(other)) } else { format!("{} must be an array of columns, e.g. [\"ORDER_ID\"], not a {}", o.key, type_name(other)) }),
        (Kind::Days, Value::Number(n)) => match n.as_u64() {
            Some(d) => Ok(Val::Text(d.to_string())),
            None => Err(if z { format!("{} 必須是整數", o.key) } else { format!("{} must be a whole number", o.key) }),
        },
        (Kind::Days, other) => Err(if z { format!("{} 要寫數字（不加引號），不是{}", o.key, type_name(other)) } else { format!("{} must be a number (no quotes), not a {}", o.key, type_name(other)) }),
    }
}

/// The checks for one entry; errors are messages without the "entry N" prefix.
fn check_entry(v: &Value) -> Result<Entry, Vec<String>> {
    let z = zh();
    let Value::Object(m) = v else {
        return Err(vec![if z { format!("要是物件 {{\"name\":..}}，不是{}", type_name(v)) } else { format!("must be an object {{\"name\":..}}, not a {}", type_name(v)) }]);
    };
    let mut errs = Vec::new();
    for k in m.keys().filter(|k| !matches!(k.as_str(), "name" | "enabled" | "cfg")) {
        errs.push(if z { format!("不認得的欄位「{k}」（只能有 name、enabled、cfg）") } else { format!("unknown key \"{k}\" (only name, enabled, cfg)") });
    }
    let name = match m.get("name") {
        Some(Value::String(s)) if valid_name(s.trim()) => s.trim().to_string(),
        Some(Value::String(s)) => {
            errs.push(if z { format!("name「{s}」格式不對，要是 SCHEMA.TABLE") } else { format!("name \"{s}\" must look like SCHEMA.TABLE") });
            String::new()
        }
        _ => {
            errs.push(if z { "缺少 name（字串）".to_string() } else { "name (a string) is missing".to_string() });
            String::new()
        }
    };
    let enabled = match m.get("enabled") {
        Some(Value::Bool(b)) => *b,
        Some(other) => {
            errs.push(if z { format!("enabled 要寫 true 或 false（不加引號），不是{}", type_name(other)) } else { format!("enabled must be true or false (no quotes), not a {}", type_name(other)) });
            false
        }
        None => {
            errs.push(if z { "缺少 enabled（true 或 false）".to_string() } else { "enabled (true or false) is missing".to_string() });
            false
        }
    };
    let empty = Map::new();
    let cfg = match m.get("cfg") {
        Some(Value::Object(c)) => c,
        Some(other) => {
            errs.push(if z { format!("cfg 要是物件，不是{}", type_name(other)) } else { format!("cfg must be an object, not a {}", type_name(other)) });
            &empty
        }
        None => &empty,
    };
    for (k, v) in cfg {
        if k == MODEL_KEY {
            if v.as_str() != Some(MODEL) {
                errs.push(if z { format!("cfg.{MODEL_KEY} 目前只能是 \"{MODEL}\"") } else { format!("cfg.{MODEL_KEY} can only be \"{MODEL}\" for now") });
            }
        } else if !OPTIONS.iter().any(|o| o.key == k) {
            let known = OPTIONS.iter().map(|o| o.key).collect::<Vec<_>>().join(", ");
            errs.push(if z { format!("cfg 裡不認得的設定「{k}」（可用的有 {known}）") } else { format!("unknown setting \"{k}\" in cfg (known: {known})") });
        }
    }
    let mut vals = Vec::new();
    for o in OPTIONS {
        match cfg.get(o.key) {
            None => vals.push(o.default()),
            Some(v) => match read_strict(o, v) {
                Ok(val) => vals.push(val),
                Err(e) => {
                    errs.push(e);
                    vals.push(o.default());
                }
            },
        }
    }
    // the same checks as the form (required, column names, 1..=365 days)
    if let Err(es) = options::apply(Map::new(), &vals) {
        // a value already reported as the wrong type also shows up here as "required": skip those
        let typed: Vec<&str> = OPTIONS.iter().filter(|o| cfg.contains_key(o.key) && errs.iter().any(|e| e.starts_with(o.key))).map(|o| o.label()).collect();
        errs.extend(es.into_iter().filter(|e| !typed.iter().any(|l| e.contains(l))));
    }
    if errs.is_empty() { Ok(Entry { name, enabled, vals }) } else { Err(errs) }
}

/// The file's text -> checked entries, or every problem found (capped) for the user.
pub fn parse(text: &str) -> Result<Vec<Entry>, Vec<String>> {
    let z = zh();
    let text = text.trim_start_matches('\u{feff}');
    if text.trim().is_empty() {
        return Err(vec![if z { "沒有內容：請選擇檔案或貼上 JSON。".into() } else { "Nothing to import: choose a file or paste JSON.".into() }]);
    }
    let v: Value = serde_json::from_str(text).map_err(|e| vec![if z { format!("不是合法的 JSON：{e}") } else { format!("Not valid JSON: {e}") }])?;
    let items = match &v {
        Value::Array(a) => a,
        Value::Object(m) => {
            let mut errs = Vec::new();
            for k in m.keys().filter(|k| !matches!(k.as_str(), "format" | "exported_at" | "tables")) {
                errs.push(if z { format!("最外層不認得的欄位「{k}」（只能有 format、exported_at、tables）") } else { format!("unknown top-level key \"{k}\" (only format, exported_at, tables)") });
            }
            match m.get("format") {
                None => {}
                Some(Value::String(f)) if f == FORMAT => {}
                Some(f) => errs.push(if z { format!("format 是 {f}，這版只認得 \"{FORMAT}\"") } else { format!("format is {f}; this version reads \"{FORMAT}\" only") }),
            }
            match m.get("tables") {
                Some(Value::Array(a)) if errs.is_empty() => a,
                Some(Value::Array(_)) => return Err(errs),
                _ => {
                    errs.push(if z { "缺少 tables 陣列".into() } else { "the tables array is missing".into() });
                    return Err(errs);
                }
            }
        }
        other => return Err(vec![if z { format!("最外層要是物件或陣列，不是{}", type_name(other)) } else { format!("the top level must be an object or an array, not a {}", type_name(other)) }]),
    };
    if items.is_empty() {
        return Err(vec![if z { "tables 是空的，沒有要匯入的表。".into() } else { "tables is empty: nothing to import.".into() }]);
    }
    if items.len() > MAX_ENTRIES {
        return Err(vec![if z { format!("一次最多匯入 {MAX_ENTRIES} 張表，這個檔案有 {} 張。", items.len()) } else { format!("At most {MAX_ENTRIES} tables per import; this file has {}.", items.len()) }]);
    }
    let mut out = Vec::with_capacity(items.len());
    let mut errs: Vec<String> = Vec::new();
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (i, item) in items.iter().enumerate() {
        let no = i + 1;
        let label = |name: &str| match (z, name.is_empty()) {
            (true, true) => format!("第 {no} 筆："),
            (true, false) => format!("第 {no} 筆（{name}）："),
            (false, true) => format!("Entry {no}: "),
            (false, false) => format!("Entry {no} ({name}): "),
        };
        match check_entry(item) {
            Ok(e) => {
                // the same table twice (names compare without case: Oracle names are upper case)
                if let Some(first) = seen.insert(e.name.to_uppercase(), no) {
                    errs.push(format!("{}{}", label(&e.name), if z { format!("跟第 {first} 筆重複") } else { format!("same table as entry {first}") }));
                }
                out.push(e);
            }
            Err(es) => {
                let name = item.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
                errs.extend(es.into_iter().map(|e| format!("{}{e}", label(&name))));
            }
        }
    }
    if errs.is_empty() {
        return Ok(out);
    }
    if errs.len() > MAX_ERRORS {
        let more = errs.len() - MAX_ERRORS;
        errs.truncate(MAX_ERRORS);
        errs.push(if z { format!("……還有 {more} 個錯誤") } else { format!("... and {more} more errors") });
    }
    Err(errs)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Change {
    New,
    Update,
    Same,
}

/// What the import would do to one table.
pub struct Planned {
    pub name: String,
    pub change: Change,
    pub enabled: bool,
    /// the cfg that would be stored (options from the file, other stored keys kept)
    pub cfg: Map<String, Value>,
    /// the row as it is now (None for a new table)
    pub before: Option<SyncRow>,
}

/// audit-style snapshot {"enabled":..,"cfg":{..}}
pub fn snapshot(enabled: bool, cfg: &Value) -> Value {
    json!({ "enabled": enabled, "cfg": cfg })
}

impl Planned {
    pub fn before_snapshot(&self) -> Option<Value> {
        self.before.as_ref().map(|b| snapshot(b.enabled, &serde_json::from_str::<Value>(&b.cfg).unwrap_or(Value::Null)))
    }
    pub fn after_snapshot(&self) -> Value {
        snapshot(self.enabled, &Value::Object(self.cfg.clone()))
    }
    /// git-style lines for the preview
    pub fn diff(&self) -> Vec<diff::Line> {
        let before = self.before_snapshot().map(|v| v.to_string()).unwrap_or_default();
        diff::diff(&diff::canonical_lines(&before), &diff::canonical_lines(&self.after_snapshot().to_string()))
    }
}

/// Compares the file with the current rows (matched by exact name).
pub fn plan(entries: Vec<Entry>, current: &[SyncRow]) -> Vec<Planned> {
    entries
        .into_iter()
        .map(|e| {
            let before = current.iter().find(|r| r.name == e.name).cloned();
            let base = before.as_ref().map(|b| options::parse(&b.cfg)).unwrap_or_default();
            // unchanged = same switch and every option means the same (a missing ignore_delete
            // and false are equal, VARIANT's 1 and true are equal); other keys are not touched
            let change = match &before {
                None => Change::New,
                Some(b) if b.enabled == e.enabled && OPTIONS.iter().zip(&e.vals).all(|(o, v)| o.to_json(&o.read(&base)) == o.to_json(v)) => Change::Same,
                Some(_) => Change::Update,
            };
            // parse() already checked these values, so apply cannot fail here
            let cfg = options::apply(base, &e.vals).unwrap_or_default();
            Planned { name: e.name, change, enabled: e.enabled, cfg, before }
        })
        .collect()
}

/// Fingerprint of the whole table as it is now (every name and version): the preview carries it,
/// and the import is refused if anything changed in between. FNV-1a, stable across restarts.
pub fn version_token(current: &[SyncRow]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut rows: Vec<&SyncRow> = current.iter().collect();
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    for r in rows {
        for b in r.name.bytes().chain([0]).chain(r.updated_at.bytes()).chain([b'\n']) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}

/// UTC now as "2026-12-05T07:30:00Z" (and the compact form for the file name), without a date crate.
pub fn utc_now() -> (String, String) {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    // days since 1970-01-01 -> civil date (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let (hh, mm, ss) = (rem / 3600, rem % 3600 / 60, rem % 60);
    (format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z"), format!("{y:04}{m:02}{d:02}-{hh:02}{mm:02}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, enabled: bool, cfg: &str) -> SyncRow {
        SyncRow { name: name.into(), enabled, cfg: cfg.into(), updated_at: "2026-12-05 00:00:00".into(), updated_local: String::new() }
    }

    #[test]
    fn export_then_import_is_unchanged() {
        let rows = vec![
            row("ERP.ORDERS", true, r#"{"uk_cols":["ORDER_ID"],"retention_days":30,"ignore_delete":1,"model":"unique","extra":"kept"}"#),
            row("ERP.LINES", false, r#"{"uk_cols":["ORDER_ID","LINE_NO"],"retention_days":365,"model":"unique"}"#),
        ];
        let file = export(&rows, "2026-12-05T00:00:00Z");
        assert!(!file.contains("extra") && !file.contains("model"), "{file}");
        let plan = plan(parse(&file).unwrap(), &rows);
        assert!(plan.iter().all(|p| p.change == Change::Same));
        // keys that are not options stay in the stored cfg
        assert_eq!(plan[0].cfg.get("extra"), Some(&Value::from("kept")));
    }

    #[test]
    fn new_update_same() {
        let rows = vec![row("A.X", true, r#"{"uk_cols":["ID"],"retention_days":30}"#), row("A.Y", true, r#"{"uk_cols":["ID"],"retention_days":30,"model":"unique"}"#)];
        let file = r#"[{"name":"A.X","enabled":false,"cfg":{"uk_cols":["ID"],"retention_days":30}},
                       {"name":"A.Y","enabled":true,"cfg":{"uk_cols":["ID"],"retention_days":30,"ignore_delete":false}},
                       {"name":"A.Z","enabled":true,"cfg":{"uk_cols":["ID"],"retention_days":7}}]"#;
        let kinds: Vec<Change> = plan(parse(file).unwrap(), &rows).iter().map(|p| p.change).collect();
        assert_eq!(kinds, vec![Change::Update, Change::Same, Change::New]);
    }

    #[test]
    fn strict_types_and_unknown_keys() {
        let errs = parse(r#"{"format":"doris-loader/v1","tables":[
            {"name":"A.X","enabled":"true","cfg":{"uk_cols":"ID","retention_days":"30"}},
            {"name":"A.Y","enabled":true,"cfg":{"uk_col":["ID"],"retention_days":366}},
            {"name":"a.y","enabled":true,"cfg":{"uk_cols":["ID"],"retention_days":1}},
            {"name":"bad name","enabled":true,"cfg":{"uk_cols":["ID"],"retention_days":1}}]}"#)
        .unwrap_err();
        let all = errs.join("\n");
        for want in ["enabled", "uk_cols", "retention_days", "uk_col", "365", "bad name"] {
            assert!(all.contains(want), "missing {want} in:\n{all}");
        }
        // a value of the wrong type is reported once, not again as "required"
        assert_eq!(errs.iter().filter(|e| e.contains("A.X")).count(), 3, "{all}");
        assert!(parse("{").is_err());
        assert!(parse(r#"{"format":"other","tables":[]}"#).is_err());
        assert!(parse(r#"{"tables":[], "x":1}"#).is_err());
    }

    #[test]
    fn duplicates_without_case() {
        let e = parse(r#"[{"name":"A.X","enabled":true,"cfg":{"uk_cols":["ID"],"retention_days":1}},{"name":"a.x","enabled":true,"cfg":{"uk_cols":["ID"],"retention_days":1}}]"#).unwrap_err();
        assert_eq!(e.len(), 1, "{e:?}");
    }

    #[test]
    fn token_changes_with_any_row() {
        let a = vec![row("A.X", true, "{}")];
        let mut b = vec![row("A.X", true, "{}")];
        assert_eq!(version_token(&a), version_token(&b));
        b[0].updated_at = "2026-12-05 00:00:01".into();
        assert_ne!(version_token(&a), version_token(&b));
    }

    #[test]
    fn utc_now_shape() {
        let (iso, short) = utc_now();
        assert_eq!(iso.len(), 20);
        assert_eq!(short.len(), 13);
    }
}
