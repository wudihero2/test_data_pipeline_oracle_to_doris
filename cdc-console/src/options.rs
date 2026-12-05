//! The settings a user picks in the form, stored as keys of sync_table.cfg.
//!
//! To add an option: add one entry to OPTIONS. The form, the list columns (with sort and
//! filter) and saving follow it. Keys in cfg that are not listed here are kept on save.
//!
//! Kinds and how they are stored in cfg:
//!   Bool     true / false   (Doris VARIANT gives back 1 / 0: read true, 1 and "true" as on)
//!   Columns  ["ORDER_ID", "LINE_NO"]   (typed as "ORDER_ID, LINE_NO")
//!   Days     30 (1..=MAX_DAYS)
//! Every save also writes "model": "unique" (only Doris UNIQUE KEY tables are supported now).

use crate::i18n::{self, Lang};
use serde_json::{Map, Value};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Bool,
    Columns,
    Days,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Group {
    /// "Doris target table" section
    Target,
    /// "Sync options" section
    Sync,
}

pub struct Opt {
    /// key in cfg
    pub key: &'static str,
    pub kind: Kind,
    pub group: Group,
    pub required: bool,
    /// [Chinese, English]
    label: [&'static str; 2],
    help: [&'static str; 2],
    placeholder: [&'static str; 2],
}

/// longest retention a table may have (one year)
pub const MAX_DAYS: u32 = 365;

pub const MODEL_KEY: &str = "model";
pub const MODEL: &str = "unique";

pub const OPTIONS: &[Opt] = &[
    Opt {
        key: "uk_cols",
        kind: Kind::Columns,
        group: Group::Target,
        required: true,
        label: ["UK 欄位", "UK columns"],
        help: [
            "Doris UNIQUE KEY 的欄位，依序以逗號分隔，例如 ORDER_ID, LINE_NO。通常與 Oracle 的主鍵相同，可按「查詢 Oracle」帶入。",
            "Columns of the Doris UNIQUE KEY, in order, comma separated, e.g. ORDER_ID, LINE_NO. Usually the Oracle primary key; \"Look up in Oracle\" can fill it in.",
        ],
        placeholder: ["例：ORDER_ID, LINE_NO", "e.g. ORDER_ID, LINE_NO"],
    },
    Opt {
        key: "retention_days",
        kind: Kind::Days,
        group: Group::Target,
        required: true,
        label: ["保留天數", "Keep for (days)"],
        help: [
            "Doris 表中資料保留的天數，1 到 365（最多一年）。",
            "How many days of data the Doris table keeps, 1 to 365 (one year at most).",
        ],
        placeholder: ["1–365", "1–365"],
    },
    Opt {
        key: "ignore_delete",
        kind: Kind::Bool,
        group: Group::Sync,
        required: false,
        label: ["忽略刪除", "Ignore deletes"],
        help: [
            "開啟後，trigger 記錄的刪除（D）不會套用到 Doris：來源刪掉的資料，在 Doris 仍會保留。",
            "When on, deletes (D) recorded by the trigger are not applied to Doris: rows deleted at the source stay in Doris.",
        ],
        placeholder: ["", ""],
    },
];

fn pick(texts: &[&'static str; 2]) -> &'static str {
    match i18n::current() {
        Lang::Zh => texts[0],
        Lang::En => texts[1],
    }
}

/// An option's value as the page shows and edits it.
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Bool(bool),
    /// columns "A, B" or days "30"; "" = not set
    Text(String),
}

impl Val {
    pub fn on(&self) -> bool {
        matches!(self, Val::Bool(true))
    }
    pub fn text(&self) -> &str {
        match self {
            Val::Text(s) => s,
            Val::Bool(_) => "",
        }
    }
}

/// identifier for a Doris column name
fn valid_column(c: &str) -> bool {
    let mut b = c.bytes();
    matches!(b.next(), Some(x) if x.is_ascii_alphabetic() || x == b'_')
        && c.len() <= 128
        && c.bytes().all(|x| x.is_ascii_alphanumeric() || b"_$#".contains(&x))
}

impl Opt {
    pub fn label(&self) -> &'static str {
        pick(&self.label)
    }
    pub fn help(&self) -> &'static str {
        pick(&self.help)
    }
    pub fn placeholder(&self) -> &'static str {
        pick(&self.placeholder)
    }
    pub fn kind_name(&self) -> &'static str {
        match self.kind {
            Kind::Bool => "bool",
            Kind::Columns => "columns",
            Kind::Days => "days",
        }
    }

