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
//!   (exact, no locale, no float); text arrives as the raw database bytes and is decoded
//!   straight into the CSV block.
//! * Data quality: every value that would be changed on the way (rounded, truncated, out of
//!   range, undecodable) stops the job with the column and ROWID; the HTTP body is only
//!   finished when the whole input was read, so a failure can never commit partial data.
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::Instant;

use crate::config::{Compress, Config, OnDelimiter, Output, escape_for_doris};
use crate::convert::{self, TextCodec};
use crate::doris::{self, BoxError};
use crate::oci::{self, ColumnDesc, Conn, DateTimes, Env, Ptr};
use crate::simd;
use crate::target::Check;

/// Name of the hidden ROWID column appended for error messages.
pub const HIDDEN_RID: &str = "ORA2DORIS_RID";
/// Prefix of hidden "LOB column i is not NULL" flags (empty LOB vs NULL).
pub const HIDDEN_NN: &str = "ORA2DORIS_NN";

#[derive(Clone, Copy, Debug, PartialEq)]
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
    /// TIMESTAMP WITH (LOCAL) TIME ZONE written as UTC
    pub utc: bool,
    pub prec: i16,
    pub scale: i8,
    pub nullable: bool,
    /// worst-case UTF-8 bytes of one value (plan-time length checks)
    pub max_out: usize,
    /// fetched for error messages only, never written
    pub hidden: bool,
    /// value-level check against the Doris column (set by target::check_plan)
    pub check: Check,
}

