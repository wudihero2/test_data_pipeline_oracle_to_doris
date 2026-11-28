//! `--fast`: every trick at once, stages overlapped instead of timed one by one.
//!
//! * Oracle work split by ROWID ranges taken from DBA_EXTENTS. Each query scans only its own
//!   extents; `id BETWEEN` makes every worker run a full table scan.
//! * More chunks than workers (CHUNKS_PER_WORKER, default 4) in a shared queue, so a slow
//!   worker doesn't hold up the end of the run.
//! * Each worker runs three threads connected by bounded channels:
//!     fetch (Oracle round trips + decode) -> format (CSV, optional lz4/gzip) -> HTTP body
//!   and sends one chunked Stream Load, so Doris parses and writes while Oracle is still
//!   being read.
//! * Compression is off by default (COMPRESS=none|lz4|gz). On a local network compressing
//!   costs more than it saves.
//! * Oracle SDU raised to 2 MB (SDU env) so fewer, larger packets.
//! * NUMBER columns are written from Oracle's decimal digits (exact, no f64 round trip);
//!   ints use itoa; timestamps are formatted by hand.
//!
//! Stage times here are busy time per stage summed over threads. They overlap, so they do
//! not add up to total_s.
use std::io::{Read, Write as _};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::Instant;

use flate2::Compression;
use flate2::write::GzEncoder;
use oracledb::{Connection, OracleNumber, OracleTimestamp, Row};

use crate::{BoxError, Settings, Timer, connect, env_or};

const RANGES_SQL: &str = "\
SELECT ROWIDTOCHAR(DBMS_ROWID.ROWID_CREATE(1, o.data_object_id, e.relative_fno, e.block_id, 0)),
       ROWIDTOCHAR(DBMS_ROWID.ROWID_CREATE(1, o.data_object_id, e.relative_fno, e.block_id + e.blocks - 1, 32767)),
       e.relative_fno, e.blocks
FROM sys.dba_extents e
JOIN sys.dba_objects o ON o.owner = e.owner AND o.object_name = e.segment_name AND o.object_type = 'TABLE'
WHERE e.owner = USER AND e.segment_name = 'BENCH_WIDE'
ORDER BY e.relative_fno, e.block_id";
const QUERY: &str = "SELECT /*+ NO_PARALLEL */ * FROM bench_wide WHERE ROWID BETWEEN CHARTOROWID(:lo) AND CHARTOROWID(:hi)";
const FETCH_BATCH: usize = 2000; // rows per message fetch -> format
const BODY_CHUNK: usize = 1 << 20; // bytes per message format -> HTTP

#[derive(Clone, Copy)]
enum Kind {
    Num,
    Str,
    Ts,
}

#[derive(Clone, Copy, PartialEq)]
enum Compress {
    None,
    Lz4,
    Gz,
}

/// Oracle extents grouped into `n` contiguous ROWID ranges with about equal block counts.
pub fn rowid_ranges(s: &Settings, n: usize) -> Result<Vec<(String, String)>, BoxError> {
    let conn = connect(s)?;
    let mut ext: Vec<(String, String, i64, i64)> = Vec::new();
    for row in conn.query(RANGES_SQL, &[])? {
        let row = row?;
        ext.push((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?));
    }
    if ext.is_empty() {
        return Err("no extents found for BENCH_WIDE (grant SELECT on sys.dba_extents/dba_objects)".into());
    }
    let total: i64 = ext.iter().map(|e| e.3).sum();
    let target = (total as f64 / n as f64).ceil() as i64;
    let mut out = Vec::new();
    let (mut start, mut acc) = (0usize, 0i64);
    for i in 0..ext.len() {
        acc += ext[i].3;
        let file_change = i + 1 < ext.len() && ext[i + 1].2 != ext[i].2;
        if acc >= target || file_change || i + 1 == ext.len() {
            out.push((ext[start].0.clone(), ext[i].1.clone()));
            start = i + 1;
            acc = 0;
        }
    }
    Ok(out)
}

