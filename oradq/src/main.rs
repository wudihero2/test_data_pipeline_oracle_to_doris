//! oradq: Oracle vs Doris data-quality comparison by primary key. See cli::USAGE.
mod cli;
mod compare;
mod db;
mod normalize;
mod report;
mod sample;
mod schema;
mod sqlgen;

use std::time::Instant;

use cli::{OraHash, Opts};
use db::{BoxError, Doris, Oracle};
use schema::{Canon, DorisCol};
use sqlgen::{Ctx, Grid, KeyMode, TextConv};

/// UTC "YYYY-MM-DD HH:MM:SS"
fn now_utc() -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let (days, rem) = (t.div_euclid(86400), t.rem_euclid(86400));
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", rem / 3600, rem / 60 % 60, rem % 60)
}

/// ora2doris --encoding name -> the Oracle charset with the same bytes
fn oracle_cs_for_encoding(enc: &str) -> Option<String> {
    if ora2doris::convert::oracle_charset(enc).is_some() {
        return Some(enc.to_ascii_uppercase()); // already an Oracle name
    }
    Some(match enc.to_ascii_lowercase().as_str() {
        "cesu-8" | "cesu8" => "UTF8",
        "iso-8859-1" | "iso8859-1" | "latin1" | "latin-1" | "l1" => "WE8ISO8859P1",
        "euc-jp" => "JA16EUC",
        "iso-8859-15" => "WE8ISO8859P15",
        "windows-1251" => "CL8MSWIN1251",
        "big5" | "cp950" | "ms950" | "windows-950" => "ZHT16MSWIN950",
        "big5-hkscs" => "ZHT16HKSCS",
        "gbk" | "cp936" => "ZHS16GBK",
        "gb18030" => "ZHS32GB18030",
        "shift_jis" | "sjis" => "JA16SJIS",
        "euc-kr" => "KO16MSWIN949",
        "windows-1252" | "cp1252" => "WE8MSWIN1252",
        "utf-8" | "utf8" => "AL32UTF8",
        _ => return None,
    }
    .to_string())
}

/// Integer-valued Doris key: segments can be ranges of the key itself.
fn integer_key(c: Canon) -> bool {
    matches!(c, Canon::Int | Canon::Decimal { s: 0, .. })
}

fn ceil_div(a: i128, b: i128) -> i128 {
    (a + b - 1) / b
}

/// smallest fanout^m >= x
fn pow_at_least(f: i128, x: i128) -> i128 {
    let mut w = 1i128;
    while w < x {
        w *= f;
    }
    w
}

struct Failed {
    code: i32,
    msg: String,
}

fn main() {
    let opts = match Opts::parse(std::env::args_os().skip(1)) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {e}\n\n{}", cli::USAGE);
            std::process::exit(2);
        }
    };
    match run(&opts) {
        Ok(code) => std::process::exit(code),
        Err(f) => {
            eprintln!("error: {}", f.msg);
            std::process::exit(f.code);
        }
    }
}

fn fail(e: impl std::fmt::Display) -> Failed {
    Failed { code: 3, msg: e.to_string() }
}

