//! Reference implementation on the open-source thick driver (rust-oracle = ODPI-C on OCI).
//!
//! Same CLI, same ROWID split, same fetch -> format -> HTTP threads and Doris client as
//! ora2doris, so a comparison measures the Oracle access layer only. Text columns are read
//! the way you'd do it with a normal driver: wrapped in UTL_RAW.CAST_TO_RAW() in SQL, fetched
//! as Vec<u8>, then decoded. Value -> text conversion is written independently of
//! src/convert.rs so the two can check each other.
use std::borrow::Cow;
use std::sync::mpsc::sync_channel;
use std::time::Instant;

use oracle::sql_type::{OracleType, Timestamp};
use oracle::{Connection, Row};
use ora2doris::config::{Config, EXTENTS_SQL, Output, assign, escape_for_doris, group_ranges};
use ora2doris::convert::{OnInvalid, TextCodec};
use ora2doris::doris::{self, BoxError};

#[derive(Clone, Copy)]
enum K {
    Num,
    Float,
    Ts,
    Raw(TextCodec),
    Str,
}

fn main() {
    let cfg = Config::from_args().unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(2)
    });
    if let Err(e) = run(&cfg) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn connect(cfg: &Config) -> Result<Connection, BoxError> {
    Ok(Connection::connect(&cfg.user, &cfg.password, cfg.connect_string())?)
}

