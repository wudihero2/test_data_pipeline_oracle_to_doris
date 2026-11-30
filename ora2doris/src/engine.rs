//! The OCI pipeline. Per worker (one Oracle session + one Stream Load):
//!
//!   fetch thread ──(filled buffer set)──> format thread ──(1 MB CSV block)──> HTTP thread
//!        ^──────────(empty buffer set)─────────┘   ^─────────(empty block)───────┘
//!
//! * Array fetch straight into our own column buffers (OCIDefineByPos): OCI copies each value
//!   once from the network buffer into them; no per-row/per-value objects exist anywhere.
//! * Buffer sets are recycled, and re-pointed with OCIDefineByPos before each fetch, so OCI
//!   fills set B while set A is being formatted. Nothing is allocated in steady state.
//! * Column handling is decided once from the describe ("compiled" plan); the hot loop is a
//!   match on a small enum per value.
//! * NUMBER/DATE arrive in Oracle's internal format and are turned into text by our code
//!   (exact, no locale, no float); text arrives as the raw database bytes and is decoded by
//!   encoding_rs straight into the CSV block.
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::Instant;

use crate::config::{Config, OnDelimiter, Output, escape_for_doris};
use crate::convert::{self, TextCodec};
use crate::doris::{self, BoxError};
use crate::oci::{self, ColumnDesc, Conn, DateTimes, Env, Ptr};

#[derive(Clone, Copy, Debug)]
pub enum Kind {
    Num,
    BFloat,
    BDouble,
    Date,
    Ts,
    Text,
}

#[derive(Clone)]
pub struct ColPlan {
    pub name: String,
    pub kind: Kind,
    pub dty: u16,
    pub width: usize,
    pub codec: TextCodec,
    pub dt_desc: u32,
    pub type_name: &'static str,
    /// SQLT_LVC/SQLT_LVB buffer: 4-byte length prefix, then the value (LOB / LONG)
    pub lvc: bool,
    /// NCHAR/NVARCHAR2/NCLOB: fetched in the national client charset
    pub nchar: bool,
}