fn run(opts: &Opts) -> Result<i32, Failed> {
    let t0 = Instant::now();
    let started = now_utc();
    let (_, ora_name) = db::split_oracle(&opts.table);
    let run_id = opts.run_id.clone().unwrap_or_else(|| format!("{}_{}", ora_name, started.replace(['-', ' ', ':'], "")));

    // ora2doris settings for the row fetch: decoding exactly like the load
    let mut args: Vec<String> = vec![
        "--dsn".into(),
        opts.dsn.clone(),
        "--user".into(),
        opts.user.clone(),
        "--password".into(),
        opts.password.clone(),
        "--table".into(),
        opts.table.clone(),
        "--output".into(),
        "csv:/dev/null".into(),
        "--on-delimiter".into(),
        "quote".into(),
        "--workers".into(),
        "1".into(),
    ];
    args.extend(opts.ora2doris_args.iter().cloned());
    let ora_cfg = ora2doris::config::Config::parse(args).map_err(|e| Failed { code: 2, msg: e })?;

    let say = |m: &str| {
        if !opts.quiet {
            eprintln!("{m}");
        }
    };
    let mut ora = Oracle::open(&ora_cfg.connect_string(), &opts.user, &opts.password, None).map_err(fail)?;
    // text stored in another charset than the database's: sessions use the database charset
    // as client charset, so key binds (UTF-8 bytes for CONVERT) reach Oracle unconverted
    let src = opts.oracle_text_charset.clone().or_else(|| opts.ora_encoding().and_then(oracle_cs_for_encoding));
    if src.is_some_and(|cs| cs != ora.db_charset.to_ascii_uppercase()) {
        let db_cs = ora.db_charset.clone();
        drop(ora);
        ora = Oracle::open(&ora_cfg.connect_string(), &opts.user, &opts.password, Some(&db_cs)).map_err(fail)?;
    }
    let doris = Doris::open(&opts.doris_host, opts.doris_port, &opts.doris_user, &opts.doris_password).map_err(fail)?;
    say(&format!(
        "oracle {} | db charset {} | nchar {} | max string {}",
        ora.server_version, ora.db_charset, ora.nchar_charset, ora.max_string
    ));

    let result = compare_tables(opts, &ora, &doris, ora_cfg, &run_id, &say);
    let finished = now_utc();
    let elapsed = t0.elapsed().as_secs_f64();
    let params = serde_json::json!({
        "segments": opts.segments, "fanout": opts.fanout, "fetch_rows": opts.fetch_rows,
        "max_fetch_rows": opts.max_fetch_rows, "recheck_delay": opts.recheck_delay,
        "float_scale": opts.float_scale, "oracle_where": opts.oracle_where, "doris_where": opts.doris_where,
        "workers": opts.workers,
    })
    .to_string();

    match result {
        Ok((out, info)) => {
            let diff = !out.diffs.is_empty() || out.undrilled_segments > 0;
            let status = if diff { "DIFF" } else { "OK" };
            let r = report::Run {
                run_id: &run_id,
                oracle_table: &opts.table,
                doris_table: &opts.doris_table,
                started: &started,
                finished: &finished,
                status,
                key: info.key_cols.join(","),
                key_mode: info.key_mode,
                columns: info.columns,
                skipped: info.skipped,
                notes: info.notes,
                elapsed_s: elapsed,
                message: String::new(),
                params,
            };
            report::print(&r, &out, &info.key_cols, opts.max_diff_detail);
            if let Some(db) = &opts.result_db {
                if opts.create_result_tables {
                    report::create_tables(&doris, db, opts.result_replication).map_err(fail)?;
                }
                report::write(&doris, db, &r, &out, &info.key_cols, opts.max_diff_detail)
                    .map_err(|e| fail(format!("writing results to {db}: {e}")))?;
                say(&format!("results written to {db}.dq_run / {db}.dq_diff (run_id {run_id})"));
            }
            Ok(if diff { 1 } else { 0 })
        }
        Err(e) => {
            let msg = e.to_string();
            if let Some(db) = &opts.result_db {
                let r = report::Run {
                    run_id: &run_id,
                    oracle_table: &opts.table,
                    doris_table: &opts.doris_table,
                    started: &started,
                    finished: &finished,
                    status: "ERROR",
                    key: String::new(),
                    key_mode: "",
                    columns: 0,
                    skipped: Vec::new(),
                    notes: Vec::new(),
                    elapsed_s: elapsed,
                    message: msg.chars().take(4000).collect(),
                    params,
                };
                let _ = opts.create_result_tables.then(|| report::create_tables(&doris, db, opts.result_replication));
                if let Err(we) = report::write(&doris, db, &r, &compare::Outcome::default(), &[], 0) {
                    eprintln!("warning: could not record the failure in {db}.dq_run: {we}");
                }
            }
            Err(fail(msg))
        }
    }
}

struct Info {
    key_cols: Vec<String>,
    key_mode: &'static str,
    columns: usize,
    skipped: Vec<String>,
    notes: Vec<String>,
}

