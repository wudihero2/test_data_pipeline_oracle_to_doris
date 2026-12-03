//! Command line.
use std::ffi::OsString;

pub const USAGE: &str = "\
oradq: compare an Oracle table with its Doris copy by primary key

Both databases compute checksums per key segment themselves (only a few numbers per segment
travel); segments that differ are split again, and the small ones are fetched row by row and
compared value by value. Rows that differ are fetched again after --recheck-delay, so rows
changed in Oracle but not yet loaded do not count.

Integer key: segments are key ranges (index range scans below level 0). Any other key:
segments are buckets of the key's MD5, so every level is a full scan; one more full scan (the
key scan) returns key + row checksum of the differing buckets, and only the keys that differ
are fetched and rechecked, by key (index lookups). With small level-0 buckets that is 2 full
scans of each table in all.

Oracle:
  --dsn DSN                 host:port/service, TNS alias or (DESCRIPTION=...)   [env ORA_DSN]
  --user USER               [env ORA_USER]
  --password PW             [env ORA_PASSWORD]
  --table [OWNER.]TABLE     Oracle table
  --oracle-where COND       filter on the Oracle side (Oracle SQL, alias t), e.g. a time window
  --workers N               Oracle sessions for full scans, over ROWID ranges (default 4;
                            needs SELECT on sys.dba_extents/dba_objects, else 1 session)
  --oracle-parallel N       PARALLEL(t N) hint on full scans (default 0 = none)
  --oracle-hash H           auto|standard_hash|toolkit|crypto (default auto: STANDARD_HASH on
                            12c+, DBMS_OBFUSCATION_TOOLKIT.MD5 on 11g; crypto = DBMS_CRYPTO.HASH,
                            needs EXECUTE on DBMS_CRYPTO)
  --oracle-text-charset CS  what CHAR/VARCHAR2 bytes really are, when the database charset is
                            wrong (e.g. ZHT16MSWIN950 in a US7ASCII database). Default: from
                            --encoding, else the database charset

Doris (MySQL protocol):
  --doris-host H            (default 127.0.0.1)                            [env DORIS_HOST]
  --doris-port P            (default 9030)                                 [env DORIS_PORT]
  --doris-user U            (default root)                                 [env DORIS_USER]
  --doris-password P                                                       [env DORIS_PASSWORD]
  --doris-table DB.TABLE    Doris table
  --doris-where COND        filter on the Doris side (Doris SQL, alias t)

What to compare:
  --pk COL[,COL..]          key columns (default: the Oracle primary key)
  --columns COL[,COL..]     compare only these columns (default: every column in both tables)
  --exclude-columns COL,..  leave these out
  --float-scale N           FLOAT/DOUBLE: checksums use values rounded to N decimals (default 6)
  --float-tol X             FLOAT/DOUBLE: row compare relative tolerance (default 1e-12)

Segments:
  --segments N              level-0 segments (default: 4096; hash keys: about one per 1000
                            rows by the table statistics, 4096 to 1048576)
  --fanout N                a differing segment is split into N (default 16)
  --fetch-rows N            fetch a differing segment row by row when it has at most N rows
                            (default 20000)
  --max-fetch-rows N        stop drilling when more rows than this would be fetched; the
                            counts are still reported (default 2000000)
  --key-scan-rows N         hash keys: key scan the differing buckets once they hold at most N
                            rows; more: split them (another full scan) (default 1000000)
  --force-key-scan          (testing) treat every level-0 segment as differing, so every row
                            goes through the key scan and the by-key compare
  --recheck-delay SEC       fetch differing rows again after SEC seconds; only differences
                            seen both times count (default 60, 0 = no recheck)