/// Decides, once, how every column is fetched and written.
/// `db_charset`: bytes of RAW columns (UTL_RAW.CAST_TO_RAW) are in it. `client_charset`:
/// CHAR/VARCHAR2/CLOB/LONG arrive in it (equal to db_charset = untouched bytes).
pub fn plan_columns(cols: &[ColumnDesc], cfg: &Config, db_charset: &str, client_charset: &str) -> Result<Vec<ColPlan>, String> {
    let passthrough = db_charset == client_charset;
    cols.iter()
        .map(|c| {
            let mk = |kind, dty, width: usize, dt_desc, type_name| ColPlan {
                name: c.name.clone(),
                kind,
                dty,
                width,
                codec: TextCodec::Utf8,
                dt_desc,
                type_name,
                lvc: false,
                nchar: false,
            };
            let lob = |dty: u16, type_name, codec: TextCodec| ColPlan {
                name: c.name.clone(),
                kind: Kind::Text,
                dty,
                width: cfg.lob_max + 4,
                codec,
                dt_desc: 0,
                type_name,
                lvc: true,
                nchar: false,
            };
            let nchar_codec = || cfg.codec_for_charset(&cfg.nchar_charset);
            // text columns arrive in the client charset (= db charset unless overridden)
            let text_codec = || cfg.codec_for(&c.name, client_charset);
            // binary columns: hex unless the user named an encoding for this column
            let bin_codec = || -> Result<TextCodec, String> {
                Ok(if cfg.has_col_encoding(&c.name) { cfg.codec_for(&c.name, db_charset)? } else { TextCodec::Hex })
            };
            Ok(match c.data_type {
                2 => mk(Kind::Num, oci::SQLT_NUM, 22, 0, "NUMBER"),
                100 => mk(Kind::BFloat, oci::SQLT_BFLOAT, 4, 0, "BINARY_FLOAT"),
                101 => mk(Kind::BDouble, oci::SQLT_BDOUBLE, 8, 0, "BINARY_DOUBLE"),
                12 => mk(Kind::Date, oci::SQLT_DAT, 7, 0, "DATE"),
                180 | 187 => mk(Kind::Ts, oci::SQLT_TIMESTAMP, size_of::<Ptr>(), oci::OCI_DTYPE_TIMESTAMP, "TIMESTAMP"),
                181 | 188 => mk(Kind::Ts, oci::SQLT_TIMESTAMP_TZ, size_of::<Ptr>(), oci::OCI_DTYPE_TIMESTAMP_TZ, "TIMESTAMP WITH TIME ZONE"),
                231 | 232 => mk(Kind::Ts, oci::SQLT_TIMESTAMP_LTZ, size_of::<Ptr>(), oci::OCI_DTYPE_TIMESTAMP_LTZ, "TIMESTAMP WITH LOCAL TIME ZONE"),
                1 | 96 if c.charset_form == 2 => {
                    // NCHAR/NVARCHAR2: Oracle converts AL16UTF16 -> UTF-8 (ncharset), 2 bytes -> <=3
                    let mut p = mk(Kind::Text, oci::SQLT_CHR, (c.size as usize * 2).max(1), 0, "NVARCHAR2");
                    p.nchar = true;
                    p.codec = nchar_codec()?;
                    p
                }
                1 | 96 => {
                    // same charset as the database = no conversion = exact byte size
                    let w = if passthrough { c.size as usize } else { c.size as usize * 4 };
                    let mut p = mk(Kind::Text, oci::SQLT_CHR, w.max(1), 0, if c.data_type == 1 { "VARCHAR2" } else { "CHAR" });
                    p.codec = text_codec()?;
                    p
                }
                // LOBs and LONGs through the "data interface": fetched inline like any other
                // column (array fetch, no locator round trips), up to --lob-max-bytes each
                112 if c.charset_form == 2 => {
                    let mut p = lob(oci::SQLT_LVC, "NCLOB", nchar_codec()?);
                    p.nchar = true;
                    p
                }
                112 => lob(oci::SQLT_LVC, "CLOB", text_codec()?),
                8 => lob(oci::SQLT_LVC, "LONG", text_codec()?),
                113 => lob(oci::SQLT_LVB, "BLOB", bin_codec()?),
                24 => lob(oci::SQLT_LVB, "LONG RAW", bin_codec()?),
                // Oracle formats these as text for us
                11 | 104 => mk(Kind::Text, oci::SQLT_CHR, 64, 0, "ROWID"),
                208 => mk(Kind::Text, oci::SQLT_CHR, 4000, 0, "UROWID"),
                182 | 189 => mk(Kind::Text, oci::SQLT_CHR, 64, 0, "INTERVAL YEAR TO MONTH"),
                183 | 190 => mk(Kind::Text, oci::SQLT_CHR, 64, 0, "INTERVAL DAY TO SECOND"),
                23 => {
                    // RAW is decoded as text by default: that's what UTL_RAW.CAST_TO_RAW(col) gives
                    let mut p = mk(Kind::Text, oci::SQLT_BIN, (c.size as usize).max(1), 0, "RAW");
                    p.codec = cfg.codec_for(&c.name, db_charset)?;
                    p
                }
                t => {
                    let name = match t {
                        114 => "BFILE",
                        108 => "object/XMLTYPE",
                        111 => "REF",
                        _ => "unknown",
                    };
                    return Err(format!(
                        "column {} has unsupported type {name} ({t}); convert it in --columns, e.g. \
                         XMLSERIALIZE(CONTENT c AS CLOB), TO_CHAR(c)",
                        c.name
                    ));
                }
            })
        })
        .collect()
}

/// Rows per fetch: --array-size, lowered so one buffer set stays within --fetch-buffer-mb
/// (matters for LOB/LONG columns, which reserve --lob-max-bytes per row).
pub fn rows_per_fetch(plan: &[ColPlan], cfg: &Config) -> usize {
    let row: usize = plan.iter().map(|p| p.width + 4).sum();
    cfg.array_size.min((cfg.fetch_buffer_mb << 20) / row.max(1)).max(1)
}

/// Fetch buffers for every column, `n` rows deep.
struct ColBuf {
    data: Vec<u8>,
    ind: Vec<i16>,
    len: Vec<u16>,
    dts: Option<DateTimes>,
}

struct BufSet {
    cols: Vec<ColBuf>,
}

impl BufSet {
    fn new(env: &Env, plan: &[ColPlan], n: usize) -> Result<BufSet, BoxError> {
        let mut cols = Vec::with_capacity(plan.len());
        for p in plan {
            let dts = if p.dt_desc != 0 { Some(DateTimes::new(env, p.dt_desc, n)?) } else { None };
            cols.push(ColBuf {
                data: if dts.is_some() { Vec::new() } else { vec![0u8; p.width * n] },
                ind: vec![0; n],
                len: vec![0; n],
                dts,
            });
        }
        Ok(BufSet { cols })
    }
}

