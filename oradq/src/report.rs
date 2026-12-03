//! Text summary on stdout, and the result tables in Doris.
use crate::compare::{Diff, Outcome};
use crate::db::{BoxError, Doris};

pub struct Run<'a> {
    pub run_id: &'a str,
    pub oracle_table: &'a str,
    pub doris_table: &'a str,
    pub started: &'a str,
    pub finished: &'a str,
    pub status: &'a str,
    pub key: String,
    pub key_mode: &'a str,
    pub columns: usize,
    pub skipped: Vec<String>,
    pub notes: Vec<String>,
    pub elapsed_s: f64,
    pub message: String,
    pub params: String,
}

fn n(x: i128) -> String {
    let s = x.abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if x < 0 { format!("-{out}") } else { out }
}

/// Sample mode summary: sizes and the estimated share of differing keys (95% upper bound:
/// rule of three when none was found, else Wilson score).
pub fn sample_line(o: &Outcome) -> Option<String> {
    let s = o.sample.as_ref()?;
    let k = (s.keys - s.unusable).max(1) as f64;
    let mut keys: Vec<&Vec<String>> = o.diffs.iter().map(|d| &d.key).collect();
    keys.sort();
    keys.dedup();
    let d = keys.len() as f64;
    let p = d / k;
    let upper = if d == 0.0 {
        3.0 / k
    } else {
        let z = 1.96f64;
        (p + z * z / (2.0 * k) + z * ((p * (1.0 - p) + z * z / (4.0 * k)) / k).sqrt()) / (1.0 + z * z / k)
    };
    Some(format!(
        "{} keys sampled ({} from Oracle, {} from Doris), {} equal by checksum, {} compared row by row{}; \
         differing keys {} = {:.4}% (95% upper bound {:.4}%)",
        s.keys,
        s.from_oracle,
        s.from_doris,
        s.equal,
        s.candidates,
        if s.unusable > 0 { format!(", {} unusable keys", s.unusable) } else { String::new() },
        d as u64,
        p * 100.0,
        upper * 100.0
    ))
}

pub fn count(o: &Outcome, k: crate::compare::Kind) -> usize {
    o.diffs.iter().filter(|d| d.kind == k).count()
}

fn diff_line(d: &Diff, key: &[String]) -> String {
    let k: Vec<String> = key.iter().zip(&d.key).map(|(c, v)| format!("{c}={v}")).collect();
    let mut s = format!("{:<19} {}", d.kind.name(), k.join(" "));
    if d.copies > 1 {
        s.push_str(&format!("  ({} rows in Doris)", d.copies));
    }
    for (c, a, b) in d.cols.iter().take(5) {
        s.push_str(&format!("\n{:>22}{c}: oracle={} doris={}", "", a.as_deref().unwrap_or("NULL"), b.as_deref().unwrap_or("NULL")));
    }
    if d.cols.len() > 5 {
        s.push_str(&format!("\n{:>22}... {} more columns", "", d.cols.len() - 5));
    }
    s
}