/// Decides, once, how every column is fetched and written.
/// `db_charset`: bytes of RAW columns (UTL_RAW.CAST_TO_RAW) are in it. `client_charset`:
/// CHAR/VARCHAR2/CLOB/LONG arrive in it (equal to db_charset = untouched bytes).
/// Unsupported types are all reported together.
pub fn plan_columns(cols: &[ColumnDesc], cfg: &Config, db_charset: &str, client_charset: &str) -> Result<Vec<ColPlan>, String> {
    let passthrough = db_charset == client_charset;
    let eudc = cfg.eudc_map.is_some();
    let mut errors = Vec::new();
    let mut out = Vec::new();
    for c in cols {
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
            utc: false,
            prec: c.precision,
            scale: c.scale,
            nullable: c.nullable,
            max_out: width,
            hidden: false,
            check: Check::None,
        };
        let lob = |dty: u16, type_name, codec: TextCodec| {
            // 4-byte length prefix + lob_max + 4 bytes of slack: a value that comes back longer
            // than lob_max was too big, whether or not OCI flags the truncation (it does not
            // when a multi-byte CLOB is converted and cut at the buffer end)
            let mut p = mk(Kind::Text, dty, cfg.lob_max + 8, 0, type_name);
            p.codec = codec;
            p.lvc = true;
            p.max_out = (cfg.lob_max as f64 * codec.max_utf8_ratio(eudc)).ceil() as usize;
            p
        };
        let nchar_codec = || cfg.codec_for_charset(&cfg.nchar_charset);
        // text columns arrive in the client charset (= db charset unless overridden)
        let text_codec = || cfg.codec_for(&c.name, client_charset);
        // binary columns: hex unless the user named an encoding for this column
        let bin_codec = || -> Result<TextCodec, String> {
            Ok(if cfg.has_col_encoding(&c.name) { cfg.codec_for(&c.name, db_charset)? } else { TextCodec::Hex })
        };
        let r: Result<ColPlan, String> = (|| {
            Ok(match c.data_type {
                2 => {
                    let mut p = mk(Kind::Num, oci::SQLT_NUM, 22, 0, "NUMBER");
                    p.max_out = 172; // "-0." + 129 zeros + 40 digits, or 126 integer digits
                    p
                }
                100 => mk(Kind::BFloat, oci::SQLT_BFLOAT, 4, 0, "BINARY_FLOAT"),
                101 => mk(Kind::BDouble, oci::SQLT_BDOUBLE, 8, 0, "BINARY_DOUBLE"),
                12 => {
                    let mut p = mk(Kind::Date, oci::SQLT_DAT, 7, 0, "DATE");
                    p.max_out = 19;
                    p
                }
                180 | 187 | 181 | 188 | 231 | 232 => {
                    let (dty, desc, name, tz) = match c.data_type {
                        180 | 187 => (oci::SQLT_TIMESTAMP, oci::OCI_DTYPE_TIMESTAMP, "TIMESTAMP", false),
                        181 | 188 => (oci::SQLT_TIMESTAMP_TZ, oci::OCI_DTYPE_TIMESTAMP_TZ, "TIMESTAMP WITH TIME ZONE", true),
                        _ => (oci::SQLT_TIMESTAMP_LTZ, oci::OCI_DTYPE_TIMESTAMP_LTZ, "TIMESTAMP WITH LOCAL TIME ZONE", true),
                    };
                    let mut p = mk(Kind::Ts, dty, size_of::<Ptr>(), desc, name);
                    p.utc = tz && cfg.tz_utc;
                    p.max_out = 26;
                    p
                }
                1 | 96 if c.charset_form == 2 => {
                    // NCHAR/NVARCHAR2: AL16UTF16 (2 bytes per unit) -> UTF-8 (<= 3 bytes per unit)
                    let mut p = mk(Kind::Text, oci::SQLT_CHR, (c.size as usize * 2).max(1), 0, if c.data_type == 1 { "NVARCHAR2" } else { "NCHAR" });
                    p.nchar = true;
                    p.codec = nchar_codec()?;
                    p.max_out = c.size as usize / 2 * 3;
                    p
                }
                1 | 96 => {
                    // same charset as the database = no conversion = exact byte size
                    let w = if passthrough { c.size as usize } else { c.size as usize * 4 };
                    let mut p = mk(Kind::Text, oci::SQLT_CHR, w.max(1), 0, if c.data_type == 1 { "VARCHAR2" } else { "CHAR" });
                    p.codec = text_codec()?;
                    p.max_out = (w as f64 * p.codec.max_utf8_ratio(eudc)).ceil() as usize;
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
                11 | 104 => {
                    let mut p = mk(Kind::Text, oci::SQLT_CHR, 64, 0, "ROWID");
                    p.max_out = 18;
                    p
                }
                208 => mk(Kind::Text, oci::SQLT_CHR, 4000, 0, "UROWID"),
                182 | 189 => mk(Kind::Text, oci::SQLT_CHR, 64, 0, "INTERVAL YEAR TO MONTH"),
                183 | 190 => mk(Kind::Text, oci::SQLT_CHR, 64, 0, "INTERVAL DAY TO SECOND"),
                23 => {
                    // RAW is decoded as text by default: that's what UTL_RAW.CAST_TO_RAW(col) gives
                    let mut p = mk(Kind::Text, oci::SQLT_BIN, (c.size as usize).max(1), 0, "RAW");
                    p.codec = cfg.codec_for(&c.name, db_charset)?;
                    p.max_out = (c.size as f64 * p.codec.max_utf8_ratio(eudc)).ceil() as usize;
                    p
                }
                t => {
                    let name = match t {
                        114 => "BFILE (external file pointer)",
                        108 => "object type / XMLTYPE / ANYDATA / SDO_GEOMETRY",
                        122 => "VARRAY / nested table",
                        111 => "REF",
                        119 => "JSON",
                        127 => "VECTOR",
                        252 => "BOOLEAN",
                        _ => "unknown",
                    };
                    return Err(format!(
                        "column {}: unsupported type {name} (OCI type {t}); convert it in --columns \
                         (e.g. XMLSERIALIZE(CONTENT c AS CLOB NO INDENT), JSON_SERIALIZE(c RETURNING CLOB), \
                         SDO_UTIL.TO_WKTGEOMETRY(c)) or leave it out",
                        c.name
                    ));
                }
            })
        })();
        match r {
            Ok(mut p) => {
                p.hidden = c.name.starts_with("ORA2DORIS_");
                out.push(p);
            }
            Err(e) => errors.push(e),
        }
    }
    if errors.is_empty() { Ok(out) } else { Err(errors.join("\n  ")) }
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
                data: if dts.is_some() { Vec::new() } else { vec![0u8; p.width * n + crate::simd::PAD] },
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
    /// precommitted transaction (two-phase commit), committed or aborted by main
    pub txn: Option<i64>,
}