#[derive(Default, Debug, Clone)]
pub struct WorkerStats {
    pub worker: usize,
    pub ranges: usize,
    pub rows: u64,
    pub bytes: u64,
    pub invalid: u64,
    pub connect_s: f64,
    pub fetch_s: f64,
    pub format_s: f64,
    pub tail_s: f64,
    pub total_s: f64,
    pub loaded: u64,
    pub skipped: bool,
}

const NSETS: usize = 3;

pub struct Job<'a> {
    pub cfg: &'a Config,
    pub env: &'a Env,
    pub plan: &'a [ColPlan],
    pub sql: &'a str,
    pub rows: usize,
}

/// One worker: its ROWID ranges -> one stream load labelled `{label}_{w}`.
pub fn run_worker(job: &Job, w: usize, ranges: &[(String, String)]) -> Result<WorkerStats, BoxError> {
    let cfg = job.cfg;
    let t_start = Instant::now();
    let mut st = WorkerStats { worker: w, ranges: ranges.len(), ..Default::default() };

    // Doris first: if this label is already loaded (a retry), skip without reading Oracle.
    let session = match &cfg.output {
        Output::Doris => {
            let mut headers = vec![
                ("label".to_string(), format!("{}_{w}", cfg.label)),
                ("format".into(), "csv".into()),
                ("column_separator".into(), escape_for_doris(&cfg.col_sep)),
                ("line_delimiter".into(), escape_for_doris(&cfg.line_delim)),
            ];
            headers.extend(cfg.doris_csv_headers());
            headers.extend(cfg.headers.iter().cloned());
            let target = doris::Target { url: cfg.doris_url.clone(), user: cfg.doris_user.clone(), password: cfg.doris_password.clone(), headers };
            match doris::begin(&target)? {
                doris::Begin::Ready(s) => Some(s),
                doris::Begin::AlreadyLoaded(v) => {
                    eprintln!("worker {w}: label {}_{w} already loaded, skipping ({})", cfg.label, v["Message"]);
                    st.skipped = true;
                    st.total_s = t_start.elapsed().as_secs_f64();
                    return Ok(st);
                }
            }
        }
        _ => None,
    };

    let t0 = Instant::now();
    let conn = Conn::connect(job.env, &cfg.user, &cfg.password, &cfg.connect_string())?;
    st.connect_s = t0.elapsed().as_secs_f64();

    let (free_tx, free_rx) = sync_channel::<BufSet>(NSETS);
    let (full_tx, full_rx) = sync_channel::<(BufSet, usize)>(NSETS);
    let (blk_tx, blk_rx) = sync_channel::<Vec<u8>>(4);
    let (rec_tx, rec_rx) = sync_channel::<Vec<u8>>(8);
    for _ in 0..NSETS {
        free_tx.send(BufSet::new(job.env, job.plan, job.rows)?).map_err(|_| "buffer pool")?;
    }

    std::thread::scope(|sc| -> Result<(), BoxError> {
        let output = cfg.output.clone();
        let http = sc.spawn(move || sink_loop(output, session, w, blk_rx, rec_tx));
        // only the format thread returns sets, so if it dies the fetch thread's recv fails
        let fmt = sc.spawn(move || format_loop(job, full_rx, free_tx, blk_tx, rec_rx));
        let fetched = fetch_loop(job, &conn, ranges, free_rx, full_tx);
        let fmt_res = fmt.join().expect("format thread panicked");
        let http_res = http.join().expect("http thread panicked");
        // a failure in one stage stops the others with a "stopped" error: report the root cause
        let errs: Vec<String> = [fetched.as_ref().err(), fmt_res.as_ref().err(), http_res.as_ref().err()]
            .into_iter().flatten().map(|e| e.to_string()).collect();
        if let Some(e) = errs.iter().find(|e| !e.ends_with("stopped")).or(errs.first()) {
            return Err(e.clone().into());
        }
        st.fetch_s = fetched?;
        let (rows, bytes, invalid, format_s, body_done) = fmt_res?;
        let (loaded, resp_at) = http_res?;
        st.rows = rows;
        st.bytes = bytes;
        st.invalid = invalid;
        st.format_s = format_s;
        st.loaded = loaded;
        st.tail_s = resp_at.saturating_duration_since(body_done).as_secs_f64();
        Ok(())
    })?;
    st.total_s = t_start.elapsed().as_secs_f64();
    Ok(st)
}

