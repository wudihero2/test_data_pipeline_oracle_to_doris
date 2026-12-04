//! Command line (shared by ora2doris and the ora2doris-ref comparison binary).
use crate::convert::{OnInvalid, TextCodec};

pub const USAGE: &str = "\
ora2doris: Oracle (OCI thick mode) -> CSV -> Doris Stream Load

Source (Oracle):
  --dsn DSN                 host:port/service, TNS alias or (DESCRIPTION=...)     [env ORA_DSN]
  --user USER               [env ORA_USER]
  --password PW             [env ORA_PASSWORD]
  --table [OWNER.]TABLE     table to copy; enables ROWID-range parallelism
  --columns LIST            select list (default *); expressions allowed
  --where COND              extra filter
  --sql SQL                 full query instead of --table (no splitting, one worker)
  --workers N               parallel sessions / stream loads (default 4)
  --chunks-per-worker N     ROWID ranges per worker (default 4)
  --array-size N            rows per OCI fetch round trip (default 5000: each fetch costs one network
                            round trip; 256 keeps buffers in CPU cache when Oracle is on the same host)
  --prefetch N              rows returned with the execute round trip (default 0)
  --sdu BYTES               Oracle Net packet size asked for (default 65535: -7% client CPU,
                            -8% time vs the 8 KB default; the server may negotiate it down).
                            Applied when --dsn is host:port/service; 0 = leave the DSN alone

Text / encodings:
  --client-charset CS       OCI client charset (Oracle name). 'db' (default) = the database
                            charset, so CHAR/VARCHAR2/CLOB/LONG bytes arrive untouched (no
                            Oracle conversion). Any other value makes Oracle convert to it
  --nchar-charset CS        client charset for NCHAR/NVARCHAR2/NCLOB (default AL32UTF8)
  --list-encodings          print the accepted --encoding names and exit
  --encoding ENC            how to decode CHAR/VARCHAR2/RAW bytes: big5 (= cp950), big5-hkscs, gbk, gb18030,
                            shift_jis, euc-kr, utf-8, windows-1252, hex ... (default: from
                            the db charset; required when it is US7ASCII/WE8ISO8859P1 holding
                            other bytes)
  --col-encoding COL=ENC    per-column override, repeatable (e.g. ADDR=gbk, BLOB_ID=hex)
  --on-invalid replace|error   undecodable bytes: U+FFFD + count (default) or fail
  --eudc-map FILE           造字 table for big5/cp950: lines 'FA40 U+2A6D6' (default: Windows
                            PUA U+E000.. so the original code stays recoverable)

