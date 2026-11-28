//! Oracle -> Doris stream load benchmark (rust-oracledb pure-Rust thin driver, rows / Arrow).
//!
//! Mirrors bench/python/bench.py stage for stage:
//!   oracle_read : execute + fetch arraysize rows + decode into typed values / Arrow arrays
//!   transform   : values / Arrow batches -> CSV bytes
//!   compress    : gzip level 1 (system zlib, same library Python's gzip uses)
//!   stream_load : HTTP PUT to Doris BE until it returns Success
//!
//! With WORKERS > 1 the id range is split evenly; each thread has its own Oracle connection,
//! HTTP client and stream loads. Stage times are summed over threads, total_s is wall clock.
use std::env;
use std::fmt::Write as _;
use std::io::Write as _;
use std::time::Instant;

use arrow_csv::WriterBuilder;
use arrow_csv::writer::QuoteStyle;
use flate2::Compression;
use flate2::write::GzEncoder;
use oracledb::{BindParameters, Connection, OracleTimestamp, ToDbValue};

mod fast;

const QUERY: &str = "SELECT * FROM bench_wide WHERE id BETWEEN :lo AND :hi";
const SEP: char = '\x01';
const NULL: &str = "\\N";

pub(crate) type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone, Copy)]
enum Kind {
    Int,
    Float,
    Str,
    Ts,
}

enum Val {
    Null,
    I(i64),
    F(f64),
    S(String),
    T(OracleTimestamp),
}

pub(crate) struct Settings {
    oracle_user: String,
    oracle_password: String,
    oracle_dsn: String,
    load_url: String,
    array_size: u32,
    load_batch_rows: usize,
    gzip_level: u32,
}

#[derive(Default)]
pub(crate) struct Timer {
    connect: f64,
    read: f64,
    transform: f64,
    compress: f64,
    load: f64,
    rows_read: usize,
    rows_loaded: u64,
    loads: usize,
    csv_bytes: usize,
    gz_bytes: usize,
}

pub(crate) fn env_or(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.to_string())
}

// Same text as Python's str(datetime): fraction only when non-zero, microsecond precision.
fn write_ts(buf: &mut String, t: &OracleTimestamp) {
    let _ = write!(
        buf,
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        t.year(),
        t.month(),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    );
    let micros = t.nanoseconds() / 1000;
    if micros > 0 {
        let _ = write!(buf, ".{:06}", micros);
    }
}

fn stream_load(
    client: &reqwest::blocking::Client,
    url: &str,
    body: Vec<u8>,
    label: String,
) -> Result<u64, BoxError> {
    let resp: serde_json::Value = client
        .put(url)
        .basic_auth("root", Some(""))
        .header("label", label)
        .header("format", "csv")
        .header("compress_type", "gz")
        .header("column_separator", "\\x01")
        .header("line_delimiter", "\\n")
        .body(body)
        .send()?
        .json()?;
    if resp["Status"] != "Success" {
        return Err(format!("stream load failed: {resp}").into());
    }
    Ok(resp["NumberLoadedRows"].as_u64().unwrap_or(0))
}

fn compress_and_load(
    t: &mut Timer,
    s: &Settings,
    client: &reqwest::blocking::Client,
    csv: Vec<u8>,
    run_id: &str,
) -> Result<(), BoxError> {
    let t0 = Instant::now();
    let mut enc = GzEncoder::new(Vec::with_capacity(csv.len() / 4), Compression::new(s.gzip_level));
    enc.write_all(&csv)?;
    let gz = enc.finish()?;
    let t1 = Instant::now();
    t.csv_bytes += csv.len();
    t.gz_bytes += gz.len();
    t.rows_loaded += stream_load(client, &s.load_url, gz, format!("{run_id}_{}", t.loads))?;
    t.compress += (t1 - t0).as_secs_f64();
    t.load += t1.elapsed().as_secs_f64();
    t.loads += 1;
    Ok(())
}