fn fetch_loop(
    job: &Job,
    conn: &Conn,
    ranges: &[(String, String)],
    free_rx: Receiver<BufSet>,
    full_tx: SyncSender<(BufSet, usize)>,
) -> Result<f64, BoxError> {
    let cfg = job.cfg;
    let mut busy = 0.0;
    let mut stmt = conn.prepare(job.sql)?;
    stmt.set_attr_u32(oci::OCI_ATTR_PREFETCH_ROWS, cfg.prefetch)?;
    stmt.set_attr_u32(oci::OCI_ATTR_PREFETCH_MEMORY, 0)?;
    let n = job.rows as u32;
    let whole = [(String::new(), String::new())];
    let ranges: &[(String, String)] = if cfg.sql.is_some() { &whole } else { ranges };
    let mut spare: Option<BufSet> = None; // a set that came back empty at the end of a range
    for (lo, hi) in ranges {
        let t = Instant::now();
        let mut lo_b = format!("{lo}\0").into_bytes();
        let mut hi_b = format!("{hi}\0").into_bytes();
        if cfg.sql.is_none() {
            stmt.bind_str(1, &mut lo_b)?;
            stmt.bind_str(2, &mut hi_b)?;
        }
        stmt.execute(0)?;
        busy += t.elapsed().as_secs_f64();
        loop {
            let mut set = match spare.take() {
                Some(s) => s,
                None => free_rx.recv().map_err(|_| "format thread stopped")?,
            };
            let t = Instant::now();
            for (i, (p, cb)) in job.plan.iter().zip(set.cols.iter_mut()).enumerate() {
                let buf: Ptr = match &mut cb.dts {
                    Some(d) => d.ptrs.as_mut_ptr() as Ptr,
                    None => cb.data.as_mut_ptr() as Ptr,
                };
                stmt.define(i as u32 + 1, buf, p.width as i32, p.dty, cb.ind.as_mut_ptr(), cb.len.as_mut_ptr())?;
                if p.nchar {
                    stmt.define_nchar(i as u32 + 1)?;
                }
            }
            let (got, done) = stmt.fetch(n)?;
            busy += t.elapsed().as_secs_f64();
            if got > 0 {
                if full_tx.send((set, got as usize)).is_err() {
                    return Err("format thread stopped".into());
                }
            } else {
                spare = Some(set);
            }
            if done || got < n {
                break;
            }
        }
    }
    Ok(busy)
}

type FmtResult = Result<(u64, u64, u64, f64, Instant), BoxError>;