Target (Doris):
  --doris-url URL[,URL..]   http://BE:8040/api/DB/TABLE/_stream_load (FE:8030 is followed);
                            several BEs: comma list or repeat the flag, worker w uses URL w % n
                            [env DORIS_URL]
  --doris-user U            (default root)  [env DORIS_USER]
  --doris-password P        [env DORIS_PASSWORD]
  --label PREFIX            label prefix; worker i uses PREFIX_i. Same prefix on retry =
                            already-loaded workers are skipped (idempotent)
  --header K:V              extra stream load header, repeatable
  --column-separator S      default \\x01
  --line-delimiter S        default \\n
  --on-delimiter error|replace|quote
                            text containing a separator: fail (default), replace it by ' ', or
                            quote the field (Doris enclose:\" escape:\\, needs Doris 2.1+)
  --lob-max-bytes N         max bytes per CLOB/NCLOB/BLOB/LONG/LONG RAW value (default 1048576)
  --on-lob-overflow error|truncate   value larger than --lob-max-bytes (default error)
  --fetch-buffer-mb N       memory per fetch buffer set, 3 sets per worker (default 64); lowers
                            the rows per fetch for wide/LOB rows
  --doris-fe URL            http://FE:8030: read the target schema before loading. Columns
                            are matched by name and every column is checked for lossless
                            conversion (plan errors stop the job before any data moves)
                            [env DORIS_FE; default: --doris-url when it points at the FE]
  --length-check plan|value text length vs Doris VARCHAR(n): refuse at plan time when the
                            source type could exceed n bytes (default), or check each value
  --tz utc|keep             TIMESTAMP WITH [LOCAL] TIME ZONE: convert to UTC (default) or
                            write the value's own local time
  --no-schema-check         load without --doris-fe: no plan/value checks, columns by
                            position (not recommended; --doris-fe is required otherwise)
  --no-atomic               let each worker commit on its own (default: two-phase commit,
                            all workers commit together or nothing is visible)
  --output doris|null|csv:PREFIX   null = read Oracle only; csv = write PREFIX.<worker>.csv
  --block-size BYTES        HTTP chunk size (default 1048576)
  --compress none|lz4|zstd  compress the stream-load body (compress_type header); for slow
                            links between this host and Doris (default none)
";

#[derive(Clone)]
pub struct Config {
    pub dsn: String,
    pub user: String,
    pub password: String,
    pub table: Option<String>,
    pub columns: String,
    pub filter: Option<String>,
    pub sql: Option<String>,
    pub workers: usize,
    pub chunks_per_worker: usize,
    pub array_size: usize,
    pub prefetch: u32,
    pub sdu: usize,
    pub client_charset: String,
    pub encoding: Option<String>,
    pub col_encoding: Vec<(String, String)>,
    pub on_invalid: OnInvalid,
    pub eudc_map: Option<String>,
    /// first of `doris_urls` (db/table, FE detection, 2PC)
    pub doris_url: String,
    /// every stream-load URL; worker w loads through doris_urls[w % n] (several BEs)
    pub doris_urls: Vec<String>,
    pub doris_user: String,
    pub doris_password: String,
    pub label: String,
    pub headers: Vec<(String, String)>,
    pub col_sep: Vec<u8>,
    pub line_delim: Vec<u8>,
    pub on_delimiter: OnDelimiter,
    pub nchar_charset: String,
    pub lob_max: usize,
    pub lob_truncate: bool,
    pub fetch_buffer_mb: usize,
    pub output: Output,
    pub block_size: usize,
    pub compress: Compress,
    pub doris_fe: Option<String>,
    pub length_check_plan: bool,
    pub tz_utc: bool,
    pub atomic: bool,
    pub no_schema_check: bool,
    /// split a --table read into ROWID ranges (false: one plain query, e.g. an indexed --where)
    pub split: bool,
    /// no progress lines on stderr (library callers)
    pub quiet: bool,
    /// with --columns *: only these table columns, in this order (library callers)
    pub pick: Option<Vec<String>>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Compress {
    None,
    /// LZ4 frame format (Doris compress_type LZ4FRAME)
    Lz4,
    /// zstd level 1 (Doris compress_type zstd)
    Zstd,
}

#[derive(Clone, Copy, PartialEq)]
pub enum OnDelimiter {
    Error,
    Replace,
    Quote,
}

#[derive(Clone, PartialEq)]
pub enum Output {
    Doris,
    Null,
    /// diagnostics: fetch only, buffers are returned unformatted
    FetchOnly,
    Csv(String),
}

/// "\x01" / "\t" / "\n" / "|" -> bytes (same escapes Doris accepts).
pub fn unescape(s: &str) -> Result<Vec<u8>, String> {
    let b = s.as_bytes();
    let mut o = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            match b[i + 1] {
                b'n' => (o.push(b'\n'), i += 2).1,
                b't' => (o.push(b'\t'), i += 2).1,
                b'r' => (o.push(b'\r'), i += 2).1,
                b'\\' => (o.push(b'\\'), i += 2).1,
                b'x' if i + 3 < b.len() => {
                    let h = std::str::from_utf8(&b[i + 2..i + 4]).map_err(|_| format!("bad escape in {s}"))?;
                    o.push(u8::from_str_radix(h, 16).map_err(|_| format!("bad escape in {s}"))?);
                    i += 4;
                }
                _ => return Err(format!("bad escape in {s}")),
            }
        } else {
            o.push(b[i]);
            i += 1;
        }
    }
    if o.is_empty() {
        return Err("empty separator".into());
    }
    Ok(o)
}