Sample mode (instead of checking every row):
  --sample N                take N random keys from Oracle and N from Doris, look each up on
                            both sides by key and compare those rows only. Differences are
                            reported with an estimated rate for the whole table
  --sample-from S           both|oracle|doris (default both). oracle finds rows missing in
                            Doris, doris finds extra rows; both find wrong values/duplicates
  --sample-method M         Oracle sampling: block (default; reads only the sampled blocks,
                            rows come in clusters) or row (uniform, but reads every block)
  --seed N                  Oracle sample seed (default: time); same seed = same Oracle sample
  --show-plans              print the execution plans of the sample and lookup queries (Oracle
                            EXPLAIN PLAN; Doris EXPLAIN + scan counters of one lookup)
  --doris-http URL          FE http address for the Doris profile (default http://HOST:8030)

Results:
  --result-db DB            also write the run summary and differences to DB.dq_run and
                            DB.dq_diff in Doris
  --create-result-tables    create DB.dq_run / DB.dq_diff if missing (with --result-db)
  --result-replication N    replication_num for the created tables (default: Doris default)
  --max-diff-detail N       differences kept (printed / written) per run (default 1000)
  --run-id ID               (default: TABLE_yyyymmddhhmmss)
  --explain                 print the generated SQL and exit
  --quiet                   no progress lines on stderr

Oracle text decoding for the row compare (same meaning as in ora2doris; give what was used to load):
  --encoding ENC, --col-encoding COL=ENC, --eudc-map FILE, --client-charset CS,
  --nchar-charset CS, --on-invalid replace|error, --lob-max-bytes N, --tz utc|keep, --sdu BYTES

Exit code: 0 = no differences, 1 = differences found, 2 = usage error, 3 = failed.
";

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SampleFrom {
    Both,
    Oracle,
    Doris,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum OraHash {
    Auto,
    StandardHash,
    Toolkit,
    Crypto,
}

#[derive(Clone, Debug)]
pub struct Opts {
    pub dsn: String,
    pub user: String,
    pub password: String,
    pub table: String,
    pub oracle_where: Option<String>,
    pub workers: usize,
    pub oracle_parallel: usize,
    pub oracle_hash: OraHash,
    pub oracle_text_charset: Option<String>,
    pub doris_host: String,
    pub doris_port: u16,
    pub doris_user: String,
    pub doris_password: String,
    pub doris_table: String,
    pub doris_where: Option<String>,
    pub pk: Vec<String>,
    pub columns: Vec<String>,
    pub exclude: Vec<String>,
    pub float_scale: u32,
    pub float_tol: f64,
    pub segments: u64,
    pub fanout: u64,
    pub fetch_rows: u64,
    pub max_fetch_rows: u64,
    pub key_scan_rows: u64,
    pub force_key_scan: bool,
    pub recheck_delay: u64,
    pub sample: usize,
    pub sample_from: SampleFrom,
    pub sample_block: bool,
    pub seed: u64,
    pub show_plans: bool,
    pub doris_http: Option<String>,
    pub result_db: Option<String>,
    pub create_result_tables: bool,
    pub result_replication: Option<u32>,
    pub max_diff_detail: usize,
    pub run_id: Option<String>,
    pub explain: bool,
    pub quiet: bool,
    /// passed on to ora2doris (Oracle text decoding for the row compare)
    pub ora2doris_args: Vec<String>,
}

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

fn list(s: &str) -> Vec<String> {
    s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()
}

impl Opts {
    pub fn parse<I>(args: I) -> Result<Opts, String>
    where
        I: IntoIterator,
        I::Item: Into<OsString>,
    {
        use lexopt::prelude::*;
        let mut o = Opts {
            dsn: env("ORA_DSN").unwrap_or_default(),
            user: env("ORA_USER").unwrap_or_default(),
            password: env("ORA_PASSWORD").unwrap_or_default(),
            table: String::new(),
            oracle_where: None,
            workers: 4,
            oracle_parallel: 0,
            oracle_hash: OraHash::Auto,
            oracle_text_charset: None,
            doris_host: env("DORIS_HOST").unwrap_or_else(|| "127.0.0.1".into()),
            doris_port: env("DORIS_PORT").and_then(|p| p.parse().ok()).unwrap_or(9030),
            doris_user: env("DORIS_USER").unwrap_or_else(|| "root".into()),
            doris_password: env("DORIS_PASSWORD").unwrap_or_default(),
            doris_table: String::new(),
            doris_where: None,
            pk: Vec::new(),
            columns: Vec::new(),
            exclude: Vec::new(),
            float_scale: 6,
            float_tol: 1e-12,
            segments: 0,
            fanout: 16,
            fetch_rows: 20_000,
            max_fetch_rows: 2_000_000,
            key_scan_rows: 1_000_000,
            force_key_scan: false,
            recheck_delay: 60,
            sample: 0,
            sample_from: SampleFrom::Both,
            sample_block: true,
            seed: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(1),
            show_plans: false,
            doris_http: None,
            result_db: None,
            create_result_tables: false,
            result_replication: None,
            max_diff_detail: 1000,
            run_id: None,
            explain: false,
            quiet: false,
            ora2doris_args: Vec::new(),
        };
        let mut p = lexopt::Parser::from_args(args);
        let e = |x: lexopt::Error| x.to_string();
        while let Some(arg) = p.next().map_err(e)? {
            let key = match arg {
                Long(k) => k.to_string(),
                Short(k) => k.to_string(),
                a => return Err(a.unexpected().to_string()),
            };
            let mut val = || -> Result<String, String> { p.value().map_err(e)?.string().map_err(|x| x.to_string()) };
            fn num<T: std::str::FromStr>(k: &str, v: String) -> Result<T, String> {
                v.parse().map_err(|_| format!("--{k}: not a number: {v}"))
            }
            match key.as_str() {
                "dsn" => o.dsn = val()?,
                "user" => o.user = val()?,
                "password" => o.password = val()?,
                "table" => o.table = val()?,
                "oracle-where" => o.oracle_where = Some(val()?),
                "workers" => o.workers = num::<usize>(&key, val()?)?.max(1),
                "oracle-parallel" => o.oracle_parallel = num(&key, val()?)?,
                "oracle-hash" => {
                    o.oracle_hash = match val()?.to_ascii_lowercase().as_str() {
                        "auto" => OraHash::Auto,
                        "standard_hash" => OraHash::StandardHash,
                        "toolkit" => OraHash::Toolkit,
                        "crypto" => OraHash::Crypto,
                        v => return Err(format!("--oracle-hash: unknown value {v}")),
                    }
                }
                "oracle-text-charset" => o.oracle_text_charset = Some(val()?.to_ascii_uppercase()),
                "doris-host" => o.doris_host = val()?,
                "doris-port" => o.doris_port = num(&key, val()?)?,
                "doris-user" => o.doris_user = val()?,
                "doris-password" => o.doris_password = val()?,
                "doris-table" => o.doris_table = val()?,
                "doris-where" => o.doris_where = Some(val()?),
                "pk" => o.pk = list(&val()?),
                "columns" => o.columns = list(&val()?),
                "exclude-columns" => o.exclude = list(&val()?),
                "float-scale" => o.float_scale = num::<u32>(&key, val()?)?.min(30),
                "float-tol" => o.float_tol = num(&key, val()?)?,
                "segments" => o.segments = num::<u64>(&key, val()?)?.max(1),
                "fanout" => o.fanout = num::<u64>(&key, val()?)?.max(2),
                "fetch-rows" => o.fetch_rows = num::<u64>(&key, val()?)?.max(1),
                "max-fetch-rows" => o.max_fetch_rows = num(&key, val()?)?,
                "key-scan-rows" => o.key_scan_rows = num::<u64>(&key, val()?)?.max(1),
                "force-key-scan" => o.force_key_scan = true,
                "recheck-delay" => o.recheck_delay = num(&key, val()?)?,
                "sample" => o.sample = num(&key, val()?)?,
                "sample-from" => {
                    o.sample_from = match val()?.to_ascii_lowercase().as_str() {
                        "both" => SampleFrom::Both,
                        "oracle" => SampleFrom::Oracle,
                        "doris" => SampleFrom::Doris,
                        v => return Err(format!("--sample-from: unknown value {v}")),
                    }
                }
                "sample-method" => {
                    o.sample_block = match val()?.to_ascii_lowercase().as_str() {
                        "block" => true,
                        "row" => false,
                        v => return Err(format!("--sample-method: unknown value {v}")),
                    }
                }
                "seed" => o.seed = num(&key, val()?)?,
                "show-plans" => o.show_plans = true,
                "doris-http" => o.doris_http = Some(val()?),
                "result-db" => o.result_db = Some(val()?),
                "create-result-tables" => o.create_result_tables = true,
                "result-replication" => o.result_replication = Some(num(&key, val()?)?),
                "max-diff-detail" => o.max_diff_detail = num(&key, val()?)?,
                "run-id" => o.run_id = Some(val()?),
                "explain" => o.explain = true,
                "quiet" => o.quiet = true,
                "encoding" | "col-encoding" | "eudc-map" | "client-charset" | "nchar-charset" | "on-invalid" | "lob-max-bytes" | "tz"
                | "sdu" => {
                    let v = val()?;
                    o.ora2doris_args.push(format!("--{key}"));
                    o.ora2doris_args.push(v);
                }
                "help" | "h" => {
                    print!("{USAGE}");
                    std::process::exit(0);
                }
                k => return Err(format!("unknown option --{k}")),
            }
        }
        if o.dsn.is_empty() || o.user.is_empty() {
            return Err("--dsn and --user are required".into());
        }
        if o.table.is_empty() || o.doris_table.is_empty() {
            return Err("--table and --doris-table are required".into());
        }
        if !o.doris_table.contains('.') {
            return Err("--doris-table must be DB.TABLE".into());
        }
        if o.create_result_tables && o.result_db.is_none() {
            return Err("--create-result-tables needs --result-db".into());
        }
        Ok(o)
    }

    pub fn ora_encoding(&self) -> Option<&str> {
        self.ora2doris_args.chunks(2).find(|kv| kv[0] == "--encoding").map(|kv| kv[1].as_str())
    }

    pub fn tz_utc(&self) -> bool {
        !self.ora2doris_args.chunks(2).any(|kv| kv[0] == "--tz" && kv[1] == "keep")
    }
}