const NSETS: usize = 3;

pub struct Job<'a> {
    pub cfg: &'a Config,
    pub env: &'a Env,
    pub plan: &'a [ColPlan],
    pub sql: &'a str,
    pub rows: usize,
    /// bind ROWID ranges (false: one plain query)
    pub split: bool,
    /// Doris `columns` header (target column names in CSV order)
    pub columns: Option<String>,
    /// columns converted to UTC by SYS_EXTRACT_UTC (named in fetch errors)
    pub tz_cols: Vec<String>,
}

/// What the format thread sends to the sink. The body is only finished on `End`: if the
/// channel closes without it, something upstream failed and the load must not commit.
enum Msg {
    Data(Vec<u8>),
    End,
}

fn stream_headers(job: &Job, w: usize) -> Vec<(String, String)> {
    let cfg = job.cfg;
    let mut headers = vec![
        ("label".to_string(), format!("{}_{w}", cfg.label)),
        ("format".into(), "csv".into()),
        ("column_separator".into(), escape_for_doris(&cfg.col_sep)),
        ("line_delimiter".into(), escape_for_doris(&cfg.line_delim)),
    ];
    if cfg.atomic {
        headers.push(("two_phase_commit".into(), "true".into()));
    }
    if let Some(c) = &job.columns {
        headers.push(("columns".into(), c.clone()));
    }
    headers.extend(cfg.doris_csv_headers());
    headers.extend(cfg.headers.iter().cloned());
    headers
}

/// Worker w's stream-load target: the --doris-url list is used round-robin (one BE per worker).
pub fn doris_target(cfg: &Config, w: usize, headers: Vec<(String, String)>) -> doris::Target {
    doris::Target { url: cfg.doris_urls[w % cfg.doris_urls.len()].clone(), user: cfg.doris_user.clone(), password: cfg.doris_password.clone(), headers }
}