/// Doris header form of a separator: printable stays, others become \xHH.
pub fn escape_for_doris(b: &[u8]) -> String {
    b.iter()
        .map(|&c| if c.is_ascii_graphic() && c != b'\\' { (c as char).to_string() } else { format!("\\x{c:02x}") })
        .collect()
}

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

impl Config {
    pub fn from_args() -> Result<Config, String> {
        Self::parse(std::env::args_os().skip(1))
    }

    /// Parses ora2doris options (without the program name). Loads the cp950 table, so call it
    /// once per process.
    pub fn parse<I>(args: I) -> Result<Config, String>
    where
        I: IntoIterator,
        I::Item: Into<std::ffi::OsString>,
    {
        use lexopt::prelude::*;
        let mut c = Config {
            dsn: env("ORA_DSN").unwrap_or_default(),
            user: env("ORA_USER").unwrap_or_default(),
            password: env("ORA_PASSWORD").unwrap_or_default(),
            table: None,
            columns: "*".into(),
            filter: None,
            sql: None,
            workers: 4,
            chunks_per_worker: 4,
            array_size: 5000,
            prefetch: 0,
            sdu: 65535,
            client_charset: "db".into(),
            encoding: None,
            col_encoding: Vec::new(),
            on_invalid: OnInvalid::Replace,
            eudc_map: None,
            doris_url: env("DORIS_URL").unwrap_or_default(),
            doris_urls: Vec::new(),
            doris_user: env("DORIS_USER").unwrap_or_else(|| "root".into()),
            doris_password: env("DORIS_PASSWORD").unwrap_or_default(),
            label: String::new(),
            headers: Vec::new(),
            col_sep: vec![1],
            line_delim: vec![b'\n'],
            on_delimiter: OnDelimiter::Error,
            nchar_charset: "AL32UTF8".into(),
            lob_max: 1 << 20,
            lob_truncate: false,
            fetch_buffer_mb: 64,
            output: Output::Doris,
            block_size: 1 << 20,
            compress: Compress::None,
            doris_fe: env("DORIS_FE"),
            length_check_plan: true,
            tz_utc: true,
            atomic: true,
            no_schema_check: false,
            split: true,
            quiet: false,
            pick: None,
        };
        let mut p = lexopt::Parser::from_args(args);
        let e = |x: lexopt::Error| x.to_string();
        let num = |v: std::ffi::OsString| -> Result<usize, String> {
            v.string().map_err(|x| x.to_string())?.parse::<usize>().map_err(|x| x.to_string())
        };
        while let Some(arg) = p.next().map_err(e)? {
            let key = match arg {
                Long(k) => k.to_string(),
                Short(k) => k.to_string(),
                a => return Err(a.unexpected().to_string()),
            };
            let mut val = || -> Result<String, String> { p.value().map_err(e)?.string().map_err(|x| x.to_string()) };
            match key.as_str() {
                "dsn" => c.dsn = val()?,
                "user" => c.user = val()?,
                "password" => c.password = val()?,
                "table" => c.table = Some(val()?),
                "columns" => c.columns = val()?,
                "where" => c.filter = Some(val()?),
                "sql" => c.sql = Some(val()?),
                "workers" => c.workers = num(val()?.into())?.max(1),
                "chunks-per-worker" => c.chunks_per_worker = num(val()?.into())?.max(1),
                "array-size" => c.array_size = num(val()?.into())?.clamp(1, 100_000),
                "prefetch" => c.prefetch = num(val()?.into())? as u32,
                "sdu" => c.sdu = num(val()?.into())?,
                "client-charset" => c.client_charset = val()?,
                "encoding" => c.encoding = Some(val()?),
                "col-encoding" => {
                    let v = val()?;
                    let (k, enc) = v.split_once('=').ok_or("--col-encoding expects COL=ENC")?;
                    TextCodec::parse(enc)?;
                    c.col_encoding.push((k.trim().to_ascii_uppercase(), enc.trim().to_string()));
                }
                "on-invalid" => {
                    c.on_invalid = match val()?.as_str() {
                        "replace" => OnInvalid::Replace,
                        "error" => OnInvalid::Error,
                        v => return Err(format!("--on-invalid: {v}")),
                    }
                }
                "eudc-map" => c.eudc_map = Some(val()?),
                "doris-url" => c.doris_urls.extend(val()?.split(',').map(|u| u.trim().to_string()).filter(|u| !u.is_empty())),
                "doris-user" => c.doris_user = val()?,
                "doris-password" => c.doris_password = val()?,
                "label" => c.label = val()?,
                "header" => {
                    let v = val()?;
                    let (k, x) = v.split_once(':').ok_or("--header expects K:V")?;
                    c.headers.push((k.trim().into(), x.trim().into()));
                }
                "column-separator" => c.col_sep = unescape(&val()?)?,
                "line-delimiter" => c.line_delim = unescape(&val()?)?,
                "on-delimiter" => {
                    c.on_delimiter = match val()?.as_str() {
                        "error" => OnDelimiter::Error,
                        "replace" => OnDelimiter::Replace,
                        "quote" => OnDelimiter::Quote,
                        v => return Err(format!("--on-delimiter: {v}")),
                    }
                }
                "nchar-charset" => c.nchar_charset = val()?,
                "lob-max-bytes" => c.lob_max = num(val()?.into())?.clamp(1, (1 << 31) - 16),
                "on-lob-overflow" => c.lob_truncate = val()? == "truncate",
                "fetch-buffer-mb" => c.fetch_buffer_mb = num(val()?.into())?.max(1),
                "list-encodings" => {
                    print!("{}", crate::convert::ENCODINGS_HELP);
                    std::process::exit(0);
                }
                "output" => {
                    let v = val()?;
                    c.output = match v.as_str() {
                        "doris" => Output::Doris,
                        "null" => Output::Null,
                        "fetch-only" => Output::FetchOnly,
                        _ => match v.strip_prefix("csv:") {
                            Some(p) => Output::Csv(p.into()),
                            None => return Err(format!("--output: {v}")),
                        },
                    }
                }
                "block-size" => c.block_size = num(val()?.into())?.max(4096),
                "compress" => {
                    c.compress = match val()?.as_str() {
                        "none" => Compress::None,
                        "lz4" => Compress::Lz4,
                        "zstd" => Compress::Zstd,
                        x => return Err(format!("--compress {x}: expected none, lz4 or zstd").into()),
                    }
                }
                "doris-fe" => c.doris_fe = Some(val()?.trim_end_matches('/').to_string()),
                "length-check" => {
                    c.length_check_plan = match val()?.as_str() {
                        "plan" => true,
                        "value" => false,
                        v => return Err(format!("--length-check: {v}")),
                    }
                }
                "tz" => {
                    c.tz_utc = match val()?.as_str() {
                        "utc" => true,
                        "keep" => false,
                        v => return Err(format!("--tz: {v}")),
                    }
                }
                "no-atomic" => c.atomic = false,
                "no-schema-check" => c.no_schema_check = true,
                "help" | "h" => {
                    print!("{USAGE}");
                    std::process::exit(0);
                }
                k => return Err(format!("unknown option --{k}")),
            }
        }
        if c.dsn.is_empty() || c.user.is_empty() {
            return Err("--dsn and --user are required".into());
        }
        if c.table.is_none() == c.sql.is_none() {
            return Err("give exactly one of --table or --sql".into());
        }
        if c.sql.is_some() {
            c.workers = 1;
        }
        if c.doris_urls.is_empty() && !c.doris_url.is_empty() {
            c.doris_urls = c.doris_url.split(',').map(|u| u.trim().to_string()).filter(|u| !u.is_empty()).collect();
        }
        c.doris_url = c.doris_urls.first().cloned().unwrap_or_default();
        // every URL must name the same database and table
        if c.doris_urls.len() > 1 {
            let first = crate::doris::split_load_url(&c.doris_url).map_err(|e| e.to_string())?;
            for u in &c.doris_urls[1..] {
                let o = crate::doris::split_load_url(u).map_err(|e| e.to_string())?;
                if (&o.1, &o.2) != (&first.1, &first.2) {
                    return Err(format!("--doris-url {u}: every URL must load {}.{}", first.1, first.2).into());
                }
            }
        }
        if c.output == Output::Doris && c.doris_url.is_empty() {
            return Err("--doris-url is required (or --output null|csv:PREFIX)".into());
        }
        crate::convert::init_cp950(c.eudc_map.as_deref())?;
        if c.doris_fe.is_none() && c.doris_url.contains(":8030/") {
            if let Ok((base, _, _)) = crate::doris::split_load_url(&c.doris_url) {
                c.doris_fe = Some(base);
            }
        }
        if c.label.is_empty() {
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
            c.label = format!("ora2doris_{}_{}", t.as_millis(), std::process::id());
        }
        Ok(c)
    }