fn compare_tables(
    opts: &Opts,
    ora: &Oracle,
    doris: &Doris,
    ora_cfg: ora2doris::config::Config,
    _run_id: &str,
    say: &dyn Fn(&str),
) -> Result<(compare::Outcome, Info), BoxError> {
    // 1. both definitions
    let (owner, table) = db::split_oracle(&opts.table);
    let ocols: Vec<schema::OraCol> = ora.query(schema::ORA_COLUMNS_SQL, &[&owner, &table])?.iter().map(|r| schema::ora_col(r)).collect();
    if ocols.is_empty() {
        return Err(format!("Oracle table {} not found (or no privilege on it)", opts.table).into());
    }
    let pk: Vec<String> = if opts.pk.is_empty() {
        let r = ora.query(schema::ORA_PK_SQL, &[&owner, &table])?;
        r.into_iter().filter_map(|x| x[0].clone()).collect()
    } else {
        opts.pk.clone()
    };
    if pk.is_empty() {
        return Err(format!("{} has no primary key; give --pk COL[,COL..]", opts.table).into());
    }
    let (ddb, dtable) = db::split_doris(&opts.doris_table);
    let dcols: Vec<DorisCol> = doris
        .query(&format!(
            "SELECT column_name, data_type, column_type FROM information_schema.columns WHERE table_schema = {} AND table_name = {} ORDER BY ordinal_position",
            sqlgen::lit(&ddb),
            sqlgen::lit(&dtable)
        ))?
        .into_iter()
        .map(|r| DorisCol { name: r[0].clone().unwrap_or_default(), data_type: r[1].clone().unwrap_or_default(), column_type: r[2].clone().unwrap_or_default() })
        .collect();
    if dcols.is_empty() {
        return Err(format!("Doris table {} not found", opts.doris_table).into());
    }
    let paired = schema::pair(&ocols, &dcols, &pk, &opts.columns, &opts.exclude)?;
    let mut skipped: Vec<String> = paired.skipped.iter().map(|(c, why)| format!("{c} ({why})")).collect();
    skipped.extend(paired.only_oracle.iter().map(|c| format!("{c} (not in Doris)")));
    skipped.extend(paired.only_doris.iter().map(|c| format!("{c} (only in Doris)")));

    // 2. how Oracle computes the same text and hashes
    let hash = match opts.oracle_hash {
        OraHash::Auto if ora.major >= 12 => OraHash::StandardHash,
        OraHash::Auto => OraHash::Toolkit,
        h => h,
    };
    let limit = match hash {
        OraHash::StandardHash => ora.max_string,
        _ if ora.max_string > 4000 => 32767,
        _ => 2000, // UTL_RAW.CAST_TO_RAW in SQL: RAW(2000)
    };
    let db_cs = ora.db_charset.to_ascii_uppercase();
    let src_cs = opts.oracle_text_charset.clone().or_else(|| opts.ora_encoding().and_then(oracle_cs_for_encoding));
    let db_unicode = db_cs == "AL32UTF8" || db_cs == "UTF8";
    let text = match src_cs {
        Some(cs) if cs != db_cs => TextConv::From(cs),
        _ if db_unicode => TextConv::AsIs,
        _ => TextConv::Convert,
    };
    let key_pairs: Vec<&schema::Pair> = paired.pairs.iter().filter(|p| p.is_pk).collect();
    let key = if key_pairs.len() == 1 && integer_key(key_pairs[0].canon) { KeyMode::Range } else { KeyMode::Hash };
    let key_cols: Vec<String> = key_pairs.iter().map(|p| p.ora.name.clone()).collect();
    let ctx = Ctx {
        ora_table: opts.table.clone(),
        doris_table: format!("`{ddb}`.`{dtable}`"),
        hash,
        text: text.clone(),
        db_unicode,
        limit,
        float_scale: opts.float_scale,
        tz_utc: opts.tz_utc(),
        key: key.clone(),
        ora_where: opts.oracle_where.clone(),
        doris_where: opts.doris_where.clone(),
        oracle_parallel: opts.oracle_parallel,
    };
    let columns = paired.pairs.len();
    let pairs_copy = paired.pairs.clone();
    let ctx_copy = ctx.clone();
    let mut plan = sqlgen::build(ctx, paired.pairs, &db_cs);
    let mut notes: Vec<String> = plan.notes.iter().map(|(c, n)| format!("{c}: {n}")).collect();
    if let TextConv::From(cs) = &text {
        notes.push(format!("Oracle text is read as {cs} (database charset {db_cs})"));
    }
    say(&format!(
        "key {} ({:?} segments) | {} columns in {} hash group(s) | Oracle hash {:?}, text {:?}, limit {} bytes",
        key_cols.join(","),
        key,
        columns,
        plan.groups,
        hash,
        text,
        limit
    ));

    if opts.sample > 0 {
        let mut eng = compare::Engine { plan: &plan, ora, doris, opts, rowids: Vec::new(), ora_cfg, out: compare::Outcome::default() };
        sample::run(&mut eng, opts.sample, opts.sample_from, opts.sample_block, opts.seed)?;
        let info = Info { key_cols, key_mode: "sample", columns, skipped, notes };
        return Ok((eng.out, info));
    }

    // 3. the grid
    let f = opts.fanout as i128;
    // hash keys: small buckets (~1000 rows), so the differing ones are few rows to key scan
    // without another level (each level is a full scan); the table statistics, no count
    let segments = match (opts.segments, &key) {
        (0, KeyMode::Hash) => {
            let est = ora
                .query(
                    "SELECT TO_CHAR(num_rows) FROM all_tables WHERE owner = NVL(:1, SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')) AND table_name = :2",
                    &[&owner, &table],
                )
                .ok()
                .and_then(|r| r.first().and_then(|x| x[0].as_deref()).and_then(|v| v.trim().parse::<i128>().ok()))
                .unwrap_or(0);
            (est / 1000).clamp(4096, 1 << 20)
        }
        (0, _) => 4096,
        (n, _) => n as i128,
    };
    let grid = match key {
        KeyMode::Hash => Grid { lo: 0, w: pow_at_least(f, ceil_div(1i128 << 32, segments)) },
        KeyMode::Range => {
            let (or, dr) = (ora.query(&plan.ora_minmax(), &[])?, doris.query(&plan.doris_minmax())?);
            let vals: Vec<i128> = [&or[0][0], &or[0][1], &dr[0][0], &dr[0][1]].iter().filter_map(|v| v.as_deref().and_then(|s| s.parse::<i128>().ok())).collect();
            match (vals.iter().min(), vals.iter().max()) {
                (Some(&lo), Some(&hi)) => Grid { lo, w: pow_at_least(f, ceil_div(hi - lo + 1, segments)) },
                _ => Grid { lo: 0, w: 1 }, // both empty
            }
        }
    };
    if opts.explain {
        println!("-- Oracle, level 0\n{};\n", plan.ora_agg(&grid, None, None));
        println!("-- Doris, level 0\n{};\n", plan.doris_agg(&grid, None));
        let ids = [0i128];
        println!("-- Oracle row fetch filter for segment 0 (ora2doris --where)\n{}\n", plan.ora_rows_filter(&grid, &ids));
        println!("-- Doris row fetch for segment 0\n{};", plan.doris_rows(&plan.doris_rows_filter(&grid, &ids)));
        if key == KeyMode::Hash {
            let ids: Vec<i128> = (0..20).collect();
            println!("\n-- Oracle key scan of 20 differing segments (key + row checksum)\n{};", plan.ora_key_scan(&grid, &ids, None));
            println!("\n-- Doris key scan\n{};", plan.doris_key_scan(&grid, &ids));
        }
        std::process::exit(0);
    }

    // 4. ROWID ranges for parallel Oracle full scans
    let mut rowids = Vec::new();
    if opts.workers > 1 {
        match ora.query(ora2doris::config::EXTENTS_SQL, &[&owner, &table]) {
            Ok(rows) if !rows.is_empty() => {
                let ext: Vec<(String, String, i64, i64, i64)> = rows
                    .into_iter()
                    .map(|r| {
                        let g = |i: usize| r[i].clone().unwrap_or_default();
                        (g(0), g(1), g(2).parse().unwrap_or(0), g(3).parse().unwrap_or(0), g(4).parse().unwrap_or(0))
                    })
                    .collect();
                rowids = ora2doris::config::group_ranges(&ext, opts.workers * 4).into_iter().map(|(a, b, _)| (a, b)).collect();
            }
            Ok(_) => {}
            Err(e) => say(&format!(
                "note: no ROWID ranges ({}); Oracle full scans use one session (grant SELECT on sys.dba_extents/dba_objects)",
                e.to_string().lines().next().unwrap_or("")
            )),
        }
    }
    say(&format!("grid: {} segments of {} keys, {} Oracle scan part(s)", "~", grid.w, rowids.len().max(1)));

    let mut eng = compare::Engine { plan: &plan, ora, doris, opts, rowids: rowids.clone(), ora_cfg: ora_cfg.clone(), out: compare::Outcome::default() };
    let mut res = eng.run(grid.clone());
    let mut out = std::mem::take(&mut eng.out);
    drop(eng);
    if let Err(e) = &res {
        // ORA-12703: bytes that are not valid in the charset Oracle converts from (e.g. a
        // broken Big5 pair): no conversion in SQL then; such rows fall to the row compare
        if e.to_string().contains("ORA-12703") && ctx_copy.text != TextConv::AsIs {
            say("note: Oracle cannot convert some text to UTF-8 (ORA-12703); hashing the stored bytes instead");
            notes.push("Oracle could not convert some text (ORA-12703): non-ASCII text is compared row by row".into());
            let mut c2 = ctx_copy.clone();
            c2.text = TextConv::AsIs;
            plan = sqlgen::build(c2, pairs_copy, &db_cs);
            let mut eng = compare::Engine { plan: &plan, ora, doris, opts, rowids, ora_cfg, out: compare::Outcome::default() };
            res = eng.run(grid);
            out = std::mem::take(&mut eng.out);
        }
    }
    res?;
    let info = Info {
        key_cols,
        key_mode: if key == KeyMode::Range { "range" } else { "hash" },
        columns,
        skipped,
        notes,
    };
    Ok((out, info))
}
