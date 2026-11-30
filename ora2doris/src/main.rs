use std::time::Instant;

use ora2doris::config::{Config, EXTENTS_SQL, assign, group_ranges};
use ora2doris::doris::BoxError;
use ora2doris::engine::{self, Job, WorkerStats};
use ora2doris::oci::{self, Conn, Env};

fn main() {
    let cfg = match Config::from_args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}\n\n{}", ora2doris::config::USAGE);
            std::process::exit(2);
        }
    };
    if let Err(e) = run(&cfg) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run(cfg: &Config) -> Result<(), BoxError> {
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
    eprintln!("oracle client {} | server {} | db charset {db_charset} | client charset {client_cs}{}",
        oci::client_version(), conn.server_version(), if passthrough { " (raw bytes, no conversion)" } else { "" });

    // 2. Columns: describe once, decide per column how to fetch and write it.
    let sql = cfg.base_sql();
    let cols = conn.prepare(&sql)?.describe()?;
    let plan = engine::plan_columns(&cols, cfg, &db_charset, &client_cs)?;
    if passthrough && db_charset == "US7ASCII" && cfg.encoding.is_none() {
        eprintln!("note: database charset is US7ASCII; bytes >= 0x80 are decoded as UTF-8. If it holds Big5/GBK etc., give --encoding");
    }
    let fetch_rows = engine::rows_per_fetch(&plan, cfg);
    for p in &plan {
        let codec = if matches!(p.kind, engine::Kind::Text) { format!(" -> {}", p.codec.name()) } else { String::new() };
        eprintln!("  {:<24} {:<28} fetch {:>5} B{codec}", p.name, p.type_name, p.width);
    }

    // 3. Work split: ROWID ranges from the extent map, round-robin over workers.
    let per_worker = match cfg.owner_table() {
        Some((owner, table)) if cfg.sql.is_none() => {
            let owner = owner.unwrap_or_default();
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
                return Err(format!("no extents found for {}", cfg.table.as_deref().unwrap_or("")).into());
            }
            let ranges = group_ranges(&ext, cfg.workers * cfg.chunks_per_worker);
            eprintln!("  {} extents -> {} ROWID ranges over {} workers", ext.len(), ranges.len(), cfg.workers);
            assign(&ranges, cfg.workers)
        }
        _ => vec![vec![(String::new(), String::new())]],
    };
    drop(conn);
    let plan_s = t0.elapsed().as_secs_f64();

    // 4. Workers.
    eprintln!("  {fetch_rows} rows per fetch, 3 buffer sets per worker");
    let job = Job { cfg, env, plan: &plan, sql: &sql, rows: fetch_rows };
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
    let total = t0.elapsed().as_secs_f64();

    let mut failed = Vec::new();
    let mut ok = Vec::new();
    for r in results {
        match r {
            Ok(s) => ok.push(s),
            Err(e) => failed.push(e),
        }
    }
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
        "rows_loaded": ok.iter().map(|s| s.loaded).sum::<u64>(),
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
    println!("{report}");
    if invalid > 0 {
        eprintln!("warning: {invalid} undecodable byte sequences were replaced by U+FFFD (--on-invalid error to fail instead)");
    }
    if !failed.is_empty() {
        return Err(format!("{} worker(s) failed; rerun with the same --label to load only those", failed.len()).into());
    }
    Ok(())
}