    /// The DSN handed to OCI: EZConnect `[//]host[:port]/service` becomes a descriptor with the
    /// requested SDU; TNS aliases and full descriptors are used as given.
    pub fn connect_string(&self) -> String {
        let d = self.dsn.trim().trim_start_matches("//");
        if self.sdu == 0 || d.starts_with('(') || !d.contains('/') || d.contains('?') {
            return self.dsn.clone();
        }
        let (hostport, service) = d.split_once('/').unwrap();
        let (host, port) = match hostport.rsplit_once(':') {
            Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => (h, p),
            _ => (hostport, "1521"),
        };
        format!(
            "(DESCRIPTION=(SDU={})(ADDRESS=(PROTOCOL=TCP)(HOST={host})(PORT={port}))(CONNECT_DATA=(SERVICE_NAME={service})))",
            self.sdu
        )
    }

    /// (owner or None for current schema, table name), uppercased unless quoted.
    pub fn owner_table(&self) -> Option<(Option<String>, String)> {
        let t = self.table.as_ref()?;
        let norm = |s: &str| {
            if s.starts_with('"') { s.trim_matches('"').to_string() } else { s.to_ascii_uppercase() }
        };
        Some(match t.split_once('.') {
            Some((o, n)) => (Some(norm(o)), norm(n)),
            None => (None, norm(t)),
        })
    }