fn run_rows(
    conn: &Connection,
    s: &Settings,
    t: &mut Timer,
    client: &reqwest::blocking::Client,
    run_id: &str,
    (lo, hi): (i64, i64),
) -> Result<(), BoxError> {
    let t0 = Instant::now();
    let stmt = conn
        .statement(QUERY)?
        .prefetch_rows(s.array_size)
        .fetch_array_size(s.array_size)
        .build()?;
    let mut rows = stmt.query(&[&lo, &hi])?;
    let kinds: Vec<Kind> = rows
        .columns()
        .iter()
        .map(|c| {
            let ty = c.data_type();
            if ty.starts_with("NUMBER") {
                if c.scale() > 0 { Kind::Float } else { Kind::Int }
            } else if ty.starts_with("DATE") || ty.starts_with("TIMESTAMP") {
                Kind::Ts
            } else {
                Kind::Str
            }
        })
        .collect();
    t.read += t0.elapsed().as_secs_f64();

    let mut pending = String::new();
    let mut pending_rows = 0usize;
    let mut batch: Vec<Vec<Val>> = Vec::with_capacity(s.array_size as usize);
    loop {
        // fetch + decode one arraysize batch (same unit as Python fetchmany)
        let t0 = Instant::now();
        batch.clear();
        while batch.len() < s.array_size as usize {
            let Some(row) = rows.next() else { break };
            let mut row = row?;
            let mut vals = Vec::with_capacity(kinds.len());
            for (i, k) in kinds.iter().enumerate() {
                let v = match k {
                    Kind::Int => row.get::<Option<i64>>(i)?.map_or(Val::Null, Val::I),
                    Kind::Float => row.get::<Option<f64>>(i)?.map_or(Val::Null, Val::F),
                    Kind::Str => row.take::<Option<String>>(i)?.map_or(Val::Null, Val::S),
                    Kind::Ts => row.get::<Option<OracleTimestamp>>(i)?.map_or(Val::Null, Val::T),
                };
                vals.push(v);
            }
            batch.push(vals);
        }
        t.read += t0.elapsed().as_secs_f64();
        if batch.is_empty() {
            break;
        }
        t.rows_read += batch.len();

        let t1 = Instant::now();
        for vals in &batch {
            for (i, v) in vals.iter().enumerate() {
                if i > 0 {
                    pending.push(SEP);
                }
                match v {
                    Val::Null => pending.push_str(NULL),
                    Val::I(n) => {
                        let _ = write!(pending, "{n}");
                    }
                    Val::F(f) => {
                        let _ = write!(pending, "{f}");
                    }
                    Val::S(s) => pending.push_str(s),
                    Val::T(ts) => write_ts(&mut pending, ts),
                }
            }
            pending.push('\n');
        }
        pending_rows += batch.len();
        t.transform += t1.elapsed().as_secs_f64();

        if pending_rows >= s.load_batch_rows {
            compress_and_load(t, s, client, std::mem::take(&mut pending).into_bytes(), run_id)?;
            pending_rows = 0;
        }
    }
    if pending_rows > 0 {
        compress_and_load(t, s, client, pending.into_bytes(), run_id)?;
    }
    Ok(())
}

fn run_arrow(
    conn: &Connection,
    s: &Settings,
    t: &mut Timer,
    client: &reqwest::blocking::Client,
    run_id: &str,
    (lo, hi): (i64, i64),
) -> Result<(), BoxError> {
    let t0 = Instant::now();
    let stmt = conn
        .statement(QUERY)?
        .prefetch_rows(s.array_size)
        .fetch_array_size(s.array_size)
        .arrow_batch_size(s.array_size as usize)
        .build()?;
    let row: [&dyn ToDbValue; 2] = [&lo, &hi];
    let rows: [&[&dyn ToDbValue]; 1] = [&row];
    let mut batches = stmt.query_arrow_batches(BindParameters::from(&rows[..]))?;
    t.read += t0.elapsed().as_secs_f64();

    let mut pending: Vec<u8> = Vec::new();
    let mut pending_rows = 0usize;
    loop {
        let t0 = Instant::now();
        let next = batches.next().transpose()?;
        t.read += t0.elapsed().as_secs_f64();
        let Some(batch) = next else { break };
        t.rows_read += batch.num_rows();

        let t1 = Instant::now();
        let mut writer = WriterBuilder::new()
            .with_header(false)
            .with_delimiter(SEP as u8)
            .with_quote_style(QuoteStyle::Never)
            .with_null(NULL.to_string())
            .with_timestamp_format("%Y-%m-%d %H:%M:%S%.6f".to_string())
            .build(&mut pending);
        writer.write(&batch)?;
        drop(writer);
        pending_rows += batch.num_rows();
        t.transform += t1.elapsed().as_secs_f64();

        if pending_rows >= s.load_batch_rows {
            compress_and_load(t, s, client, std::mem::take(&mut pending), run_id)?;
            pending_rows = 0;
        }
    }
    if pending_rows > 0 {
        compress_and_load(t, s, client, pending, run_id)?;
    }
    Ok(())
}

pub(crate) fn connect(s: &Settings) -> Result<Connection, BoxError> {
    let config = oracledb::Config::default()
        .set_credentials(&s.oracle_user, &s.oracle_password)
        .set_connect_string(&s.oracle_dsn)?;
    Ok(oracledb::connect(config)?)
}

fn worker(s: &Settings, arrow: bool, run_id: &str, range: (i64, i64)) -> Result<Timer, BoxError> {
    let mut t = Timer::default();
    let t0 = Instant::now();
    let conn = connect(s)?;
    t.connect = t0.elapsed().as_secs_f64();
    let client = reqwest::blocking::Client::builder().timeout(None).build()?;
    if arrow {
        run_arrow(&conn, s, &mut t, &client, run_id, range)?;
    } else {
        run_rows(&conn, s, &mut t, &client, run_id, range)?;
    }
    Ok(t)
}