/// One worker: its ROWID ranges -> one stream load labelled `{label}_{w}`.
pub fn run_worker(job: &Job, w: usize, ranges: &[(String, String)]) -> Result<WorkerStats, BoxError> {
    let cfg = job.cfg;
    let t_start = Instant::now();
    let mut st = WorkerStats { worker: w, ranges: ranges.len(), ..Default::default() };

    // Doris first: if this label is already loaded (a retry), skip without reading Oracle.
    let session = match &cfg.output {
        Output::Doris => {
            let target = doris_target(cfg, w, stream_headers(job, w));
            let mut begin = doris::begin(&target)?;
            if let doris::Begin::Precommitted(_) = begin {
                // an earlier run died between precommit and commit: abort it and load again
                let (base, db, _) = doris::split_load_url(&target.url)?;
                let label = format!("{}_{w}", cfg.label);
                eprintln!("worker {w}: label {label} was left precommitted by an earlier run; aborting it and reloading");
                doris::txn_2pc(&target, &base, &db, doris::Txn::Label(label), "abort")?;
                begin = doris::begin(&target)?;
            }
            match begin {
                doris::Begin::Ready(s) => Some(s),
                doris::Begin::AlreadyLoaded(v) => {
                    eprintln!("worker {w}: label {}_{w} already loaded, skipping ({})", cfg.label, v["Message"]);
                    st.skipped = true;
                    st.total_s = t_start.elapsed().as_secs_f64();
                    return Ok(st);
                }
                doris::Begin::Precommitted(v) => return Err(format!("label {}_{w} still precommitted: {v}", cfg.label).into()),
            }
        }
        _ => None,
    };

    let t0 = Instant::now();
    let conn = Conn::connect(job.env, &cfg.user, &cfg.password, &cfg.connect_string())?;
    // TIMESTAMP WITH LOCAL TIME ZONE comes back in the session time zone: make that UTC
    conn.execute("ALTER SESSION SET TIME_ZONE = '+00:00'")?;
    st.connect_s = t0.elapsed().as_secs_f64();

    let (free_tx, free_rx) = sync_channel::<BufSet>(NSETS);
    let (full_tx, full_rx) = sync_channel::<(BufSet, usize, usize)>(NSETS);
    let (blk_tx, blk_rx) = sync_channel::<Msg>(4);
    let (rec_tx, rec_rx) = sync_channel::<Vec<u8>>(8);
    for _ in 0..NSETS {
        free_tx.send(BufSet::new(job.env, job.plan, job.rows)?).map_err(|_| "buffer pool")?;
    }

    std::thread::scope(|sc| -> Result<(), BoxError> {
        let output = cfg.output.clone();
        let http = sc.spawn(move || sink_loop(output, cfg.compress, session, w, blk_rx, rec_tx));
        // only the format thread returns sets, so if it dies the fetch thread's recv fails
        let fmt = sc.spawn(move || format_loop(job, w, ranges, full_rx, free_tx, blk_tx, rec_rx));
        let fetched = fetch_loop(job, &conn, ranges, free_rx, full_tx);
        let fmt_res = fmt.join().expect("format thread panicked");
        let http_res = http.join().expect("http thread panicked");
        // a failure in one stage stops the others with a "stopped" error: report the root cause
        let errs: Vec<String> = [fetched.as_ref().err(), fmt_res.as_ref().err(), http_res.as_ref().err()]
            .into_iter()
            .flatten()
            .map(|e| e.to_string())
            .collect();
        if let Some(e) = errs.iter().find(|e| !e.ends_with("stopped")).or(errs.first()) {
            return Err(e.clone().into());
        }
        st.fetch_s = fetched?;
        let (rows, bytes, invalid, format_s, body_done) = fmt_res?;
        let (loaded, resp_at, txn) = http_res?;
        st.rows = rows;
        st.bytes = bytes;
        st.invalid = invalid;
        st.format_s = format_s;
        st.loaded = loaded;
        st.txn = txn;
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
    full_tx: SyncSender<(BufSet, usize, usize)>,
) -> Result<f64, BoxError> {
    let cfg = job.cfg;
    let mut busy = 0.0;
    let mut stmt = conn.prepare(job.sql)?;
    stmt.set_attr_u32(oci::OCI_ATTR_PREFETCH_ROWS, cfg.prefetch)?;
    stmt.set_attr_u32(oci::OCI_ATTR_PREFETCH_MEMORY, 0)?;
    let n = job.rows as u32;
    let whole = [(String::new(), String::new())];
    let ranges: &[(String, String)] = if job.split { ranges } else { &whole };
    let mut spare: Option<BufSet> = None; // a set that came back empty at the end of a range
    for (ri, (lo, hi)) in ranges.iter().enumerate() {
        let t = Instant::now();
        let mut lo_b = format!("{lo}\0").into_bytes();
        let mut hi_b = format!("{hi}\0").into_bytes();
        if job.split {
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
            let (got, done) = stmt.fetch(n).map_err(|e| -> BoxError {
                let mut m = format!("{e} (ROWID range {lo}..{hi})");
                if !job.tz_cols.is_empty() && ["ORA-01877", "ORA-01841", "ORA-01805", "ORA-01878", "ORA-01883"].iter().any(|c| m.contains(c)) {
                    m.push_str(&format!(
                        "; column {}: a TIME ZONE value converted to UTC is outside years 1..9999 (Doris cannot hold it)",
                        job.tz_cols.join(", ")
                    ));
                }
                m.into()
            })?;
            busy += t.elapsed().as_secs_f64();
            if got > 0 {
                if full_tx.send((set, got as usize, ri)).is_err() {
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

#[inline]
fn apply_check(c: Check, v: &[u8]) -> Result<(), String> {
    match c {
        Check::None => Ok(()),
        Check::Decimal { int_max, scale } => convert::decimal_fits(v, int_max, scale),
        Check::Int { min, max } => convert::int_fits(v, min, max),
        Check::Bytes(n) if v.len() > n => Err(format!("value is {} UTF-8 bytes, the Doris column holds {n} bytes", v.len())),
        Check::Bytes(_) => Ok(()),
    }
}

fn format_loop(
    job: &Job,
    w: usize,
    ranges: &[(String, String)],
    full_rx: Receiver<(BufSet, usize, usize)>,
    free_tx: SyncSender<BufSet>,
    blk_tx: SyncSender<Msg>,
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
    let visible: Vec<usize> = (0..job.plan.len()).filter(|&c| !job.plan[c].hidden).collect();
    let rid = job.plan.iter().position(|p| p.name == HIDDEN_RID);
    // per column: index of its "is not NULL" flag (LOB columns from --columns *)
    let nn: Vec<Option<usize>> = (0..job.plan.len())
        .map(|c| job.plan.iter().position(|p| p.name == format!("{HIDDEN_NN}{c}")))
        .collect();

    // one SIMD pass per text value finds non-ASCII bytes and every byte that needs handling
    let needles: simd::Needles = if cfg.on_delimiter == OnDelimiter::Quote { [s0, n0, b'"', b'\\'] } else { [s0, n0, s0, s0] };
    let fast: Vec<bool> = job.plan.iter().map(|p| p.kind == Kind::Text && !p.lvc && p.codec.ascii_transparent()).collect();
    let fetch_only = cfg.output == Output::FetchOnly;
    for (set, n, ri) in full_rx {
        if fetch_only {
            rows += n as u64;
            let _ = free_tx.send(set);
            continue;
        }
        // where a bad value sits: its ROWID when we have it, else the row number
        let locate = |r: usize| -> String {
            match rid {
                Some(c) if set.cols[c].ind[r] != -1 => {
                    let cb = &set.cols[c];
                    let p = &job.plan[c];
                    format!("ROWID {} (worker {w})", String::from_utf8_lossy(&cb.data[r * p.width..r * p.width + cb.len[r] as usize]))
                }
                _ => format!("row {} of worker {w}{}", rows + r as u64 + 1, ranges.get(ri).map(|(lo, hi)| format!(", ROWID range {lo}..{hi}")).unwrap_or_default()),
            }
        };
        let t = Instant::now();
        for r in 0..n {
            for (vi, &c) in visible.iter().enumerate() {
                let p = &job.plan[c];
                if vi > 0 {
                    out.extend_from_slice(sep);
                }
                let cb = &set.cols[c];
                if cb.ind[r] == -1 {
                    // EMPTY_CLOB()/EMPTY_BLOB() come back as NULL through the data interface;
                    // the flag column says whether the LOB was really NULL
                    let empty_lob = nn[c].is_some_and(|f| {
                        let fc = &set.cols[f];
                        fc.ind[r] != -1 && fc.data[r * job.plan[f].width..r * job.plan[f].width + fc.len[r] as usize] == [0xC1, 0x02]
                    });
                    if !empty_lob {
                        out.extend_from_slice(b"\\N");
                    }
                    continue;
                }
                let bad = |e: String| -> BoxError { format!("column {}: {e} at {}", p.name, locate(r)).into() };
                let start = out.len();
                match p.kind {
                    Kind::Num => {
                        let off = r * p.width;
                        convert::write_number(&mut out, &cb.data[off..off + cb.len[r] as usize]).map_err(bad)?;
                    }
                    Kind::Text => {
                        let off = r * p.width;
                        let len = cb.len[r] as usize;
                        if fast[c] && simd::clean(&cb.data[off..], len, needles) {
                            // pure ASCII without separator/delimiter/quote bytes: one copy
                            out.extend_from_slice(&cb.data[off..off + len]);
                            apply_check(p.check, &out[start..]).map_err(bad)?;
                            if len == 2 && &out[start..] == b"\\N" {
                                return Err(bad("the text \\N would load as NULL; use --on-delimiter quote".into()));
                            }
                            continue;
                        }
                        let val = if p.lvc {
                            let l = (i32::from_ne_bytes(cb.data[off..off + 4].try_into().unwrap()).max(0) as usize).min(p.width - 4);
                            let mut v = &cb.data[off + 4..off + 4 + l];
                            // ind -2 / the real length, or more than lob_max bytes came back
                            if cb.ind[r] != 0 || l > cfg.lob_max {
                                if !cfg.lob_truncate {
                                    return Err(bad(format!(
                                        "value larger than --lob-max-bytes {} (raise it, or --on-lob-overflow truncate)",
                                        cfg.lob_max
                                    )));
                                }
                                truncated += 1;
                                v = &v[..l.min(cfg.lob_max)];
                                if matches!(p.codec, TextCodec::Utf8 | TextCodec::Cesu8) {
                                    // cut at a character boundary, not inside a UTF-8 sequence
                                    while let Some(&b) = v.last() {
                                        if b & 0xC0 == 0x80 || b >= 0xC0 {
                                            v = &v[..v.len() - 1];
                                            if b >= 0xC0 {
                                                break;
                                            }
                                        } else {
                                            break;
                                        }
                                    }
                                }
                            }
                            v
                        } else {
                            &cb.data[off..off + cb.len[r] as usize]
                        };
                        invalid += convert::write_text(&mut out, val, p.codec, cfg.on_invalid).map_err(bad)? as u64;
                        apply_check(p.check, &out[start..]).map_err(bad)?;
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
                                    return Err(bad(format!(
                                        "value contains the column separator or line delimiter: {:?} \
                                         (use --on-delimiter quote|replace, or another --column-separator/--line-delimiter)",
                                        String::from_utf8_lossy(&out[start..(start + 200).min(out.len())])
                                    )));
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
                        } else if out.len() - start == 2 && &out[start..] == b"\\N" && cfg.on_delimiter != OnDelimiter::Quote {
                            return Err(bad("the text \\N would load as NULL; use --on-delimiter quote".into()));
                        }
                        continue;
                    }
                    Kind::Date => {
                        let off = r * 7;
                        convert::write_date(&mut out, &cb.data[off..off + 7]).map_err(bad)?;
                    }
                    Kind::Ts => {
                        let dt = cb.dts.as_ref().unwrap().ptrs[r];
                        let parts = oci::datetime_parts(job.env.h, err.0, dt)?;
                        let parts = if p.utc {
                            convert::to_utc(parts, oci::datetime_tz_offset(job.env.h, err.0, dt)?)
                        } else {
                            let (y, mo, d, h, mi, s, ns) = parts;
                            (y as i32, mo, d, h, mi, s, ns)
                        };
                        convert::write_timestamp(&mut out, parts).map_err(bad)?;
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
                apply_check(p.check, &out[start..]).map_err(bad)?;
            }
            out.extend_from_slice(nl);
            if out.len() >= block {
                bytes += out.len() as u64;
                let next = rec_rx.try_recv().unwrap_or_else(|_| new_block());
                if blk_tx.send(Msg::Data(std::mem::replace(&mut out, next))).is_err() {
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
        blk_tx.send(Msg::Data(out)).map_err(|_| "output stopped")?;
    }
    blk_tx.send(Msg::End).map_err(|_| "output stopped")?;
    if truncated > 0 {
        eprintln!("warning: {truncated} LOB/LONG values truncated to --lob-max-bytes {}", cfg.lob_max);
    }
    Ok((rows, bytes, invalid, busy, Instant::now()))
}

type SinkResult = Result<(u64, Instant, Option<i64>), BoxError>;

enum Encoder {
    None,
    Lz4(lz4_flex::frame::FrameEncoder<Vec<u8>>),
    Zstd(zstd::stream::write::Encoder<'static, Vec<u8>>),
}

impl Encoder {
    fn new(c: Compress) -> std::io::Result<Encoder> {
        Ok(match c {
            Compress::None => Encoder::None,
            Compress::Lz4 => Encoder::Lz4(lz4_flex::frame::FrameEncoder::new(Vec::with_capacity(1 << 20))),
            Compress::Zstd => Encoder::Zstd(zstd::stream::write::Encoder::new(Vec::with_capacity(1 << 20), 1)?),
        })
    }
}

fn sink_loop(output: Output, compress: Compress, session: Option<doris::Session>, w: usize, blk_rx: Receiver<Msg>, rec_tx: SyncSender<Vec<u8>>) -> SinkResult {
    let mut ended = false;
    let recycle = |mut b: Vec<u8>| {
        b.clear();
        let _ = rec_tx.try_send(b);
    };
    let aborted = || -> BoxError { "output aborted because the reader stopped".into() };
    match output {
        Output::Null | Output::FetchOnly => {
            for m in blk_rx {
                match m {
                    Msg::Data(b) => recycle(b),
                    Msg::End => ended = true,
                }
            }
            if !ended {
                return Err(aborted());
            }
            Ok((0, Instant::now(), None))
        }
        Output::Csv(prefix) => {
            use std::io::Write;
            let path = format!("{prefix}.{w}.csv");
            let mut f = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(&path)?);
            for m in blk_rx {
                match m {
                    Msg::Data(b) => {
                        f.write_all(&b)?;
                        recycle(b);
                    }
                    Msg::End => ended = true,
                }
            }
            if !ended {
                drop(f);
                let _ = std::fs::remove_file(&path);
                return Err(aborted());
            }
            f.flush()?;
            Ok((0, Instant::now(), None))
        }
        Output::Doris => {
            use std::io::Write;
            let mut s = session.expect("doris session");
            // optional body compression: one stream per load, compressed bytes go out as they come
            let mut enc = Encoder::new(compress)?;
            for m in blk_rx {
                match m {
                    Msg::Data(b) => {
                        match &mut enc {
                            Encoder::None => s.send(&b)?,
                            Encoder::Lz4(e) => {
                                e.write_all(&b)?;
                                s.send(e.get_ref())?;
                                e.get_mut().clear();
                            }
                            Encoder::Zstd(e) => {
                                e.write_all(&b)?;
                                s.send(e.get_ref())?;
                                e.get_mut().clear();
                            }
                        }
                        recycle(b);
                    }
                    Msg::End => ended = true,
                }
            }
            if !ended {
                // drop the connection without the final chunk: Doris aborts the transaction
                drop(s);
                return Err(aborted());
            }
            match enc {
                Encoder::None => {}
                Encoder::Lz4(e) => s.send(&e.finish().map_err(|e| format!("lz4: {e}"))?)?,
                Encoder::Zstd(e) => s.send(&e.finish()?)?,
            }
            let v = s.finish()?;
            let at = Instant::now();
            if std::env::var_os("DEBUG").is_some() {
                eprintln!("worker {w}: {v}");
            }
            Ok((v["NumberLoadedRows"].as_u64().unwrap_or(0), at, v["TxnId"].as_i64()))
        }
    }
}