    pub fn base_sql(&self) -> String {
        self.build_sql(&self.columns, true, false)
    }

    /// The extract query. `split`: ROWID range binds :1/:2; `rid`: also select the ROWID as a
    /// hidden last column (only used to point at bad values in error messages).
    pub fn build_sql(&self, select: &str, split: bool, rid: bool) -> String {
        if let Some(s) = &self.sql {
            return s.clone();
        }
        let mut q = format!("SELECT /*+ NO_PARALLEL */ {select}");
        if rid {
            q.push_str(&format!(", ROWIDTOCHAR(t.ROWID) {}", crate::engine::HIDDEN_RID));
        }
        q.push_str(&format!(" FROM {} t", self.table.as_ref().unwrap()));
        let mut conds = Vec::new();
        if split {
            conds.push("t.ROWID BETWEEN CHARTOROWID(:1) AND CHARTOROWID(:2)".to_string());
        }
        if let Some(f) = &self.filter {
            conds.push(format!("({f})"));
        }
        if !conds.is_empty() {
            q.push_str(&format!(" WHERE {}", conds.join(" AND ")));
        }
        q
    }

    /// Extra CSV headers implied by our own options.
    pub fn doris_csv_headers(&self) -> Vec<(String, String)> {
        let mut h: Vec<(String, String)> = match self.on_delimiter {
            OnDelimiter::Quote => vec![("enclose".into(), "\"".into()), ("escape".into(), "\\".into())],
            _ => Vec::new(),
        };
        match self.compress {
            Compress::None => {}
            Compress::Lz4 => h.push(("compress_type".into(), "LZ4FRAME".into())),
            Compress::Zstd => h.push(("compress_type".into(), "zstd".into())),
        }
        h
    }