    pub fn default(&self) -> Val {
        match self.kind {
            Kind::Bool => Val::Bool(false),
            _ => Val::Text(String::new()),
        }
    }

    /// The option's value in a cfg object (tolerates VARIANT's 1/0 and other spellings).
    pub fn read(&self, cfg: &Map<String, Value>) -> Val {
        let v = cfg.get(self.key);
        match self.kind {
            Kind::Bool => Val::Bool(match v {
                Some(Value::Bool(b)) => *b,
                Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0),
                Some(Value::String(s)) => matches!(s.as_str(), "true" | "1"),
                _ => false,
            }),
            Kind::Columns => Val::Text(match v {
                Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
                Some(Value::String(s)) => s.clone(),
                _ => String::new(),
            }),
            Kind::Days => Val::Text(match v {
                Some(Value::Number(n)) => n.as_u64().map(|d| d.to_string()).unwrap_or_default(),
                Some(Value::String(s)) => s.clone(),
                _ => String::new(),
            }),
        }
    }

    /// Form input -> value; `raw` is None when a checkbox was not ticked.
    pub fn parse_form(&self, raw: Option<&str>) -> Val {
        match self.kind {
            Kind::Bool => Val::Bool(raw.is_some()),
            _ => Val::Text(raw.unwrap_or("").trim().to_string()),
        }
    }

    /// Value -> what goes into cfg (None = remove the key), or an error message for the user.
    pub fn to_json(&self, v: &Val) -> Result<Option<Value>, String> {
        let zh = i18n::current() == Lang::Zh;
        match (self.kind, v) {
            (Kind::Bool, Val::Bool(b)) => Ok(Some(Value::Bool(*b))),
            (Kind::Columns, Val::Text(s)) => {
                let mut cols: Vec<String> = Vec::new();
                for c in s.split([',', ' ', '\n', '\t']).map(str::trim).filter(|c| !c.is_empty()) {
                    if !valid_column(c) {
                        return Err(if zh { format!("{}：「{c}」不是合法的欄位名稱。", self.label()) } else { format!("{}: \"{c}\" is not a valid column name.", self.label()) });
                    }
                    if !cols.iter().any(|x| x.eq_ignore_ascii_case(c)) {
                        cols.push(c.to_string());
                    }
                }
                if cols.is_empty() {
                    return if self.required {
                        Err(if zh { format!("請填寫{}。", self.label()) } else { format!("{} is required.", self.label()) })
                    } else {
                        Ok(None)
                    };
                }
                Ok(Some(Value::Array(cols.into_iter().map(Value::String).collect())))
            }
            (Kind::Days, Val::Text(s)) => {
                if s.is_empty() {
                    return if self.required { Err(if zh { format!("請填寫{}。", self.label()) } else { format!("{} is required.", self.label()) }) } else { Ok(None) };
                }
                match s.parse::<u32>() {
                    Ok(d) if (1..=MAX_DAYS).contains(&d) => Ok(Some(Value::from(d))),
                    _ => Err(if zh { format!("{}必須是 1 到 {MAX_DAYS} 的整數。", self.label()) } else { format!("{} must be a whole number from 1 to {MAX_DAYS}.", self.label()) }),
                }
            }
            _ => Ok(None),
        }
    }

    /// The value as one list cell shows it (and as text filters match it).
    pub fn display(&self, v: &Val) -> String {
        let zh = i18n::current() == Lang::Zh;
        match (self.kind, v) {
            (Kind::Bool, Val::Bool(b)) => (if *b { if zh { "是" } else { "Yes" } } else if zh { "否" } else { "No" }).into(),
            (Kind::Days, Val::Text(s)) if s.is_empty() => (if zh { "未設定" } else { "Not set" }).into(),
            (Kind::Days, Val::Text(s)) => if zh { format!("{s} 天") } else { format!("{s} days") },
            (_, Val::Text(s)) => s.clone(),
            _ => String::new(),
        }
    }

    /// Sort key for the list: Bool on first, days ascending with "not set" last, columns by text.
    pub fn sort_key(&self, v: &Val) -> (u64, String) {
        match (self.kind, v) {
            (Kind::Bool, Val::Bool(b)) => (u64::from(!*b), String::new()),
            (Kind::Days, Val::Text(s)) => (s.parse().unwrap_or(u64::MAX), String::new()),
            (_, Val::Text(s)) => (0, s.to_uppercase()),
            _ => (0, String::new()),
        }
    }
}

