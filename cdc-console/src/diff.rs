//! Line diff of two audit snapshots, shown like `git diff`.
//!
//! Both sides are first put in one canonical form (keys sorted, option values as true/false),
//! so a value that only looks different (VARIANT's 1 vs true, another key order) is not
//! reported as a change.

use crate::options::{self, OPTIONS};
use serde_json::{Map, Value};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Same,
    Del,
    Add,
}

#[derive(Debug)]
pub struct Line {
    pub kind: Kind,
    /// line number on the old / new side (0 = none)
    pub old_no: usize,
    pub new_no: usize,
    pub text: String,
}

impl Line {
    pub fn sign(&self) -> &'static str {
        match self.kind {
            Kind::Same => " ",
            Kind::Del => "-",
            Kind::Add => "+",
        }
    }
    pub fn class(&self) -> &'static str {
        match self.kind {
            Kind::Same => "cc-d-same",
            Kind::Del => "cc-d-del",
            Kind::Add => "cc-d-add",
        }
    }
    pub fn old_label(&self) -> String {
        if self.old_no == 0 { String::new() } else { self.old_no.to_string() }
    }
    pub fn new_label(&self) -> String {
        if self.new_no == 0 { String::new() } else { self.new_no.to_string() }
    }
}

fn sorted(v: Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut items: Vec<(String, Value)> = m.into_iter().map(|(k, v)| (k, sorted(v))).collect();
            items.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(items.into_iter().collect::<Map<_, _>>())
        }
        Value::Array(a) => Value::Array(a.into_iter().map(sorted).collect()),
        other => other,
    }
}

/// Audit snapshot text ({"enabled":..,"cfg":{..}}) -> canonical pretty JSON lines.
pub fn canonical_lines(snapshot: &str) -> Vec<String> {
    if snapshot.is_empty() {
        return vec![];
    }
    let Ok(mut v) = serde_json::from_str::<Value>(snapshot) else {
        return snapshot.lines().map(str::to_string).collect();
    };
    if let Some(cfg) = v.get_mut("cfg").and_then(Value::as_object_mut) {
        // only booleans need it: VARIANT stores them as 1 / 0
        for o in OPTIONS.iter().filter(|o| o.kind == options::Kind::Bool) {
            if cfg.contains_key(o.key) {
                let on = o.read(cfg).on();
                cfg.insert(o.key.to_string(), Value::Bool(on));
            }
        }
    }
    serde_json::to_string_pretty(&sorted(v)).unwrap_or_default().lines().map(str::to_string).collect()
}

/// Longest-common-subsequence line diff (snapshots are a few dozen lines).
pub fn diff(old: &[String], new: &[String]) -> Vec<Line> {
    let (n, m) = (old.len(), new.len());
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if old[i] == new[j] { lcs[i + 1][j + 1] + 1 } else { lcs[i + 1][j].max(lcs[i][j + 1]) };
        }
    }
    let (mut i, mut j, mut out) = (0, 0, Vec::with_capacity(n + m));
    while i < n || j < m {
        if i < n && j < m && old[i] == new[j] {
            out.push(Line { kind: Kind::Same, old_no: i + 1, new_no: j + 1, text: old[i].clone() });
            i += 1;
            j += 1;
        } else if j < m && (i == n || lcs[i][j + 1] >= lcs[i + 1][j]) {
            out.push(Line { kind: Kind::Add, old_no: 0, new_no: j + 1, text: new[j].clone() });
            j += 1;
        } else {
            out.push(Line { kind: Kind::Del, old_no: i + 1, new_no: 0, text: old[i].clone() });
            i += 1;
        }
    }
    // git shows the removed line before the added one
    for k in 1..out.len() {
        let mut p = k;
        while p > 0 && out[p - 1].kind == Kind::Add && out[p].kind == Kind::Del {
            out.swap(p - 1, p);
            p -= 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variant_one_equals_true_and_key_order_is_ignored() {
        let a = canonical_lines(r#"{"enabled":true,"cfg":{"ignore_delete":1,"extra":"x"}}"#);
        let b = canonical_lines(r#"{"cfg":{"extra":"x","ignore_delete":true},"enabled":true}"#);
        assert!(diff(&a, &b).iter().all(|l| l.kind == Kind::Same));
    }

    #[test]
    fn one_changed_line() {
        let a = canonical_lines(r#"{"enabled":true,"cfg":{"ignore_delete":1}}"#);
        let b = canonical_lines(r#"{"enabled":false,"cfg":{"ignore_delete":1}}"#);
        let d = diff(&a, &b);
        let changed: Vec<String> = d.iter().filter(|l| l.kind != Kind::Same).map(|l| format!("{}{}", l.sign(), l.text.trim())).collect();
        assert_eq!(changed, vec!["-\"enabled\": true", "+\"enabled\": false"]);
    }

    #[test]
    fn create_is_all_added() {
        let d = diff(&[], &canonical_lines(r#"{"enabled":false,"cfg":{}}"#));
        assert!(!d.is_empty() && d.iter().all(|l| l.kind == Kind::Add));
    }
}
