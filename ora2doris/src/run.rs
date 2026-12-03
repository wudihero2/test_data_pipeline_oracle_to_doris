//! A whole job: plan (charsets, select list, ROWID split, schema check), workers, 2PC.
use std::time::Instant;

/// progress/diagnostic line on stderr, unless --quiet (library callers)
macro_rules! say {
    ($cfg:expr, $($a:tt)*) => { if !$cfg.quiet { eprintln!($($a)*) } };
}

use crate::config::{Config, EXTENTS_SQL, Output, assign, group_ranges};
use crate::doris::{self, BoxError};
use crate::engine::{self, Job, WorkerStats};
use crate::oci::{self, Conn, Env};
use crate::target;

/// Refused before any data moved (exit code 3).
#[derive(Debug)]
pub struct PlanError(pub String);
impl std::fmt::Display for PlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "plan: {}", self.0)
    }
}
impl std::error::Error for PlanError {}

/// Workers failed after the job started; `report` is the JSON report (printed by `main`).
#[derive(Debug)]
pub struct Failed {
    pub report: serde_json::Value,
    pub msg: String,
}
impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}
impl std::error::Error for Failed {}

pub fn plan_err(e: impl Into<String>) -> BoxError {
    Box::new(PlanError(e.into()))
}

const COLUMNS_SQL: &str = "\
SELECT column_name, data_type, NVL(data_type_owner, '-') FROM all_tab_columns
WHERE owner = NVL(:1, SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')) AND table_name = :2
ORDER BY column_id";

/// `--columns *` on a table: build the select list from the dictionary, so types an older
/// client would misread are converted in SQL (JSON arrives as OSON bytes through a 19c
/// client, BOOLEAN as NUMBER) and types without a faithful text form are refused by name.
/// Returns (select list, names of time-zone columns converted to UTC in SQL).
/// LOB columns get a hidden NOT NULL flag: the LOB data interface reports EMPTY_CLOB() as
/// NULL, but an empty LOB is a value ('' in Doris), not NULL.
pub fn compile_select(conn: &Conn, cfg: &Config, owner: &str, table: &str) -> Result<(String, Vec<String>), BoxError> {
    let mut rows = conn.query_strings(COLUMNS_SQL, &[owner, table])?;
    if rows.is_empty() {
        return Err(plan_err(format!("table {table} not found (or no privilege on it)")));
    }
    if let Some(pick) = &cfg.pick {
        let mut picked = Vec::with_capacity(pick.len());
        for name in pick {
            let r = rows.iter().find(|r| r[0].as_deref() == Some(name.as_str()));
            picked.push(r.cloned().ok_or_else(|| plan_err(format!("column {name} not found in {table}")))?);
        }
        rows = picked;
    }
    let mut sel = Vec::new();
    let mut flags = Vec::new();
    let mut tz_cols = Vec::new();
    let mut bad = Vec::new();
    for r in rows {
        let name = r[0].clone().unwrap_or_default();
        let ty = r[1].clone().unwrap_or_default();
        let owner = r[2].clone().unwrap_or_default();
        let q = format!("\"{}\"", name.replace('"', "\"\""));
        let item = match ty.as_str() {
            "JSON" => format!("JSON_SERIALIZE(t.{q} RETURNING CLOB) {q}"),
            "BOOLEAN" => format!("CASE WHEN t.{q} THEN 1 WHEN NOT t.{q} THEN 0 END {q}"),
            "XMLTYPE" => format!("XMLSERIALIZE(CONTENT t.{q} AS CLOB NO INDENT) {q}"),
            // UTC computed by the database with its own time zone file: no client tz files
            // involved (a client/server tz file mismatch gives ORA-01805 for named regions)
            _ if ty.contains("TIME ZONE") && cfg.tz_utc => {
                tz_cols.push(name.clone());
                format!("SYS_EXTRACT_UTC(t.{q}) {q}")
            }
            "CLOB" | "NCLOB" | "BLOB" => {
                flags.push(format!("CASE WHEN t.{q} IS NULL THEN 0 ELSE 1 END {}{}", engine::HIDDEN_NN, sel.len()));
                format!("t.{q}")
            }
            "BFILE" | "VECTOR" | "ANYDATA" | "ANYTYPE" | "ANYDATASET" | "SDO_GEOMETRY" | "MLSLABEL" | "UNDEFINED" => {
                bad.push(format!("column {name}: type {ty} has no faithful text form; leave it out or convert it in --columns"));
                continue;
            }
            _ if owner != "-" && owner != "SYS" || ty.starts_with("REF ") => {
                bad.push(format!("column {name}: user-defined type {owner}.{ty} (object/VARRAY/nested table) is not supported; convert it in --columns"));
                continue;
            }
            _ => format!("t.{q}"),
        };
        sel.push(item);
    }
    if !bad.is_empty() {
        return Err(plan_err(bad.join("\n  ")));
    }
    sel.extend(flags);
    Ok((sel.join(", "), tz_cols))
}

/// One ora2doris job (everything `main` does): returns the JSON report. Plan errors are
/// `PlanError`s (nothing was read or loaded).
pub fn run(cfg: &Config) -> Result<serde_json::Value, BoxError> {
    let t0 = Instant::now();

    // 1. Client charset. 'db' = the database's own charset, so Oracle sends CHAR/VARCHAR2
    //    bytes exactly as stored (no conversion, no '?' for bytes that are not valid in the
    //    declared charset, e.g. Big5 kept in a US7ASCII database). NCHAR always as UTF-8.
    let probe_env: &'static Env = Box::leak(Box::new(Env::new(Some("AL32UTF8"), Some("AL32UTF8"))?));
    let probe = Conn::connect(probe_env, &cfg.user, &cfg.password, &cfg.connect_string())?;
    let db_charset = probe
        .query_strings("SELECT value FROM nls_database_parameters WHERE parameter = 'NLS_CHARACTERSET'", &[])?
        .first()
        .and_then(|r| r[0].clone())
        .ok_or("cannot read NLS_CHARACTERSET")?;
    let client_cs = if cfg.client_charset.eq_ignore_ascii_case("db") { db_charset.clone() } else { cfg.client_charset.to_uppercase() };
    let passthrough = client_cs == db_charset;
    let nchar_cs = cfg.nchar_charset.to_uppercase();
    // the probe session already has the right charsets in the common AL32UTF8 case: keep it
    let (env, conn): (&'static Env, Conn<'static>) = if client_cs == "AL32UTF8" && nchar_cs == "AL32UTF8" {
        (probe_env, probe)
    } else {
        drop(probe);
        let env: &'static Env = Box::leak(Box::new(Env::new(Some(&client_cs), Some(&nchar_cs))?));
        (env, Conn::connect(env, &cfg.user, &cfg.password, &cfg.connect_string())?)
    };
    say!(cfg, 
        "oracle client {} | server {} | db charset {db_charset} | client charset {client_cs}{}",
        oci::client_version(),
        conn.server_version(),
        if passthrough { " (raw bytes, no conversion)" } else { "" }
    );

    // 2. Select list and work split (ROWID ranges from the extent map, balanced by blocks).
    let table_mode = cfg.sql.is_none();
    let (owner, table) = cfg.owner_table().map(|(o, t)| (o.unwrap_or_default(), t)).unwrap_or_default();
    let (select, tz_cols) =
        if table_mode && cfg.columns.trim() == "*" { compile_select(&conn, cfg, &owner, &table)? } else { (cfg.columns.clone(), Vec::new()) };
    let mut per_worker = vec![vec![(String::new(), String::new())]];
    let mut split = false;
    if table_mode && cfg.split {
        let rows = conn.query_strings(EXTENTS_SQL, &[&owner, &table]).map_err(|e| {
            format!("{e}\n(ROWID splitting reads sys.dba_extents/dba_objects; grant SELECT on them or SELECT_CATALOG_ROLE)")
        })?;
        let ext: Vec<(String, String, i64, i64, i64)> = rows
            .into_iter()
            .map(|r| {
                let g = |i: usize| r[i].clone().unwrap_or_default();
                (g(0), g(1), g(2).parse().unwrap_or(0), g(3).parse().unwrap_or(0), g(4).parse().unwrap_or(0))
            })
            .collect();
        if ext.is_empty() {
            // index-organized table (logical ROWIDs), or no segment yet (empty table)
            say!(cfg, "  no table extents (index-organized or empty table): reading with one worker");
        } else {
            let ranges = group_ranges(&ext, cfg.workers * cfg.chunks_per_worker);
            say!(cfg, "  {} extents -> {} ROWID ranges over {} workers", ext.len(), ranges.len(), cfg.workers);
            per_worker = assign(&ranges, cfg.workers);
            split = true;
        }
    }
    let sql = cfg.build_sql(&select, split, split);

    // 3. Columns: describe once, decide per column how to fetch, write and check it.
    let cols = conn.prepare(&sql)?.describe()?;
    let mut plan = engine::plan_columns(&cols, cfg, &db_charset, &client_cs).map_err(plan_err)?;
    if passthrough && db_charset == "US7ASCII" && cfg.encoding.is_none() {
        say!(cfg, "note: database charset is US7ASCII; bytes >= 0x80 are decoded as UTF-8. If it holds Big5/GBK etc., give --encoding");
    }
    let mut columns_header = None;
    if cfg.output == Output::Doris {
        match &cfg.doris_fe {
            Some(fe) => {
                let (_, db, tbl) = doris::split_load_url(&cfg.doris_url)?;
                let schema = target::fetch(fe, &cfg.doris_user, &cfg.doris_password, &db, &tbl).map_err(|e| plan_err(e.to_string()))?;
                let m = target::check_plan(&mut plan, &schema, cfg.length_check_plan).map_err(plan_err)?;
                for w in &m.warnings {
                    say!(cfg, "warning: {w}");
                }
                columns_header = Some(m.columns.join(","));
            }
            None if cfg.no_schema_check => {
                say!(cfg, "warning: --no-schema-check: the Doris table schema is not checked (columns are loaded by position)")
            }
            None => {
                return Err(plan_err(
                    "give --doris-fe http://FE:8030 so the target schema can be checked before loading \
                     (or --no-schema-check to load without plan and value checks)",
                ))
            }
        }
    }
    let fetch_rows = engine::rows_per_fetch(&plan, cfg);
    for p in plan.iter().filter(|p| !p.hidden) {
        let codec = if matches!(p.kind, engine::Kind::Text) { format!(" -> {}", p.codec.name()) } else { String::new() };
        let check = if matches!(p.check, target::Check::None) { String::new() } else { format!("  check {:?}", p.check) };
        say!(cfg, "  {:<24} {:<28} fetch {:>5} B{codec}{check}", p.name, p.type_name, p.width);
    }
    drop(conn);
    let plan_s = t0.elapsed().as_secs_f64();

    // 4. Workers.
    say!(cfg, "  {fetch_rows} rows per fetch, 3 buffer sets per worker{}", if cfg.atomic && cfg.output == Output::Doris { ", two-phase commit" } else { "" });
    let job = Job { cfg, env, plan: &plan, sql: &sql, rows: fetch_rows, split, columns: columns_header, tz_cols };
    let results: Vec<Result<WorkerStats, String>> = std::thread::scope(|sc| {
        let hs: Vec<_> = per_worker
            .iter()
            .enumerate()
            .filter(|(_, r)| !r.is_empty())
            .map(|(w, r)| {
                let job = &job;
                sc.spawn(move || engine::run_worker(job, w, r).map_err(|e| format!("worker {w}: {e}")))
            })
            .collect();
        hs.into_iter().map(|h| h.join().expect("worker panicked")).collect()
    });

    let mut failed = Vec::new();
    let mut ok = Vec::new();
    for r in results {
        match r {
            Ok(s) => ok.push(s),
            Err(e) => failed.push(e),
        }
    }

    // 5. Two-phase commit: everything becomes visible together, or nothing does.
    let mut committed = None;
    let txns: Vec<i64> = ok.iter().filter_map(|s| s.txn).collect();
    if cfg.atomic && cfg.output == Output::Doris && !txns.is_empty() {
        let t = engine::doris_target(cfg, 0, Vec::new());
        let (_, db, _) = doris::split_load_url(&cfg.doris_url)?;
        let base = doris::split_load_url(&cfg.doris_url)?.0;
        if failed.is_empty() {
            let mut commit_errors = Vec::new();
            for id in &txns {
                if let Err(e) = doris::txn_2pc(&t, &base, &db, doris::Txn::Id(*id), "commit") {
                    commit_errors.push(e.to_string());
                }
            }
            committed = Some(commit_errors.is_empty());
            failed.extend(commit_errors);
            if committed == Some(true) {
                let labels: Vec<String> = ok.iter().filter(|s| s.txn.is_some()).map(|s| format!("{}_{}", cfg.label, s.worker)).collect();
                match &cfg.doris_fe {
                    Some(fe) => {
                        if let Err(e) = doris::wait_visible(fe, &cfg.doris_user, &cfg.doris_password, &db, &labels, std::time::Duration::from_secs(120)) {
                            failed.push(e.to_string());
                        }
                    }
                    None => say!(cfg, "warning: no --doris-fe, not waiting for the committed data to become visible"),
                }
            }
        } else {
            for id in &txns {
                if let Err(e) = doris::txn_2pc(&t, &base, &db, doris::Txn::Id(*id), "abort") {
                    say!(cfg, "warning: {e}");
                }
            }
            committed = Some(false);
            say!(cfg, "aborted {} precommitted load(s): nothing from this run is visible in Doris", txns.len());
        }
    }
    let total = t0.elapsed().as_secs_f64();

    let sum = |f: fn(&WorkerStats) -> f64| ok.iter().map(f).sum::<f64>();
    let rows: u64 = ok.iter().map(|s| s.rows).sum();
    let bytes: u64 = ok.iter().map(|s| s.bytes).sum();
    let invalid: u64 = ok.iter().map(|s| s.invalid).sum();
    let report = serde_json::json!({
        "impl": "ora2doris",
        "oracle_client": oci::client_version(),
        "workers": cfg.workers,
        "array_size": fetch_rows,
        "rows_read": rows,
        "rows_loaded": if committed == Some(false) { 0 } else { ok.iter().map(|s| s.loaded).sum::<u64>() },
        "committed": committed,
        "csv_bytes": bytes,
        "invalid_text": invalid,
        "skipped_workers": ok.iter().filter(|s| s.skipped).count(),
        "plan_s": plan_s,
        "connect_s": sum(|s| s.connect_s),
        "oracle_read_s": sum(|s| s.fetch_s),
        "transform_s": sum(|s| s.format_s),
        "stream_load_s": sum(|s| s.tail_s),
        "total_s": total,
        "rows_per_s": rows as f64 / total,
        "mb_per_s": bytes as f64 / total / 1e6,
        "failed": failed,
    });
    if invalid > 0 {
        say!(cfg, "warning: {invalid} undecodable byte sequences were replaced by U+FFFD (--on-invalid error to fail instead)");
    }
    if !failed.is_empty() {
        return Err(Box::new(Failed { report, msg: format!("{} worker(s) failed:\n  {}", failed.len(), failed.join("\n  ")) }));
    }
    Ok(report)
}