pub fn print(r: &Run, o: &Outcome, key_cols: &[String], max_detail: usize) {
    use crate::compare::Kind::*;
    println!("oradq {}: {} vs {}  ->  {}", r.run_id, r.oracle_table, r.doris_table, r.status);
    println!("  key        {} ({} segments)", r.key, r.key_mode);
    println!("  columns    {} compared{}", r.columns, if r.skipped.is_empty() { String::new() } else { format!(", not compared: {}", r.skipped.join("; ")) });
    for note in &r.notes {
        println!("  note       {note}");
    }
    let est = o.sample.as_ref().is_some_and(|s| s.oracle_rows_estimated);
    println!("  rows       oracle {}{}  doris {}", if est { "~" } else { "" }, n(o.oracle_rows), n(o.doris_rows));
    if let Some(line) = sample_line(o) {
        println!("  sample     {line}");
    } else {
        println!(
        "  segments   {} at level 0, {} differ; {} level(s), {} fetched row by row ({} Oracle / {} Doris rows)",
        n(o.segments as i128),
        n(o.segments_diff as i128),
        o.levels,
        n(o.leaf_segments as i128),
        n(o.rows_fetched_oracle as i128),
        n(o.rows_fetched_doris as i128)
    );
        if let Some(k) = &o.key_scan {
            println!(
                "  key scan   {} segment(s): {} Oracle / {} Doris rows (key + checksum), {} key(s) differ{}",
                n(k.segments as i128),
                n(k.oracle_rows as i128),
                n(k.doris_rows as i128),
                n(k.keys_differ as i128),
                match &k.fallback {
                    Some(f) => format!("; fetched by segment instead of by key ({f})"),
                    None => " -> fetched and rechecked by key".into(),
                }
            );
        }
        println!("  oracle     {} full table scan(s)", o.ora_full_scans);
    }
    if o.undrilled_segments > 0 {
        println!(
            "  NOT CHECKED row by row: {} differing segments (up to {} rows) over --max-fetch-rows",
            n(o.undrilled_segments as i128),
            n(o.undrilled_rows_est)
        );
    }
    println!(
        "  result     missing_in_doris={} extra_in_doris={} duplicate_in_doris={} value_diff={}  (resolved on recheck: {})",
        count(o, MissingInDoris),
        count(o, ExtraInDoris),
        count(o, DuplicateInDoris),
        count(o, ValueDiff),
        o.resolved_on_recheck
    );
    if o.sample.is_none() && o.segments_diff > 0 && o.diffs.is_empty() && o.undrilled_segments == 0 {
        println!(
            "  note       {} segment checksum(s) differed but every row compared equal (rows changed during the run, \
             float rounding, or a text conversion Oracle does differently from the loader)",
            o.segments_diff
        );
    }
    if let Some(e) = &o.refused {
        println!(
            "  note       some Oracle values cannot be converted the way the loader does (it would reject them), \
             so those rows were compared on SQL text checksums: {}",
            e.lines().last().unwrap_or("").trim()
        );
    }
    if !r.message.is_empty() {
        println!("  message    {}", r.message);
    }
    for d in o.diffs.iter().take(max_detail.min(50)) {
        println!("    {}", diff_line(d, key_cols));
    }
    if o.diffs.len() > 50.min(max_detail) {
        println!("    ... {} more (see dq_diff with --result-db)", o.diffs.len() - 50.min(max_detail));
    }
    println!("  time       {:.1} s (oracle {:.1} s, doris {:.1} s, row fetch {:.1} s)", r.elapsed_s, o.oracle_s, o.doris_s, o.fetch_s);
}

pub fn create_tables(d: &Doris, db: &str, replication: Option<u32>) -> Result<(), BoxError> {
    let props = match replication {
        Some(r) => format!(" PROPERTIES (\"replication_num\" = \"{r}\")"),
        None => String::new(),
    };
    d.exec(&format!("CREATE DATABASE IF NOT EXISTS `{db}`"))?;
    d.exec(&format!(
        "CREATE TABLE IF NOT EXISTS `{db}`.dq_run (
  run_id VARCHAR(128) NOT NULL,
  started_at DATETIME NOT NULL,
  finished_at DATETIME,
  oracle_table VARCHAR(256),
  doris_table VARCHAR(256),
  status VARCHAR(16) COMMENT 'OK | DIFF | ERROR',
  key_columns VARCHAR(512),
  key_mode VARCHAR(16),
  oracle_rows BIGINT,
  doris_rows BIGINT,
  segments BIGINT,
  segments_diff BIGINT,
  rows_fetched BIGINT,
  undrilled_segments BIGINT,
  missing_in_doris BIGINT,
  extra_in_doris BIGINT,
  duplicate_in_doris BIGINT,
  value_diff BIGINT,
  resolved_on_recheck BIGINT,
  columns_compared INT,
  columns_skipped STRING,
  elapsed_s DOUBLE,
  message STRING,
  params STRING
) DUPLICATE KEY(run_id, started_at) DISTRIBUTED BY HASH(run_id) BUCKETS 1{props}"
    ))?;
    d.exec(&format!(
        "CREATE TABLE IF NOT EXISTS `{db}`.dq_diff (
  run_id VARCHAR(128) NOT NULL,
  oracle_table VARCHAR(256),
  doris_table VARCHAR(256),
  diff_type VARCHAR(32) COMMENT 'MISSING_IN_DORIS | EXTRA_IN_DORIS | DUPLICATE_IN_DORIS | VALUE_DIFF',
  pk STRING COMMENT 'JSON object of the key columns',
  column_name VARCHAR(256),
  oracle_value STRING,
  doris_value STRING,
  detected_at DATETIME
) DUPLICATE KEY(run_id) DISTRIBUTED BY HASH(run_id) BUCKETS 1{props}"
    ))?;
    Ok(())
}