/// HTTP/1.1 PUT with chunked transfer encoding, one HTTP chunk per channel message (~1 MB).
/// reqwest's blocking Body cuts a Read body into 8 KB chunks; Doris then handles ~70k tiny
/// chunks per load, which made its tail latency 2-3x worse and bimodal.
fn chunked_put(url: &str, headers: &[(String, String)], rx: Receiver<Vec<u8>>) -> Result<serde_json::Value, BoxError> {
    use std::io::{BufRead, BufReader};
    let rest = url.strip_prefix("http://").ok_or("DORIS_LOAD_URL must be http://")?;
    let (hostport, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let mut sock = std::net::TcpStream::connect(hostport)?;
    sock.set_nodelay(true)?;
    let mut head = format!(
        "PUT {path} HTTP/1.1\r\nHost: {hostport}\r\nAuthorization: Basic cm9vdDo=\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n"
    );
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    sock.write_all(head.as_bytes())?;
    for chunk in rx {
        if chunk.is_empty() {
            continue;
        }
        sock.write_all(format!("{:x}\r\n", chunk.len()).as_bytes())?;
        sock.write_all(&chunk)?;
        sock.write_all(b"\r\n")?;
    }
    sock.write_all(b"0\r\n\r\n")?;
    // response: status line, headers, then body (Content-Length or chunked or until close)
    let mut r = BufReader::new(sock);
    let mut line = String::new();
    let (mut clen, mut chunked) = (None, false);
    r.read_line(&mut line)?;
    if !line.contains(" 200 ") {
        return Err(format!("stream load HTTP error: {}", line.trim()).into());
    }
    loop {
        line.clear();
        r.read_line(&mut line)?;
        let l = line.trim();
        if l.is_empty() {
            break;
        }
        let lower = l.to_ascii_lowercase();
        if let Some(v) = lower.strip_prefix("content-length:") {
            clen = v.trim().parse::<usize>().ok();
        } else if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
            chunked = true;
        }
    }
    let mut body = Vec::new();
    if chunked {
        loop {
            line.clear();
            r.read_line(&mut line)?;
            let n = usize::from_str_radix(line.trim(), 16)?;
            if n == 0 {
                break;
            }
            let start = body.len();
            body.resize(start + n + 2, 0);
            r.read_exact(&mut body[start..])?;
            body.truncate(start + n);
        }
    } else if let Some(n) = clen {
        body.resize(n, 0);
        r.read_exact(&mut body)?;
    } else {
        r.read_to_end(&mut body)?;
    }
    Ok(serde_json::from_slice(&body)?)
}

/// Forwards compressed (or raw) bytes into the body channel in BODY_CHUNK pieces.
struct ChanWriter {
    tx: SyncSender<Vec<u8>>,
    buf: Vec<u8>,
    sent: usize,
}

impl std::io::Write for ChanWriter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(b);
        if self.buf.len() >= BODY_CHUNK {
            self.flush()?;
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        if !self.buf.is_empty() {
            self.sent += self.buf.len();
            let v = std::mem::replace(&mut self.buf, Vec::with_capacity(BODY_CHUNK + 4096));
            self.tx.send(v).map_err(|_| std::io::Error::other("http body closed"))?;
        }
        Ok(())
    }
}

enum Sink {
    Raw(ChanWriter),
    Lz4(lz4_flex::frame::FrameEncoder<ChanWriter>),
    Gz(GzEncoder<ChanWriter>),
}

impl Sink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<()> {
        match self {
            Sink::Raw(w) => w.write_all(b),
            Sink::Lz4(w) => w.write_all(b),
            Sink::Gz(w) => w.write_all(b),
        }
    }
    fn finish(self) -> Result<usize, BoxError> {
        let mut w = match self {
            Sink::Raw(w) => w,
            Sink::Lz4(w) => w.finish()?,
            Sink::Gz(w) => w.finish()?,
        };
        w.flush()?;
        Ok(w.sent)
    }
}

#[inline]
fn push2(buf: &mut Vec<u8>, v: u32) {
    buf.push(b'0' + (v / 10) as u8);
    buf.push(b'0' + (v % 10) as u8);
}

// Same text as Python's str(datetime): fraction only when non-zero, microsecond precision.
#[inline]
fn write_ts(buf: &mut Vec<u8>, t: &OracleTimestamp) {
    let y = t.year() as u32;
    push2(buf, y / 100);
    push2(buf, y % 100);
    buf.push(b'-');
    push2(buf, t.month() as u32);
    buf.push(b'-');
    push2(buf, t.day() as u32);
    buf.push(b' ');
    push2(buf, t.hour() as u32);
    buf.push(b':');
    push2(buf, t.minute() as u32);
    buf.push(b':');
    push2(buf, t.second() as u32);
    let us = t.nanoseconds() / 1000;
    if us > 0 {
        buf.push(b'.');
        let mut tmp = [b'0'; 6];
        let mut v = us;
        for i in (0..6).rev() {
            tmp[i] = b'0' + (v % 10) as u8;
            v /= 10;
        }
        buf.extend_from_slice(&tmp);
    }
}