/// cfg text from the database -> object (anything unreadable becomes empty).
pub fn parse(cfg: &str) -> Map<String, Value> {
    match serde_json::from_str::<Value>(cfg) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

/// Every option's value, in OPTIONS order.
pub fn values(cfg: &Map<String, Value>) -> Vec<Val> {
    OPTIONS.iter().map(|o| o.read(cfg)).collect()
}

/// `base` with the options set to `vals` (OPTIONS order) and "model" = "unique".
/// Keys that are not options stay untouched. Errors are messages for the user.
pub fn apply(mut base: Map<String, Value>, vals: &[Val]) -> Result<Map<String, Value>, Vec<String>> {
    let mut errors = Vec::new();
    for (o, v) in OPTIONS.iter().zip(vals) {
        match o.to_json(v) {
            Ok(Some(j)) => {
                base.insert(o.key.to_string(), j);
            }
            Ok(None) => {
                base.remove(o.key);
            }
            Err(e) => errors.push(e),
        }
    }
    base.insert(MODEL_KEY.to_string(), Value::String(MODEL.to_string()));
    if errors.is_empty() { Ok(base) } else { Err(errors) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opt(key: &str) -> &'static Opt {
        OPTIONS.iter().find(|o| o.key == key).unwrap()
    }

    #[test]
    fn reads_variant_values() {
        let cfg = parse(r#"{"ignore_delete":1,"uk_cols":["A", "B"],"retention_days":30}"#);
        assert_eq!(opt("ignore_delete").read(&cfg), Val::Bool(true));
        assert_eq!(opt("uk_cols").read(&cfg), Val::Text("A, B".into()));
        assert_eq!(opt("retention_days").read(&cfg), Val::Text("30".into()));
        assert_eq!(opt("retention_days").read(&parse("{}")), Val::Text(String::new()));
        assert_eq!(opt("ignore_delete").read(&parse("not json")), Val::Bool(false));
    }

    #[test]
    fn apply_validates_and_keeps_other_keys() {
        let ok = apply(parse(r#"{"tgt":"x","retention_days":7}"#), &[Val::Text("order_id  LINE_NO,ORDER_ID".into()), Val::Text("365".into()), Val::Bool(true)]).unwrap();
        assert_eq!(Value::Object(ok).to_string(), r#"{"tgt":"x","retention_days":365,"uk_cols":["order_id","LINE_NO"],"ignore_delete":true,"model":"unique"}"#);
        // retention is required and at most a year
        assert!(apply(Map::new(), &[Val::Text("A".into()), Val::Text("".into()), Val::Bool(false)]).is_err());
        assert!(apply(Map::new(), &[Val::Text("A".into()), Val::Text("366".into()), Val::Bool(false)]).is_err());
        let bad = apply(Map::new(), &[Val::Text("".into()), Val::Text("0".into()), Val::Bool(false)]).unwrap_err();
        assert_eq!(bad.len(), 2, "{bad:?}");
        assert!(apply(Map::new(), &[Val::Text("A; DROP".into()), Val::Text("30".into()), Val::Bool(false)]).is_err());
    }
}