fn main() -> Result<(), BoxError> {
    let arrow = env::args().any(|a| a == "--arrow");
    let fast_mode = env::args().any(|a| a == "--fast");
    let workers: i64 = env_or("WORKERS", "1").parse()?;
    let settings = Settings {
        oracle_user: env_or("ORACLE_USER", "app"),
        oracle_password: env_or("ORACLE_PASSWORD", "app"),
        oracle_dsn: if fast_mode {
            // 2 MB SDU: fewer, larger packets (the server negotiates down if it allows less)
            env_or("ORACLE_DSN_FAST", &format!("oracle:1521/FREEPDB1?sdu={}", env_or("SDU", "2097152")))
        } else {
            env_or("ORACLE_DSN", "oracle:1521/FREEPDB1")
        },
        load_url: env_or("DORIS_LOAD_URL", "http://doris-be:8040/api/bench/bench_wide/_stream_load"),
        array_size: env_or("ARRAY_SIZE", "10000").parse()?,
        load_batch_rows: env_or("LOAD_BATCH_ROWS", "100000").parse()?,
        gzip_level: env_or("GZIP_LEVEL", "1").parse()?,
    };

    let t_start = Instant::now();
    if fast_mode {
        return run_fast(&settings, workers as usize, t_start);
    }
    let (min_id, max_id) = {
        let conn = connect(&settings)?;
        let row = conn.query_row("SELECT MIN(id), MAX(id) FROM bench_wide", &[])?;
        (row.get::<i64>(0)?, row.get::<i64>(1)?)
    };
    let chunk = (max_id - min_id + workers) / workers;
    let ranges: Vec<(i64, i64)> = (0..workers)
        .map(|i| (min_id + i * chunk, (min_id + (i + 1) * chunk - 1).min(max_id)))
        .collect();

    let impl_name = if arrow { "rust-thin-arrow" } else { "rust-thin" };
    let run_id = format!("{impl_name}_{}", std::process::id() as u128 ^ t_start.elapsed().as_nanos());
    let timers: Vec<Timer> = std::thread::scope(|scope| {
        let handles: Vec<_> = ranges
            .iter()
            .map(|&r| {
                let (s, id) = (&settings, format!("{run_id}_w{}", r.0));
                scope.spawn(move || worker(s, arrow, &id, r))
            })
            .collect();
        handles.into_iter().map(|h| h.join().expect("worker panicked")).collect::<Result<_, _>>()
    })?;
    let total_s = t_start.elapsed().as_secs_f64();

    print_result(impl_name, if arrow { "oracledb crate 26.0.0-beta.6, arrow-csv 60.1" } else { "oracledb crate 26.0.0-beta.6" }, workers, &settings, &timers, total_s);
    Ok(())
}

fn print_result(impl_name: &str, driver: &str, workers: i64, settings: &Settings, timers: &[Timer], total_s: f64) {
    let sum = |f: fn(&Timer) -> f64| timers.iter().map(f).sum::<f64>();
    let sumu = |f: fn(&Timer) -> usize| timers.iter().map(f).sum::<usize>();
    let r3 = |x: f64| (x * 1000.0).round() / 1000.0;
    let r1 = |b: usize| (b as f64 / 1e5).round() / 10.0;
    println!(
        "{}",
        serde_json::json!({
            "impl": impl_name,
            "driver": driver,
            "workers": workers,
            "array_size": settings.array_size,
            "load_batch_rows": settings.load_batch_rows,
            "gzip_level": settings.gzip_level,
            "rows_read": sumu(|t| t.rows_read),
            "rows_loaded": timers.iter().map(|t| t.rows_loaded).sum::<u64>(),
            "stream_loads": sumu(|t| t.loads),
            "csv_mb": r1(sumu(|t| t.csv_bytes)),
            "gz_mb": r1(sumu(|t| t.gz_bytes)),
            "connect_s": r3(sum(|t| t.connect)),
            "oracle_read_s": r3(sum(|t| t.read)),
            "transform_s": r3(sum(|t| t.transform)),
            "compress_s": r3(sum(|t| t.compress)),
            "stream_load_s": r3(sum(|t| t.load)),
            "total_s": r3(total_s),
        })
    );
}

fn run_fast(settings: &Settings, workers: usize, t_start: Instant) -> Result<(), BoxError> {
    let per: usize = env_or("CHUNKS_PER_WORKER", "4").parse()?;
    let mut ranges = fast::rowid_ranges(settings, workers * per)?;
    ranges.reverse(); // workers pop from the end; keep scan order roughly ascending
    let queue = std::sync::Mutex::new(ranges);
    let run_id = format!("rust-fast_{}", std::process::id() as u128 ^ t_start.elapsed().as_nanos());
    let timers: Vec<Timer> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|w| {
                let (s, q, label) = (settings, &queue, format!("{run_id}_w{w}"));
                scope.spawn(move || fast::worker(s, q, &label))
            })
            .collect();
        handles.into_iter().map(|h| h.join().expect("worker panicked")).collect::<Result<_, _>>()
    })?;
    let total_s = t_start.elapsed().as_secs_f64();
    let comp = env_or("COMPRESS", "none");
    let impl_name = if comp == "none" { "rust-fast".to_string() } else { format!("rust-fast-{comp}") };
    print_result(&impl_name, "oracledb crate 26.0.0-beta.6, pipelined, rowid ranges", workers as i64, settings, &timers, total_s);
    Ok(())
}