/// Doris string literal (MySQL rules: backslash escapes)
fn s(v: &str) -> String {
    let mut o = String::with_capacity(v.len() + 2);
    o.push('\'');
    for c in v.chars() {
        match c {
            '\'' => o.push_str("\\'"),
            '\\' => o.push_str("\\\\"),
            '\0' => o.push_str("\\0"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            c => o.push(c),
        }
    }
    o.push('\'');
    o
}

fn so(v: &Option<String>) -> String {
    v.as_deref().map(s).unwrap_or_else(|| "NULL".into())
}

pub fn write(d: &Doris, db: &str, r: &Run, o: &Outcome, key_cols: &[String], max_detail: usize) -> Result<(), BoxError> {
    use crate::compare::Kind::*;
    let (segments, segments_diff) = match &o.sample {
        Some(s) => (s.keys, s.candidates),
        None => (o.segments, o.segments_diff),
    };
    let message = match sample_line(o) {
        Some(l) if r.message.is_empty() => format!("sample: {l}"),
        Some(l) => format!("{} | sample: {l}", r.message),
        None => r.message.clone(),
    };
    let sql = format!(
        "INSERT INTO `{db}`.dq_run VALUES ({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {})",
        s(r.run_id),
        s(r.started),
        s(r.finished),
        s(r.oracle_table),
        s(r.doris_table),
        s(r.status),
        s(&r.key),
        s(r.key_mode),
        o.oracle_rows,
        o.doris_rows,
        segments,
        segments_diff,
        o.rows_fetched_oracle + o.rows_fetched_doris,
        o.undrilled_segments,
        count(o, MissingInDoris),
        count(o, ExtraInDoris),
        count(o, DuplicateInDoris),
        count(o, ValueDiff),
        o.resolved_on_recheck,
        r.columns,
        s(&r.skipped.join("; ")),
        r.elapsed_s,
        s(&message),
        s(&r.params)
    );
    d.exec(&sql)?;
    let mut rows = Vec::new();
    for df in o.diffs.iter().take(max_detail) {
        let pk = serde_json::Value::Object(key_cols.iter().cloned().zip(df.key.iter().map(|v| serde_json::Value::String(v.clone()))).collect()).to_string();
        let head = format!("{}, {}, {}, {}, {}", s(r.run_id), s(r.oracle_table), s(r.doris_table), s(df.kind.name()), s(&pk));
        if df.cols.is_empty() {
            let note = if df.copies > 1 { Some(format!("{} rows", df.copies)) } else { None };
            rows.push(format!("({head}, NULL, NULL, {}, {})", so(&note), s(r.finished)));
        }
        for (c, a, b) in &df.cols {
            rows.push(format!("({head}, {}, {}, {}, {})", s(c), so(a), so(b), s(r.finished)));
        }
    }
    for chunk in rows.chunks(200) {
        d.exec(&format!("INSERT INTO `{db}`.dq_diff VALUES {}", chunk.join(",\n")))?;
    }
    Ok(())
}