    /// Decoder for bytes in an Oracle client charset (e.g. --nchar-charset).
    pub fn codec_for_charset(&self, cs: &str) -> Result<TextCodec, String> {
        crate::convert::oracle_charset(cs).ok_or_else(|| format!("no decoder for charset {cs}"))
    }

    pub fn has_col_encoding(&self, col: &str) -> bool {
        self.col_encoding.iter().any(|(k, _)| k == &col.to_ascii_uppercase())
    }

    /// Codec for a column: --col-encoding, then --encoding, then the db charset.
    pub fn codec_for(&self, col: &str, db_charset: &str) -> Result<TextCodec, String> {
        if let Some((_, e)) = self.col_encoding.iter().find(|(k, _)| k == &col.to_ascii_uppercase()) {
            return TextCodec::parse(e);
        }
        if let Some(e) = &self.encoding {
            return TextCodec::parse(e);
        }
        crate::convert::oracle_charset(db_charset)
            .ok_or_else(|| format!("no decoder for database charset {db_charset}; give --encoding or --client-charset AL32UTF8"))
    }
}

/// Extent rows (rowid_lo, rowid_hi, data_object_id, file, blocks) -> ROWID ranges of about
/// equal block counts, never spanning two objects (partitions) or two files.
pub fn group_ranges(ext: &[(String, String, i64, i64, i64)], n: usize) -> Vec<(String, String, i64)> {
    let total: i64 = ext.iter().map(|e| e.4).sum();
    let target = ((total as f64) / (n as f64)).ceil().max(1.0) as i64;
    let mut out = Vec::new();
    let (mut start, mut acc) = (0usize, 0i64);
    for i in 0..ext.len() {
        acc += ext[i].4;
        let boundary = i + 1 == ext.len() || ext[i + 1].2 != ext[i].2 || ext[i + 1].3 != ext[i].3;
        if acc >= target || boundary {
            out.push((ext[start].0.clone(), ext[i].1.clone(), acc));
            start = i + 1;
            acc = 0;
        }
    }
    out
}

pub const EXTENTS_SQL: &str = "\
SELECT ROWIDTOCHAR(DBMS_ROWID.ROWID_CREATE(1, o.data_object_id, e.relative_fno, e.block_id, 0)),
       ROWIDTOCHAR(DBMS_ROWID.ROWID_CREATE(1, o.data_object_id, e.relative_fno, e.block_id + e.blocks - 1, 32767)),
       TO_CHAR(o.data_object_id), TO_CHAR(e.relative_fno), TO_CHAR(e.blocks)
FROM sys.dba_extents e
JOIN sys.dba_objects o
  ON o.owner = e.owner AND o.object_name = e.segment_name
 AND NVL(o.subobject_name, '~') = NVL(e.partition_name, '~')
 AND o.object_type IN ('TABLE', 'TABLE PARTITION', 'TABLE SUBPARTITION')
WHERE e.owner = NVL(:1, SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')) AND e.segment_name = :2
  AND e.segment_type IN ('TABLE', 'TABLE PARTITION', 'TABLE SUBPARTITION')
ORDER BY o.data_object_id, e.relative_fno, e.block_id";

/// Largest range first to the least-loaded worker (by blocks). Deterministic (not a shared
/// queue), so a retried worker re-reads exactly the rows its label stands for.
pub fn assign(ranges: &[(String, String, i64)], workers: usize) -> Vec<Vec<(String, String)>> {
    let mut order: Vec<usize> = (0..ranges.len()).collect();
    order.sort_by_key(|&i| (std::cmp::Reverse(ranges[i].2), i));
    let mut load = vec![0i64; workers];
    let mut v = vec![Vec::new(); workers];
    for i in order {
        let w = (0..workers).min_by_key(|&w| (load[w], w)).unwrap();
        load[w] += ranges[i].2;
        v[w].push((ranges[i].0.clone(), ranges[i].1.clone()));
    }
    v
}
