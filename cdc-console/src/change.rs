//! A change to the table list as data, so it can wait for approval and be
//! applied later exactly as it was reviewed.
//!
//! Each [`Op`] carries the row version it was made against. Applying first checks every
//! version (nothing is written if any table changed since), then writes one op at a time.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Op {
    pub name: String,
    /// what the audit log calls it: create | update | enable | disable | delete | restore
    pub action: String,
    /// the row's version (updated_at, UTC) when the change was made; None = the table must not
    /// exist (a create, or restoring a deleted table)
    pub version: Option<String>,
    /// {"enabled":..,"cfg":{..}} before / after; after None = delete
    pub before: Option<Value>,
    pub after: Option<Value>,
}

impl Op {
    /// enabled and cfg (compact JSON) to write; None for a delete
    pub fn target(&self) -> Option<(bool, String)> {
        let a = self.after.as_ref()?;
        let enabled = match &a["enabled"] {
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
            _ => false,
        };
        Some((enabled, a.get("cfg").cloned().unwrap_or_else(|| json!({})).to_string()))
    }
}

/// {"enabled":..,"cfg":{..}} from a stored row (cfg text as the store returns it)
pub fn snapshot(enabled: bool, cfg_text: &str) -> Value {
    json!({ "enabled": enabled, "cfg": serde_json::from_str::<Value>(cfg_text).unwrap_or(Value::Null) })
}

pub fn to_json(ops: &[Op]) -> String {
    serde_json::to_string(ops).unwrap_or_else(|_| "[]".into())
}

pub fn from_json(s: &str) -> Vec<Op> {
    serde_json::from_str(s).unwrap_or_default()
}

/// "ERP.ORDERS, ERP.LINES, … (+3)" for the request list
pub fn summary(ops: &[Op]) -> String {
    let mut s = String::new();
    for (i, o) in ops.iter().enumerate() {
        let add = if i == 0 { o.name.clone() } else { format!(", {}", o.name) };
        if s.len() + add.len() > 900 {
            s.push_str(&format!(" … (+{})", ops.len() - i));
            break;
        }
        s.push_str(&add);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_target() {
        let ops = vec![Op { name: "A.X".into(), action: "update".into(), version: Some("2026-12-05 00:00:00.000001".into()), before: None, after: Some(snapshot(true, r#"{"uk_cols":["ID"]}"#)) }];
        let back = from_json(&to_json(&ops));
        assert_eq!(back, ops);
        assert_eq!(back[0].target(), Some((true, r#"{"uk_cols":["ID"]}"#.to_string())));
        let del = Op { after: None, ..back[0].clone() };
        assert_eq!(del.target(), None);
    }

    #[test]
    fn summary_is_capped() {
        let ops: Vec<Op> = (0..500).map(|i| Op { name: format!("S.TABLE_{i:04}"), action: "create".into(), version: None, before: None, after: None }).collect();
        let s = summary(&ops);
        assert!(s.len() < 1000 && s.ends_with(')'), "{s}");
    }
}