/// Adapter so `write!` on OracleNumber's Display goes straight into the byte buffer.
struct VecFmt<'a>(&'a mut Vec<u8>);
impl std::fmt::Write for VecFmt<'_> {
    #[inline]
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

fn format_rows(rows: &[Row], kinds: &[Kind], int_cols: &[bool], out: &mut Vec<u8>) -> Result<(), BoxError> {
    use std::fmt::Write as _;
    let mut ib = itoa::Buffer::new();
    for row in rows {
        for (i, k) in kinds.iter().enumerate() {
            if i > 0 {
                out.push(1);
            }
            match k {
                Kind::Num if int_cols[i] => match row.get::<Option<i64>>(i)? {
                    Some(v) => out.extend_from_slice(ib.format(v).as_bytes()),
                    None => out.extend_from_slice(b"\\N"),
                },
                Kind::Num => match row.get::<Option<OracleNumber>>(i)? {
                    Some(v) => {
                        let _ = write!(VecFmt(out), "{v}");
                    }
                    None => out.extend_from_slice(b"\\N"),
                },
                Kind::Str => match row.get::<Option<&str>>(i)? {
                    Some(v) => out.extend_from_slice(v.as_bytes()),
                    None => out.extend_from_slice(b"\\N"),
                },
                Kind::Ts => match row.get::<Option<OracleTimestamp>>(i)? {
                    Some(v) => write_ts(out, &v),
                    None => out.extend_from_slice(b"\\N"),
                },
            }
        }
        out.push(b'\n');
    }
    Ok(())
}

#[derive(Default)]
struct Stats {
    transform: f64,
    compress: f64,
    rows: usize,
    csv: usize,
    body: usize,
}

/// Fetch thread: runs queued ROWID-range queries on one connection, ships row batches.
fn fetch_loop(
    conn: &Connection,
    s: &Settings,
    queue: &Mutex<Vec<(String, String)>>,
    tx: SyncSender<Vec<Row>>,
    kinds_tx: SyncSender<(Vec<Kind>, Vec<bool>)>,
) -> Result<f64, BoxError> {
    let mut read = 0.0;
    let mut kinds_tx = Some(kinds_tx);
    let stmt_size = s.array_size;
    loop {
        let Some((lo, hi)) = queue.lock().unwrap().pop() else { break };
        let t0 = Instant::now();
        let stmt = conn.statement(QUERY)?.prefetch_rows(stmt_size).fetch_array_size(stmt_size).build()?;
        let mut cur = stmt.query(&[&lo, &hi])?;
        if let Some(ktx) = kinds_tx.take() {
            let mut kinds = Vec::new();
            let mut ints = Vec::new();
            for c in cur.columns() {
                let ty = c.data_type();
                if ty.starts_with("NUMBER") {
                    kinds.push(Kind::Num);
                    ints.push(c.scale() <= 0 && c.precision() > 0 && c.precision() <= 18);
                } else if ty.starts_with("DATE") || ty.starts_with("TIMESTAMP") {
                    kinds.push(Kind::Ts);
                    ints.push(false);
                } else {
                    kinds.push(Kind::Str);
                    ints.push(false);
                }
            }
            let _ = ktx.send((kinds, ints));
        }
        read += t0.elapsed().as_secs_f64();
        let mut done = false;
        while !done {
            let tb = Instant::now();
            let mut batch = Vec::with_capacity(FETCH_BATCH);
            while batch.len() < FETCH_BATCH {
                match cur.next() {
                    Some(r) => batch.push(r?),
                    None => {
                        done = true;
                        break;
                    }
                }
            }
            read += tb.elapsed().as_secs_f64();
            if !batch.is_empty() {
                tx.send(batch)?;
            }
        }
    }
    Ok(read)
}