fn run(cfg: &Config) -> Result<(), BoxError> {
    let t0 = Instant::now();
    let conn = connect(cfg)?;
    let db_charset: String = conn.query_row_as("SELECT value FROM nls_database_parameters WHERE parameter = 'NLS_CHARACTERSET'", &[])?;
    let base = cfg.base_sql();
    // describe: run the query with an empty range
    let (sql, kinds) = {
        let probe = format!("SELECT * FROM ({base}) WHERE 1 = 0");
        let rs = if cfg.sql.is_some() { conn.query(&probe, &[])? } else { conn.query(&probe, &[&"", &""])? };
        let mut sel = Vec::new();
        let mut kinds = Vec::new();
        for c in rs.column_info() {
            let q = format!("\"{}\"", c.name());
            match c.oracle_type() {
                OracleType::Number(..) | OracleType::Float(_) => {
                    sel.push(q);
                    kinds.push(K::Num)
                }
                OracleType::BinaryDouble | OracleType::BinaryFloat => {
                    sel.push(q);
                    kinds.push(K::Float)
                }
                OracleType::Date | OracleType::Timestamp(_) | OracleType::TimestampTZ(_) | OracleType::TimestampLTZ(_) => {
                    sel.push(q);
                    kinds.push(K::Ts)
                }
                // REF_NO_RAW: fetch as String (only valid when the text really is in the db charset)
                OracleType::Varchar2(_) | OracleType::Char(_) if std::env::var_os("REF_NO_RAW").is_some() => {
                    sel.push(q);
                    kinds.push(K::Str)
                }
                OracleType::Varchar2(_) | OracleType::Char(_) => {
                    sel.push(format!("UTL_RAW.CAST_TO_RAW({q}) {q}"));
                    kinds.push(K::Raw(cfg.codec_for(c.name(), &db_charset)?));
                }
                OracleType::Raw(_) => {
                    sel.push(q);
                    kinds.push(K::Raw(cfg.codec_for(c.name(), &db_charset)?))
                }
                OracleType::CLOB | OracleType::NCLOB | OracleType::Long => {
                    sel.push(q);
                    kinds.push(K::Str)
                }
                OracleType::BLOB | OracleType::LongRaw => {
                    sel.push(q);
                    kinds.push(K::Raw(TextCodec::Hex))
                }
                OracleType::NVarchar2(_) | OracleType::NChar(_) => {
                    sel.push(q);
                    kinds.push(K::Str)
                }
                t => return Err(format!("unsupported type {t} for {}", c.name()).into()),
            }
        }
        (format!("SELECT {} FROM ({base})", sel.join(", ")), kinds)
    };

    let per_worker = match cfg.owner_table() {
        Some((owner, table)) if cfg.sql.is_none() => {
            let owner = owner.unwrap_or_default();
            let mut ext = Vec::new();
            for r in conn.query(EXTENTS_SQL, &[&owner, &table])? {
                let r = r?;
                let g = |i: usize| -> Result<String, oracle::Error> { r.get(i) };
                ext.push((g(0)?, g(1)?, g(2)?.parse()?, g(3)?.parse()?, g(4)?.parse()?));
            }
            assign(&group_ranges(&ext, cfg.workers * cfg.chunks_per_worker), cfg.workers)
        }
        _ => vec![vec![(String::new(), String::new())]],
    };
    drop(conn);

    let results: Vec<Result<(u64, u64, u64, f64, f64), String>> = std::thread::scope(|sc| {
        let hs: Vec<_> = per_worker
            .iter()
            .enumerate()
            .filter(|(_, r)| !r.is_empty())
            .map(|(w, r)| {
                let (sql, kinds) = (&sql, &kinds);
                sc.spawn(move || worker(cfg, sql, kinds, w, r).map_err(|e| format!("worker {w}: {e}")))
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let total = t0.elapsed().as_secs_f64();
    let mut ok = Vec::new();
    let mut failed = Vec::new();
    for r in results {
        match r {
            Ok(v) => ok.push(v),
            Err(e) => failed.push(e),
        }
    }
    let rows: u64 = ok.iter().map(|x| x.0).sum();
    let bytes: u64 = ok.iter().map(|x| x.1).sum();
    println!(
        "{}",
        serde_json::json!({
            "impl": "ora2doris-ref (rust-oracle/ODPI-C)",
            "workers": cfg.workers, "array_size": cfg.array_size,
            "rows_read": rows, "rows_loaded": ok.iter().map(|x| x.2).sum::<u64>(), "csv_bytes": bytes,
            "oracle_read_s": ok.iter().map(|x| x.3).sum::<f64>(), "transform_s": ok.iter().map(|x| x.4).sum::<f64>(),
            "total_s": total, "rows_per_s": rows as f64 / total, "failed": failed,
        })
    );
    if !failed.is_empty() {
        return Err("worker(s) failed".into());
    }
    Ok(())
}

fn worker(cfg: &Config, sql: &str, kinds: &[K], w: usize, ranges: &[(String, String)]) -> Result<(u64, u64, u64, f64, f64), BoxError> {
    let session = match &cfg.output {
        Output::Doris => {
            let mut headers = vec![
                ("label".to_string(), format!("{}_{w}", cfg.label)),
                ("format".into(), "csv".into()),
                ("column_separator".into(), escape_for_doris(&cfg.col_sep)),
                ("line_delimiter".into(), escape_for_doris(&cfg.line_delim)),
            ];
            headers.extend(cfg.headers.iter().cloned());
            let t = doris::Target { url: cfg.doris_url.clone(), user: cfg.doris_user.clone(), password: cfg.doris_password.clone(), headers };
            match doris::begin(&t)? {
                doris::Begin::Ready(s) => Some(s),
                doris::Begin::AlreadyLoaded(_) | doris::Begin::Precommitted(_) => return Ok((0, 0, 0, 0.0, 0.0)),
            }
        }
        _ => None,
    };
    let conn = connect(cfg)?;
    // rust-oracle rows hold Rc's (not Send): fetch + format on this thread, HTTP on another
    let (blk_tx, blk_rx) = sync_channel::<Vec<u8>>(4);
    std::thread::scope(|sc| {
        let output = cfg.output.clone();
        let http = sc.spawn(move || -> Result<u64, BoxError> {
            match output {
                Output::Doris => {
                    let mut s = session.unwrap();
                    for b in blk_rx {
                        s.send(&b)?;
                    }
                    Ok(s.finish()?["NumberLoadedRows"].as_u64().unwrap_or(0))
                }
                Output::Csv(p) => {
                    use std::io::Write;
                    let mut f = std::fs::File::create(format!("{p}.{w}.csv"))?;
                    for b in blk_rx {
                        f.write_all(&b)?;
                    }
                    Ok(0)
                }
                Output::Null | Output::FetchOnly => {
                    for _ in blk_rx {}
                    Ok(0)
                }
            }
        });
        let (mut rows, mut bytes, mut read, mut busy) = (0u64, 0u64, 0.0f64, 0.0f64);
        let fetched = (|| -> Result<(), BoxError> {
            let whole = [(String::new(), String::new())];
            let rs: &[(String, String)] = if cfg.sql.is_some() { &whole } else { ranges };
            let mut stmt = conn.statement(sql).fetch_array_size(cfg.array_size as u32).prefetch_rows(cfg.prefetch.max(2)).build()?;
            let mut out = Vec::with_capacity(cfg.block_size + 65536);
            for (lo, hi) in rs {
                let t = Instant::now();
                let mut it = if cfg.sql.is_some() { stmt.query(&[])? } else { stmt.query(&[lo, hi])? };
                read += t.elapsed().as_secs_f64();
                loop {
                    let t = Instant::now();
                    let Some(row) = it.next() else { read += t.elapsed().as_secs_f64(); break };
                    let row = row?;
                    let t2 = Instant::now();
                    read += (t2 - t).as_secs_f64();
                    if cfg.output != Output::FetchOnly {
                        format_row(&row, kinds, cfg, &mut out)?;
                    }
                    rows += 1;
                    if out.len() >= cfg.block_size {
                        bytes += out.len() as u64;
                        blk_tx.send(std::mem::replace(&mut out, Vec::with_capacity(cfg.block_size + 65536))).map_err(|_| "http stopped")?;
                    }
                    busy += t2.elapsed().as_secs_f64();
                }
            }
            bytes += out.len() as u64;
            blk_tx.send(out).map_err(|_| "http stopped")?;
            Ok(())
        })();
        drop(blk_tx);
        let h = http.join().unwrap();
        fetched?;
        let loaded = h?;
        Ok((rows, bytes, loaded, read, busy))
    })
}

fn ts_text(t: &Timestamp) -> String {
    let mut s = format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.year(), t.month(), t.day(), t.hour(), t.minute(), t.second());
    let us = t.nanosecond() / 1000;
    if us > 0 {
        s.push_str(&format!(".{us:06}"));
    }
    s
}

fn format_row(row: &Row, kinds: &[K], cfg: &Config, out: &mut Vec<u8>) -> Result<(), BoxError> {
    for (i, k) in kinds.iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(&cfg.col_sep);
        }
        let s: Option<Cow<[u8]>> = match k {
            K::Num => row.get::<_, Option<String>>(i)?.map(|v| {
                // ODPI-C writes ".5" / "-.5"; Doris and ora2doris write "0.5" / "-0.5"
                let v = if let Some(r) = v.strip_prefix("-.") { format!("-0.{r}") } else if v.starts_with('.') { format!("0{v}") } else { v };
                Cow::Owned(v.into_bytes())
            }),
            K::Float => row.get::<_, Option<f64>>(i)?.map(|v| Cow::Owned(ryu::Buffer::new().format(v).as_bytes().to_vec())),
            K::Ts => row.get::<_, Option<Timestamp>>(i)?.map(|t| Cow::Owned(ts_text(&t).into_bytes())),
            K::Str => row.get::<_, Option<String>>(i)?.map(|v| Cow::Owned(v.into_bytes())),
            K::Raw(codec) => row.get::<_, Option<Vec<u8>>>(i)?.map(|b| match codec {
                TextCodec::Hex => Ok(Cow::Owned(b.iter().map(|x| format!("{x:02X}")).collect::<String>().into_bytes())),
                TextCodec::Utf8 => Ok(Cow::Owned(String::from_utf8_lossy(&b).into_owned().into_bytes())),
                // no cp950 in other crates: checked against Python's codec instead (verify_enc.py)
                TextCodec::Cp950 | TextCodec::Cesu8 | TextCodec::Latin1 => {
                    let mut o = Vec::new();
                    ora2doris::convert::write_text(&mut o, &b, *codec, cfg.on_invalid)?;
                    Ok(Cow::Owned(o))
                }
                TextCodec::Enc(e) => {
                    let (s, had_errors) = e.decode_without_bom_handling(&b);
                    if had_errors && cfg.on_invalid == OnInvalid::Error {
                        return Err::<Cow<[u8]>, BoxError>(format!("invalid {} bytes", e.name()).into());
                    }
                    Ok(Cow::Owned(s.into_owned().into_bytes()))
                }
            }).transpose()?,
        };
        match s {
            Some(v) => out.extend_from_slice(&v),
            None => out.extend_from_slice(b"\\N"),
        }
    }
    out.extend_from_slice(&cfg.line_delim);
    Ok(())
}