fn format_loop(
    job: &Job,
    full_rx: Receiver<(BufSet, usize)>,
    free_tx: SyncSender<BufSet>,
    blk_tx: SyncSender<Vec<u8>>,
    rec_rx: Receiver<Vec<u8>>,
) -> FmtResult {
    let cfg = job.cfg;
    let err = job.env.error_handle()?;
    let block = cfg.block_size;
    let new_block = || Vec::with_capacity(block + (block >> 2));
    let mut out = new_block();
    let (mut rows, mut bytes, mut invalid, mut busy) = (0u64, 0u64, 0u64, 0.0f64);
    let mut truncated = 0u64;
    let sep = cfg.col_sep.as_slice();
    let nl = cfg.line_delim.as_slice();
    let (s0, n0) = (sep[0], nl[0]);
    let mut fb = ryu::Buffer::new();

    let fetch_only = cfg.output == Output::FetchOnly;
    for (set, n) in full_rx {
        if fetch_only {
            rows += n as u64;
            let _ = free_tx.send(set);
            continue;
        }
        let t = Instant::now();
        for r in 0..n {
            for (c, p) in job.plan.iter().enumerate() {
                if c > 0 {
                    out.extend_from_slice(sep);
                }
                let cb = &set.cols[c];
                if cb.ind[r] == -1 {
                    out.extend_from_slice(b"\\N");
                    continue;
                }
                match p.kind {
                    Kind::Num => {
                        let off = r * p.width;
                        convert::write_number(&mut out, &cb.data[off..off + cb.len[r] as usize])
                            .map_err(|e| format!("column {}: {e}", p.name))?;
                    }
                    Kind::Text => {
                        let off = r * p.width;
                        let val = if p.lvc {
                            if cb.ind[r] != 0 {
                                // -2 or the real length: value larger than the buffer
                                if !cfg.lob_truncate {
                                    return Err(format!(
                                        "column {}: value larger than --lob-max-bytes {} (raise it, or --on-lob-overflow truncate)",
                                        p.name, cfg.lob_max
                                    )
                                    .into());
                                }
                                truncated += 1;
                            }
                            let l = i32::from_ne_bytes(cb.data[off..off + 4].try_into().unwrap()).max(0) as usize;
                            &cb.data[off + 4..off + 4 + l.min(p.width - 4)]
                        } else {
                            &cb.data[off..off + cb.len[r] as usize]
                        };
                        let start = out.len();
                        invalid += convert::write_text(&mut out, val, p.codec, cfg.on_invalid)
                            .map_err(|e| format!("column {}: {e}", p.name))? as u64;
                        let hit = match cfg.on_delimiter {
                            // Doris applies the escape char to unquoted fields too, so '\\' needs quoting
                            OnDelimiter::Quote => {
                                memchr::memchr3(s0, n0, b'"', &out[start..]).is_some() || memchr::memchr(b'\\', &out[start..]).is_some()
                            }
                            _ => memchr::memchr2(s0, n0, &out[start..]).is_some(),
                        };
                        if hit {
                            match cfg.on_delimiter {
                                OnDelimiter::Error => {
                                    return Err(format!(
                                        "column {} contains the column separator or line delimiter: {:?} \
                                         (use --on-delimiter quote|replace, or another --column-separator/--line-delimiter)",
                                        p.name,
                                        String::from_utf8_lossy(&out[start..(start + 200).min(out.len())])
                                    )
                                    .into());
                                }
                                OnDelimiter::Replace => {
                                    for b in &mut out[start..] {
                                        if *b == s0 || *b == n0 {
                                            *b = b' ';
                                        }
                                    }
                                }
                                OnDelimiter::Quote => convert::enclose(&mut out, start),
                            }
                        }
                    }
                    Kind::Date => {
                        let off = r * 7;
                        convert::write_date(&mut out, &cb.data[off..off + 7]);
                    }
                    Kind::Ts => {
                        let dt = cb.dts.as_ref().unwrap().ptrs[r];
                        convert::write_timestamp(&mut out, oci::datetime_parts(job.env.h, err.0, dt)?);
                    }
                    Kind::BDouble => {
                        let off = r * 8;
                        let v = f64::from_ne_bytes(cb.data[off..off + 8].try_into().unwrap());
                        out.extend_from_slice(fb.format(v).as_bytes());
                    }
                    Kind::BFloat => {
                        let off = r * 4;
                        let v = f32::from_ne_bytes(cb.data[off..off + 4].try_into().unwrap());
                        out.extend_from_slice(fb.format(v).as_bytes());
                    }
                }
            }
            out.extend_from_slice(nl);
            if out.len() >= block {
                bytes += out.len() as u64;
                let next = rec_rx.try_recv().unwrap_or_else(|_| new_block());
                if blk_tx.send(std::mem::replace(&mut out, next)).is_err() {
                    return Err("output stopped".into());
                }
            }
        }
        rows += n as u64;
        busy += t.elapsed().as_secs_f64();
        let _ = free_tx.send(set);
    }
    if !out.is_empty() {
        bytes += out.len() as u64;
        let _ = blk_tx.send(out);
    }
    drop(blk_tx);
    if truncated > 0 {
        eprintln!("warning: {truncated} LOB/LONG values truncated to --lob-max-bytes {}", cfg.lob_max);
    }
    Ok((rows, bytes, invalid, busy, Instant::now()))
}

fn sink_loop(
    output: Output,
    session: Option<doris::Session>,
    w: usize,
    blk_rx: Receiver<Vec<u8>>,
    rec_tx: SyncSender<Vec<u8>>,
) -> Result<(u64, Instant), BoxError> {
    match output {
        Output::Null | Output::FetchOnly => {
            for mut b in blk_rx {
                b.clear();
                let _ = rec_tx.try_send(b);
            }
            Ok((0, Instant::now()))
        }
        Output::Csv(prefix) => {
            use std::io::Write;
            let mut f = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(format!("{prefix}.{w}.csv"))?);
            for mut b in blk_rx {
                f.write_all(&b)?;
                b.clear();
                let _ = rec_tx.try_send(b);
            }
            f.flush()?;
            Ok((0, Instant::now()))
        }
        Output::Doris => {
            let mut s = session.expect("doris session");
            for mut b in blk_rx {
                s.send(&b)?;
                b.clear();
                let _ = rec_tx.try_send(b);
            }
            let v = s.finish()?;
            let at = Instant::now();
            if std::env::var_os("DEBUG").is_some() {
                eprintln!("worker {w}: {v}");
            }
            Ok((v["NumberLoadedRows"].as_u64().unwrap_or(0), at))
        }
    }
}