pub fn worker(
    s: &Settings,
    queue: &Mutex<Vec<(String, String)>>,
    label: &str,
) -> Result<Timer, BoxError> {
    let compress = match env_or("COMPRESS", "none").as_str() {
        "lz4" => Compress::Lz4,
        "gz" | "gzip" => Compress::Gz,
        _ => Compress::None,
    };
    let mut t = Timer::default();
    let t0 = Instant::now();
    let conn = connect(s)?;
    t.connect = t0.elapsed().as_secs_f64();

    let (row_tx, row_rx) = sync_channel::<Vec<Row>>(8);
    let (kinds_tx, kinds_rx) = sync_channel::<(Vec<Kind>, Vec<bool>)>(1);
    let (body_tx, body_rx) = sync_channel::<Vec<u8>>(8);

    let mut headers = vec![
        ("label".to_string(), label.to_string()),
        ("format".into(), "csv".into()),
        ("column_separator".into(), "\\x01".into()),
        ("line_delimiter".into(), "\\n".into()),
    ];
    // EXTRA_HEADERS="k:v,k:v" e.g. load_to_single_tablet:true
    for kv in env_or("EXTRA_HEADERS", "").split(',').filter(|x| !x.is_empty()) {
        if let Some((k, v)) = kv.split_once(':') {
            headers.push((k.trim().into(), v.trim().into()));
        }
    }
    match compress {
        Compress::Lz4 => headers.push(("compress_type".into(), "lz4".into())),
        Compress::Gz => headers.push(("compress_type".into(), "gz".into())),
        Compress::None => {}
    }
    let url = s.load_url.clone();

    let (stats, read, load_tail, loaded) = std::thread::scope(|sc| -> Result<_, BoxError> {
        let null_sink = env_or("SINK", "doris") == "null";
        let http = sc.spawn(move || -> Result<(serde_json::Value, Instant), BoxError> {
            if null_sink {
                // measure the Oracle side alone: drain the body, never talk to Doris
                for _ in body_rx {}
                return Ok((serde_json::json!({"Status": "Success", "NumberLoadedRows": 0}), Instant::now()));
            }
            let v = chunked_put(&url, &headers, body_rx)?;
            Ok((v, Instant::now()))
        });
        let fmt = sc.spawn(move || -> Result<(Stats, Instant), BoxError> {
            let mut st = Stats::default();
            let w = ChanWriter { tx: body_tx, buf: Vec::with_capacity(BODY_CHUNK + 4096), sent: 0 };
            let mut sink = match compress {
                Compress::None => Sink::Raw(w),
                Compress::Lz4 => Sink::Lz4(lz4_flex::frame::FrameEncoder::new(w)),
                Compress::Gz => Sink::Gz(GzEncoder::new(w, Compression::new(s.gzip_level.max(1)))),
            };
            let Ok((kinds, ints)) = kinds_rx.recv() else {
                sink.finish()?;
                return Ok((st, Instant::now()));
            };
            let mut csv = Vec::with_capacity(BODY_CHUNK * 2);
            for rows in row_rx {
                let a = Instant::now();
                csv.clear();
                format_rows(&rows, &kinds, &ints, &mut csv)?;
                st.rows += rows.len();
                drop(rows);
                let b = Instant::now();
                st.transform += (b - a).as_secs_f64();
                st.csv += csv.len();
                sink.write(&csv)?;
                if compress != Compress::None {
                    st.compress += b.elapsed().as_secs_f64();
                }
            }
            st.body = sink.finish()?;
            Ok((st, Instant::now()))
        });
        let read = fetch_loop(&conn, s, queue, row_tx, kinds_tx);
        let (st, body_done) = fmt.join().expect("format thread panicked")?;
        let read = read?;
        let (resp, resp_at) = http.join().expect("http thread panicked")?;
        if resp["Status"] != "Success" {
            return Err(format!("stream load failed: {resp}").into());
        }
        if std::env::var("DEBUG").is_ok() {
            eprintln!("{label} tail={:.3}s {}", resp_at.saturating_duration_since(body_done).as_secs_f64(),
                ["LoadTimeMs", "BeginTxnTimeMs", "StreamLoadPutTimeMs", "ReadDataTimeMs", "WriteDataTimeMs", "ReceiveDataTimeMs", "CommitAndPublishTimeMs"]
                    .iter().map(|k| format!("{k}={}", resp[*k])).collect::<Vec<_>>().join(" "));
        }
        let loaded = resp["NumberLoadedRows"].as_u64().unwrap_or(0);
        let tail = resp_at.saturating_duration_since(body_done).as_secs_f64();
        Ok((st, read, tail, loaded))
    })?;

    t.read = read;
    t.transform = stats.transform;
    t.compress = stats.compress;
    t.load = load_tail;
    t.rows_read = stats.rows;
    t.rows_loaded = loaded;
    t.loads = 1;
    t.csv_bytes = stats.csv;
    t.gz_bytes = stats.body;
    Ok(t)
}
