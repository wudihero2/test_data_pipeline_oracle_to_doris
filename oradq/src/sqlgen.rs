//! The SQL both databases run. Every compared value is reduced, in SQL, to the same canonical
//! UTF-8 text on both sides; a row's text is MD5-hashed and a segment's checksum is
//! COUNT(*) plus the SUM of the first 64 bits of its rows' hashes. Same rows -> same numbers.
//!
//! Row string: per group  PK || 0x1E || f1 || 0x1F || f2 ...   with f = 'N' (NULL) or 'V'value.
//! Long text is hashed in chunks of characters and columns are packed into groups so no
//! string goes past Oracle's VARCHAR2 limit; a row's hash is the sum of its groups' hashes.
use crate::cli::OraHash;
use crate::schema::{Canon, OraKind, Pair};

/// How Oracle turns CHAR/VARCHAR2 bytes into UTF-8 before hashing.
#[derive(Clone, Debug, PartialEq)]
pub enum TextConv {
    /// database charset is AL32UTF8/UTF8
    AsIs,
    /// CONVERT(x, 'AL32UTF8'): from the database charset
    Convert,
    /// CONVERT(x, 'AL32UTF8', CS): the bytes are really CS (mislabeled database charset)
    From(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum KeyMode {
    /// single integer key: segments are ranges of the key itself (index range scans)
    Range,
    /// any other key: segments are ranges of the first 32 bits of MD5(key text)
    Hash,
}

#[derive(Clone, Debug)]
pub struct Ctx {
    pub ora_table: String,
    pub doris_table: String,
    pub hash: OraHash,
    pub text: TextConv,
    /// NCHAR/NVARCHAR2 can be TO_CHAR'd without loss (database charset is Unicode)
    pub db_unicode: bool,
    /// max bytes of one string Oracle may build (4000, 2000 for RAW-based hashes, 32767 extended)
    pub limit: usize,
    pub float_scale: u32,
    pub tz_utc: bool,
    pub key: KeyMode,
    pub ora_where: Option<String>,
    pub doris_where: Option<String>,
    pub oracle_parallel: usize,
}

/// One hashed field of one column (a column can be several chunks).
#[derive(Clone, Debug)]
struct Piece {
    ora: String,
    doris: String,
    max: usize,
}

pub struct Plan {
    pub ctx: Ctx,
    pub pairs: Vec<Pair>,
    /// Oracle / Doris expression of the row checksum value (sum of group hashes)
    pub ora_h: String,
    pub doris_h: String,
    /// Oracle / Doris expression of the segment key k
    pub ora_k: String,
    pub doris_k: String,
    pub groups: usize,
    /// (column, note) e.g. LOB columns are hashed as length + first characters
    pub notes: Vec<(String, String)>,
    /// per pair: its hashed fields, Oracle and Doris expressions (the fallback row compare)
    cols: Vec<(Vec<String>, Vec<String>)>,
}

pub fn oq(name: &str) -> String {
    format!("t.\"{}\"", name.replace('"', "\"\""))
}

pub fn dq(name: &str) -> String {
    format!("t.`{}`", name.replace('`', "``"))
}

/// 'O''Brien'
pub fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn utf8_ratio_x2(cs: &str) -> usize {
    // worst-case UTF-8 bytes per source byte, times 2
    match cs {
        "AL32UTF8" | "UTF8" | "US7ASCII" => 2,
        _ if cs.starts_with("ZHT16") || cs.starts_with("ZHS16") || cs.starts_with("JA16") || cs.starts_with("KO16") => 3,
        _ => 6,
    }
}

impl Ctx {
    fn conv(&self, e: &str) -> String {
        match &self.text {
            TextConv::AsIs => e.to_string(),
            TextConv::Convert => format!("CONVERT({e}, 'AL32UTF8')"),
            TextConv::From(cs) => format!("CONVERT({e}, 'AL32UTF8', {})", lit(cs)),
        }
    }

    /// Chunk size in characters for long text (4 UTF-8 bytes per character at most).
    pub fn chunk_chars(&self) -> usize {
        (self.limit.saturating_sub(200) / 4).max(100)
    }

    /// MD5 of an Oracle string expression, as 32 hex digits
    pub fn ora_md5_hex(&self, e: &str) -> String {
        let raw = match self.hash {
            OraHash::Toolkit => format!("DBMS_OBFUSCATION_TOOLKIT.MD5(input => UTL_RAW.CAST_TO_RAW({e}))"),
            OraHash::Crypto => format!("DBMS_CRYPTO.HASH(UTL_RAW.CAST_TO_RAW({e}), 2)"),
            _ => format!("STANDARD_HASH({e}, 'MD5')"),
        };
        format!("RAWTOHEX({raw})")
    }

    /// MD5 of an Oracle string expression -> number of its first `hex` hex digits
    pub fn ora_md5_num(&self, e: &str, hex: usize) -> String {
        format!("TO_NUMBER(SUBSTR({}, 1, {hex}), '{}')", self.ora_md5_hex(e), "X".repeat(hex))
    }

    pub fn doris_md5_num(&self, e: &str, hex: usize) -> String {
        let ty = if hex > 8 { "LARGEINT" } else { "BIGINT" };
        format!("CAST(conv(substr(md5({e}), 1, {hex}), 16, 10) AS {ty})")
    }

    fn ts(&self, p: &Pair, x: &str) -> String {
        match p.kind {
            OraKind::Timestamp { tz: true } if self.tz_utc => format!("SYS_EXTRACT_UTC({x})"),
            _ => x.to_string(),
        }
    }

    fn src_cs_ratio_x2(&self, db_charset: &str) -> usize {
        match &self.text {
            TextConv::From(cs) => utf8_ratio_x2(cs),
            _ => utf8_ratio_x2(db_charset),
        }
    }
}

/// Decimals a FLOAT/DOUBLE value is rounded to before hashing. From NUMBER(p,s) with p <= 15
/// the value is an exact decimal with s places and the nearest double rounds back to exactly
/// that decimal, so rounding at s is exact on both sides (and checks all s places, not 6).
/// Otherwise --float-scale. (Oracle rounds a BINARY_DOUBLE by its exact binary value, Doris
/// does not: 2.675 -> 2.67 vs 2.68, so a value with exactly scale+1 decimals ending in 5 can
/// still differ in the checksum; the row compare settles it.)
pub fn float_places(ctx: &Ctx, p: &Pair) -> u32 {
    match (p.kind, p.ora.precision, p.ora.scale) {
        (OraKind::Number, Some(pr), Some(sc)) if p.ora.data_type == "NUMBER" && (1..=15).contains(&pr) && sc >= 0 => sc.min(30) as u32,
        _ => ctx.float_scale,
    }
}

/// Number format with p - s integer digits and s decimals: 'FM9990.00'
fn dec_fmt(p: u32, s: u32) -> String {
    let int = p.saturating_sub(s).max(1) as usize;
    let mut f = format!("FM{}0", "9".repeat(int - 1));
    if s > 0 {
        f.push('.');
        f.push_str(&"0".repeat(s as usize));
    }
    f
}

/// Canonical text of a non-NULL value, Oracle side.
fn ora_canon(ctx: &Ctx, p: &Pair, x: &str) -> String {
    let num = |x: &str| if p.kind == OraKind::Boolean { format!("(CASE WHEN {x} THEN 1 ELSE 0 END)") } else { x.to_string() };
    match p.canon {
        Canon::Int | Canon::Bool => format!("TO_CHAR({}, 'TM9')", num(x)),
        Canon::Decimal { p: pr, s } if pr > 38 => {
            // wider than any Oracle NUMBER: minimal text ("0.5", "-12.25", "100") on both sides
            let n = num(x);
            format!("CASE WHEN {n} > -1 AND {n} < 1 AND {n} <> 0 THEN REPLACE(TO_CHAR({n}, 'TM9'), '.', '0.') ELSE TO_CHAR({n}, 'TM9') END || CASE WHEN {n} <> ROUND({n}, {s}) THEN '!' END")
        }
        Canon::Decimal { p: pr, s } => {
            let n = num(x);
            format!("TO_CHAR({n}, '{}') || CASE WHEN {n} <> ROUND({n}, {s}) THEN '!' END", dec_fmt(pr, s))
        }
        Canon::Float => {
            let k = float_places(ctx, p);
            let n = num(x);
            let special = if p.kind == OraKind::BinFloat {
                format!("WHEN {n} IS NAN THEN 'NaN' WHEN {n} IS INFINITE THEN CASE WHEN {n} > 0 THEN 'Inf' ELSE '-Inf' END ")
            } else {
                String::new()
            };
            format!(
                "CASE {special}WHEN ABS({n}) >= 1E{} THEN CASE WHEN {n} < 0 THEN '-' END || 'E' || TO_CHAR(TO_NUMBER(FLOOR(LOG(10, ABS({n}))))) ELSE TO_CHAR(ROUND({n}, {k}), '{}') END",
                37 - k,
                dec_fmt(38, k)
            )
        }
        Canon::Date | Canon::DateTime { .. } if matches!(p.kind, OraKind::Timestamp { tz: true }) && ctx.tz_utc => {
            let v = ctx.ts(p, x);
            let inner = ora_canon_dt(ctx, p, x);
            format!("CASE WHEN EXTRACT(YEAR FROM {v}) > 9999 THEN '#Y' ELSE {inner} END")
        }
        _ => ora_canon_dt(ctx, p, x),
    }
}

/// Dates, timestamps, and text (numbers and dates written as the loader writes them).
fn ora_canon_dt(ctx: &Ctx, p: &Pair, x: &str) -> String {
    match p.canon {
        Canon::Date => {
            let v = ctx.ts(p, x);
            format!("TO_CHAR({v}, 'YYYY-MM-DD') || CASE WHEN {v} <> TRUNC({v}) THEN '!' END")
        }
        Canon::DateTime { frac } => {
            if p.kind == OraKind::Date {
                let tail = if frac > 0 { format!(" || '.{}'", "0".repeat(frac as usize)) } else { String::new() };
                format!("TO_CHAR({x}, 'YYYY-MM-DD HH24:MI:SS'){tail}")
            } else {
                let v = ctx.ts(p, x);
                let mut e = format!("TO_CHAR({v}, 'YYYY-MM-DD HH24:MI:SS')");
                if frac > 0 {
                    e.push_str(&format!(" || '.' || TO_CHAR({v}, 'FF{frac}')"));
                }
                if frac < 6 {
                    // digits Doris cannot keep (the loader writes microseconds)
                    e.push_str(&format!(
                        " || CASE WHEN SUBSTR(TO_CHAR({v}, 'FF6'), {}) <> '{}' THEN '!' END",
                        frac + 1,
                        "0".repeat(6 - frac as usize)
                    ));
                }
                e
            }
        }
        Canon::Text => match p.kind {
            // the loader's text for numbers/dates (ora2doris write_number/write_date/write_timestamp)
            OraKind::Number => format!("REGEXP_REPLACE(TO_CHAR({x}, 'TM9'), '^(-?)\\.', '\\10.')"),
            OraKind::BinFloat => format!("TO_CHAR({x}, 'TM9')"),
            OraKind::Boolean => format!("CASE WHEN {x} THEN '1' ELSE '0' END"),
            OraKind::Date => format!("TO_CHAR({x}, 'YYYY-MM-DD HH24:MI:SS')"),
            OraKind::Timestamp { .. } => {
                let v = ctx.ts(p, x);
                format!("TO_CHAR({v}, 'YYYY-MM-DD HH24:MI:SS') || CASE WHEN TO_CHAR({v}, 'FF6') <> '000000' THEN '.' || TO_CHAR({v}, 'FF6') END")
            }
            OraKind::Char => ctx.conv(x),
            OraKind::NChar => {
                if ctx.db_unicode { format!("TO_CHAR({x})") } else { ctx.conv(&format!("TO_CHAR({x})")) }
            }
            OraKind::Clob | OraKind::NClob => unreachable!("LOBs are pieces of their own"),
        },
        Canon::Int | Canon::Bool | Canon::Decimal { .. } | Canon::Float => unreachable!("numbers are handled by ora_canon"),
    }
}

fn doris_canon(ctx: &Ctx, p: &Pair, x: &str) -> String {
    match p.canon {
        Canon::Bool => format!("CAST(CAST({x} AS TINYINT) AS STRING)"),
        Canon::Float => {
            let k = float_places(ctx, p);
            format!(
                "CASE CAST({x} AS STRING) WHEN 'NaN' THEN 'NaN' WHEN 'Infinity' THEN 'Inf' WHEN '-Infinity' THEN '-Inf' ELSE \
                 CASE WHEN ABS({x}) >= 1E{} THEN CONCAT(IF({x} < 0, '-', ''), 'E', CAST(CAST(FLOOR(LOG10(ABS({x}))) AS BIGINT) AS STRING)) \
                 ELSE CAST(CAST(ROUND({x}, {k}) AS DECIMAL(38, {k})) AS STRING) END END",
                37 - k
            )
        }
        Canon::Decimal { p, .. } if p > 38 => {
            format!("IF(INSTR(CAST({x} AS STRING), '.') > 0, REGEXP_REPLACE(CAST({x} AS STRING), '[.]?0+$', ''), CAST({x} AS STRING))")
        }
        Canon::Int | Canon::Decimal { .. } | Canon::Date | Canon::DateTime { .. } => format!("CAST({x} AS STRING)"),
        Canon::Text => x.to_string(),
    }
}

fn ora_field(x: &str, canon: &str) -> String {
    format!("CASE WHEN {x} IS NULL THEN 'N' ELSE 'V' || {canon} END")
}

fn doris_field(x: &str, canon: &str) -> String {
    format!("CASE WHEN {x} IS NULL THEN 'N' ELSE CONCAT('V', {canon}) END")
}

fn pieces(ctx: &Ctx, p: &Pair, db_charset: &str, notes: &mut Vec<(String, String)>) -> Vec<Piece> {
    let ox = oq(&p.ora.name);
    let dx = dq(&p.doris.name);
    let c = ctx.chunk_chars();
    match (p.canon, p.kind) {
        (Canon::Text, OraKind::Clob | OraKind::NClob) => {
            let sub = format!("DBMS_LOB.SUBSTR({ox}, {c}, 1)");
            let sub = if p.kind == OraKind::NClob {
                if ctx.db_unicode { format!("TO_CHAR({sub})") } else { ctx.conv(&format!("TO_CHAR({sub})")) }
            } else {
                ctx.conv(&sub)
            };
            notes.push((p.ora.name.clone(), format!("checksum covers length + first {c} characters; the row compare covers all")));
            vec![Piece {
                ora: ora_field(&ox, &format!("TO_CHAR(DBMS_LOB.GETLENGTH({ox})) || ':' || {sub}")),
                // Oracle counts LOB length in UTF-16 code units: characters + supplementary ones
                doris: doris_field(
                    &dx,
                    &format!(
                        "CONCAT(CAST(CHAR_LENGTH({dx}) + CHAR_LENGTH(REGEXP_REPLACE({dx}, '[\\\\x{{0}}-\\\\x{{FFFF}}]', '')) AS STRING), ':', SUBSTR({dx}, 1, {c}))"
                    ),
                ),
                max: 4 * c + 24,
            }]
        }
        (Canon::Text, OraKind::Char | OraKind::NChar) => {
            let (max_chars, max_bytes) = if p.kind == OraKind::NChar {
                (p.ora.char_length.max(1) as usize, 3 * p.ora.char_length.max(1) as usize)
            } else {
                let chars = if p.ora.char_length > 0 { p.ora.char_length } else { p.ora.data_length } as usize;
                (chars.max(1), (p.ora.data_length.max(1) as usize * ctx.src_cs_ratio_x2(db_charset)).div_ceil(2))
            };
            if max_bytes + 8 <= ctx.limit / 2 {
                return vec![Piece { ora: ora_field(&ox, &ora_canon(ctx, p, &ox)), doris: doris_field(&dx, &dx), max: max_bytes + 2 }];
            }
            let n = max_chars.div_ceil(c);
            (0..n)
                .map(|i| {
                    let from = i * c + 1;
                    let osub = format!("SUBSTR({ox}, {from}, {c})");
                    let ocanon = if p.kind == OraKind::NChar {
                        if ctx.db_unicode { format!("TO_CHAR({osub})") } else { ctx.conv(&format!("TO_CHAR({osub})")) }
                    } else {
                        ctx.conv(&osub)
                    };
                    Piece {
                        ora: ora_field(&ox, &ocanon),
                        doris: doris_field(&dx, &format!("SUBSTR({dx}, {from}, {c})")),
                        max: (4 * c).min(max_bytes) + 2,
                    }
                })
                .collect()
        }
        _ => {
            let max = match p.canon {
                Canon::Int | Canon::Bool => 66,
                Canon::Decimal { p, .. } => p as usize + 4,
                Canon::Float => 42 + float_places(ctx, p) as usize,
                Canon::Date => 12,
                Canon::DateTime { .. } => 28,
                Canon::Text => 66,
            };
            vec![Piece { ora: ora_field(&ox, &ora_canon(ctx, p, &ox)), doris: doris_field(&dx, &doris_canon(ctx, p, &dx)), max }]
        }
    }
}

pub fn build(ctx: Ctx, pairs: Vec<Pair>, db_charset: &str) -> Plan {
    let mut notes = Vec::new();
    let key: Vec<&Pair> = pairs.iter().filter(|p| p.is_pk).collect();
    let col_pieces: Vec<Vec<Piece>> = pairs.iter().map(|p| pieces(&ctx, p, db_charset, &mut notes)).collect();
    let kp: Vec<Piece> = pairs.iter().zip(&col_pieces).filter(|(p, _)| p.is_pk).flat_map(|(_, c)| c.clone()).collect();
    let pk_ora = kp.iter().map(|p| p.ora.clone()).collect::<Vec<_>>().join(" || CHR(31) || ");
    let pk_doris = format!("CONCAT({})", kp.iter().map(|p| p.doris.clone()).collect::<Vec<_>>().join(", CHAR(31), "));
    let pk_max: usize = kp.iter().map(|p| p.max + 1).sum();

    let (ora_k, doris_k) = match ctx.key {
        KeyMode::Range => (oq(&key[0].ora.name), format!("CAST({} AS LARGEINT)", dq(&key[0].doris.name))),
        KeyMode::Hash => (ctx.ora_md5_num(&pk_ora, 8), ctx.doris_md5_num(&pk_doris, 8)),
    };

    // pack the non-key pieces into groups; every group starts with the key (so a value moved
    // to another row changes the checksum) unless the key itself is very long
    let rest: Vec<Piece> = pairs.iter().zip(&col_pieces).filter(|(p, _)| !p.is_pk).flat_map(|(_, c)| c.clone()).collect();
    let cols = col_pieces.iter().map(|c| (c.iter().map(|p| p.ora.clone()).collect(), c.iter().map(|p| p.doris.clone()).collect())).collect();
    let key_in_every = pk_max <= ctx.limit / 4;
    let mut groups: Vec<Vec<Piece>> = Vec::new();
    let mut cur: Vec<Piece> = Vec::new();
    let mut used = pk_max + 1;
    for pc in rest {
        if !cur.is_empty() && used + pc.max + 1 > ctx.limit {
            groups.push(std::mem::take(&mut cur));
            used = if key_in_every { pk_max + 1 } else { 0 };
        }
        used += pc.max + 1;
        cur.push(pc);
    }
    if !cur.is_empty() || groups.is_empty() {
        groups.push(cur);
    }
    let mut ora_h = Vec::new();
    let mut doris_h = Vec::new();
    for (gi, g) in groups.iter().enumerate() {
        let with_key = gi == 0 || key_in_every;
        let mut o: Vec<String> = Vec::new();
        let mut d: Vec<String> = Vec::new();
        if with_key {
            o.push(pk_ora.clone());
            d.push(pk_doris.clone());
        }
        if !g.is_empty() {
            let of = g.iter().map(|p| p.ora.clone()).collect::<Vec<_>>().join(" || CHR(31) || ");
            let df = g.iter().map(|p| p.doris.clone()).collect::<Vec<_>>().join(", CHAR(31), ");
            if with_key {
                o.push(format!("CHR(30) || {of}"));
                d.push(format!("CHAR(30), {df}"));
            } else {
                o.push(of);
                d.push(df);
            }
        }
        ora_h.push(ctx.ora_md5_num(&o.join(" || "), 16));
        doris_h.push(ctx.doris_md5_num(&format!("CONCAT({})", d.join(", ")), 16));
    }
    Plan {
        ora_h: ora_h.join("\n   + "),
        doris_h: doris_h.join("\n   + "),
        ora_k,
        doris_k,
        groups: groups.len(),
        notes,
        cols,
        ctx,
        pairs,
    }
}

/// Segments to read: the ids at one level of the grid (k = lo + id * w ..).
#[derive(Clone, Debug)]
pub struct Grid {
    pub lo: i128,
    pub w: i128,
}

/// Merges sorted ids into [a, b) ranges of k.
pub fn id_ranges(g: &Grid, ids: &[i128]) -> Vec<(i128, i128)> {
    let mut out: Vec<(i128, i128)> = Vec::new();
    for &id in ids {
        let (a, b) = (g.lo + id * g.w, g.lo + (id + 1) * g.w);
        match out.last_mut() {
            Some(last) if last.1 == a => last.1 = b,
            _ => out.push((a, b)),
        }
    }
    out
}

fn range_or(col: &str, r: &[(i128, i128)]) -> String {
    let terms: Vec<String> = r.iter().map(|(a, b)| if b - a == 1 { format!("{col} = {a}") } else { format!("({col} >= {a} AND {col} < {b})") }).collect();
    format!("({})", terms.join(" OR "))
}

impl Plan {
    fn key_col(&self, ora: bool) -> String {
        let k = self.pairs.iter().find(|p| p.is_pk).unwrap();
        if ora { oq(&k.ora.name) } else { dq(&k.doris.name) }
    }

    /// Per-segment COUNT and checksum, Oracle side. `parent`: only inside these segments of
    /// the parent grid; `rowid`: one ROWID range of a parallel full scan.
    pub fn ora_agg(&self, g: &Grid, parent: Option<(&Grid, &[i128])>, rowid: Option<&(String, String)>) -> String {
        let mut inner = Vec::new();
        let mut outer = Vec::new();
        if let Some(w) = &self.ctx.ora_where {
            inner.push(format!("({w})"));
        }
        if let Some((a, b)) = rowid {
            inner.push(format!("t.ROWID BETWEEN CHARTOROWID({}) AND CHARTOROWID({})", lit(a), lit(b)));
        }
        if let Some((pg, ids)) = parent {
            match self.ctx.key {
                KeyMode::Range => inner.push(range_or(&self.key_col(true), &id_ranges(pg, ids))),
                KeyMode::Hash => outer.push(ora_in_ids(&format!("FLOOR((k - {}) / {})", pg.lo, pg.w), ids)),
            }
        }
        let hint = if self.ctx.oracle_parallel > 1 { format!("NO_MERGE PARALLEL(t {})", self.ctx.oracle_parallel) } else { "NO_MERGE".into() };
        let b = format!("FLOOR((k - {}) / {})", g.lo, g.w);
        format!(
            "SELECT TO_CHAR({b}), TO_CHAR(COUNT(*)), TO_CHAR(SUM(h)) FROM (\n SELECT /*+ {hint} */ {} k,\n   {} h\n FROM {} t{}\n){} GROUP BY {b}",
            self.ora_k,
            self.ora_h,
            self.ctx.ora_table,
            wh(&inner),
            wh(&outer)
        )
    }

    pub fn doris_agg(&self, g: &Grid, parent: Option<(&Grid, &[i128])>) -> String {
        let mut inner = Vec::new();
        let mut outer = Vec::new();
        if let Some(w) = &self.ctx.doris_where {
            inner.push(format!("({w})"));
        }
        if let Some((pg, ids)) = parent {
            match self.ctx.key {
                KeyMode::Range => inner.push(range_or(&self.key_col(false), &id_ranges(pg, ids))),
                KeyMode::Hash => outer.push(in_ids(&format!("((k - ({})) DIV {})", pg.lo, pg.w), ids)),
            }
        }
        format!(
            "SELECT CAST((k - ({})) DIV {} AS STRING) AS b, COUNT(*) AS c, CAST(SUM(h) AS STRING) AS s FROM (\n SELECT {} AS k,\n   {} AS h\n FROM {} t{}\n) x{} GROUP BY b",
            g.lo,
            g.w,
            self.doris_k,
            self.doris_h,
            self.ctx.doris_table,
            wh(&inner),
            wh(&outer)
        )
    }

    /// Oracle filter (alias t) selecting the rows of these segments, for the row fetch.
    pub fn ora_rows_filter(&self, g: &Grid, ids: &[i128]) -> String {
        let f = match self.ctx.key {
            KeyMode::Range => range_or(&self.key_col(true), &id_ranges(g, ids)),
            KeyMode::Hash => ora_in_ids(&format!("FLOOR(({} - {}) / {})", self.ora_k, g.lo, g.w), ids),
        };
        match &self.ctx.ora_where {
            Some(w) => format!("({w}) AND {f}"),
            None => f,
        }
    }

    /// Key scan of hash segments, Oracle side: key exports + row checksum of every row in
    /// these segments (one full scan, optionally one ROWID range of it).
    pub fn ora_key_scan(&self, g: &Grid, ids: &[i128], rowid: Option<&(String, String)>) -> String {
        let mut f = self.ora_rows_filter(g, ids);
        if let Some((a, b)) = rowid {
            f = format!("t.ROWID BETWEEN CHARTOROWID({}) AND CHARTOROWID({}) AND {f}", lit(a), lit(b));
        }
        self.ora_lookup(&f)
    }

    pub fn doris_key_scan(&self, g: &Grid, ids: &[i128]) -> String {
        self.doris_lookup(&self.doris_rows_filter(g, ids))
    }

    /// Doris filter (alias t) selecting the rows of these segments, for the row fetch.
    pub fn doris_rows_filter(&self, g: &Grid, ids: &[i128]) -> String {
        let f = match self.ctx.key {
            KeyMode::Range => range_or(&self.key_col(false), &id_ranges(g, ids)),
            KeyMode::Hash => in_ids(&format!("(({} - ({})) DIV {})", self.doris_k, g.lo, g.w), ids),
        };
        match &self.ctx.doris_where {
            Some(w) => format!("({w}) AND {f}"),
            None => f,
        }
    }

    /// Every compared column of the rows matching a Doris filter.
    pub fn doris_rows(&self, filter: &str) -> String {
        let cols: Vec<String> = self.pairs.iter().map(|p| dq(&p.doris.name)).collect();
        format!("SELECT {} FROM {} t\n WHERE {filter}", cols.join(", "), self.ctx.doris_table)
    }

    /// Fallback row fetch when the loader's conversion refuses an Oracle value: per column
    /// the MD5s of its canonical fields and the start of its text, Oracle side.
    pub fn ora_canon_rows(&self, filter: &str) -> String {
        let mut sel = Vec::new();
        for (o, _) in &self.cols {
            sel.push(o.iter().map(|e| self.ctx.ora_md5_hex(e)).collect::<Vec<_>>().join(" || "));
            sel.push(format!("SUBSTR({}, 1, 300)", o[0]));
        }
        format!("SELECT {} FROM {} t WHERE {filter}", sel.join(",\n "), self.ctx.ora_table)
    }

    pub fn doris_canon_rows(&self, filter: &str) -> String {
        let mut sel = Vec::new();
        for (_, d) in &self.cols {
            sel.push(format!("UPPER(CONCAT({}))", d.iter().map(|e| format!("md5({e})")).collect::<Vec<_>>().join(", ")));
            sel.push(format!("SUBSTR({}, 1, 300)", d[0]));
        }
        format!("SELECT {} FROM {} t WHERE {filter}", sel.join(",\n "), self.ctx.doris_table)
    }

    fn key_pairs(&self) -> Vec<&Pair> {
        self.pairs.iter().filter(|p| p.is_pk).collect()
    }

    /// One key column as text a lookup can use again: numbers TM9, dates/timestamps
    /// formatted (UTC for time zones), text as the hex of its UTF-8 bytes (the caller decodes
    /// it: no client charset conversion can garble it).
    fn ora_key_export(&self, p: &Pair) -> String {
        let x = oq(&p.ora.name);
        match p.kind {
            OraKind::Number | OraKind::BinFloat => format!("TO_CHAR({x}, 'TM9')"),
            OraKind::Boolean => format!("CASE WHEN {x} THEN '1' WHEN NOT {x} THEN '0' END"),
            OraKind::Date => format!("TO_CHAR({x}, 'YYYY-MM-DD HH24:MI:SS')"),
            OraKind::Timestamp { .. } => format!("TO_CHAR({}, 'YYYY-MM-DD HH24:MI:SS.FF6')", self.ctx.ts(p, &x)),
            OraKind::Char => format!("RAWTOHEX(UTL_RAW.CAST_TO_RAW({}))", self.ctx.conv(&x)),
            OraKind::NChar => {
                let t = if self.ctx.db_unicode { format!("TO_CHAR({x})") } else { self.ctx.conv(&format!("TO_CHAR({x})")) };
                format!("RAWTOHEX(UTL_RAW.CAST_TO_RAW({t}))")
            }
            OraKind::Clob | OraKind::NClob => "NULL".into(),
        }
    }

    /// Key columns whose Oracle export is hex-encoded UTF-8 text.
    pub fn key_hex(&self) -> Vec<bool> {
        self.key_pairs().iter().map(|p| matches!(p.kind, OraKind::Char | OraKind::NChar)).collect()
    }

    pub fn key_canons(&self) -> Vec<Canon> {
        self.key_pairs().iter().map(|p| p.canon).collect()
    }

    /// Oracle literal for a normalized key value (see normalize::key_text), or None.
    /// Text literals are built from hex bytes, so the SQL is pure ASCII and works under any
    /// client charset (ora2doris reads with the database charset as client charset).
    fn ora_key_lit(&self, p: &Pair, v: &[u8]) -> Option<String> {
        let s = std::str::from_utf8(v).ok()?;
        if v == b"\\N" {
            return None;
        }
        let dt = |s: &str| -> String { if s.len() == 10 { format!("{s} 00:00:00.000000000") } else { s.to_string() } };
        Some(match p.kind {
            OraKind::Number | OraKind::BinFloat => {
                if !s.bytes().all(|b| b.is_ascii_digit() || b"-+.eE".contains(&b)) || s.is_empty() {
                    return None;
                }
                s.to_string()
            }
            OraKind::Date => format!("TO_DATE('{}', 'YYYY-MM-DD HH24:MI:SS')", &dt(s).get(..19)?),
            OraKind::Timestamp { tz } => {
                let v = dt(s);
                if !v.bytes().all(|b| b.is_ascii_digit() || b" -:.".contains(&b)) {
                    return None;
                }
                if tz && self.ctx.tz_utc && p.ora.data_type.contains("LOCAL") {
                    format!("CAST(TO_TIMESTAMP_TZ('{v} +00:00', 'YYYY-MM-DD HH24:MI:SS.FF9 TZH:TZM') AS {})", p.ora.data_type)
                } else if tz && self.ctx.tz_utc {
                    format!("TO_TIMESTAMP_TZ('{v} +00:00', 'YYYY-MM-DD HH24:MI:SS.FF9 TZH:TZM')")
                } else {
                    format!("TO_TIMESTAMP('{v}', 'YYYY-MM-DD HH24:MI:SS.FF9')")
                }
            }
            // Only SQL built-ins on constants (folded once, so the key index is used; a PL/SQL
            // call such as UTL_RAW.CAST_TO_VARCHAR2 is evaluated per row: full scan), and only
            // ASCII in the SQL text, so no client charset can garble it.
            OraKind::Char => match &self.ctx.text {
                // UTF-8 bytes rebuilt with CHR(), then converted from UTF-8 to what the bytes
                // really are (mislabeled database charset)
                TextConv::From(cs) => {
                    let chrs: Vec<String> = v.iter().map(|b| format!("CHR({b})")).collect();
                    format!("CONVERT({}, {}, 'AL32UTF8')", chrs.join(" || "), lit(cs))
                }
                _ => format!("TO_CHAR({})", unistr(s)),
            },
            OraKind::NChar => unistr(s),
            OraKind::Boolean | OraKind::Clob | OraKind::NClob => return None,
        })
    }

    fn doris_key_lit(&self, p: &Pair, v: &[u8]) -> Option<String> {
        if v == b"\\N" {
            return None;
        }
        let s = std::str::from_utf8(v).ok()?;
        // literals are cast to the column's own type: otherwise Doris may widen the column
        // instead (CAST(k AS decimalv3(13,3)) IN (..)) and the short-key index is not used
        let num_ok = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b"-+.".contains(&b));
        Some(match p.canon {
            Canon::Int | Canon::Bool => {
                if !num_ok {
                    return None;
                }
                s.to_string()
            }
            Canon::Decimal { p: pr, s: sc } => {
                if !num_ok {
                    return None;
                }
                format!("CAST('{s}' AS DECIMAL({pr}, {sc}))")
            }
            Canon::Date => format!("CAST('{}' AS DATE)", s.get(..10)?),
            Canon::DateTime { frac } => format!("CAST('{}' AS DATETIME({frac}))", s.get(..26.min(s.len()))?),
            Canon::Text => {
                let mut o = String::from("'");
                for c in s.chars() {
                    match c {
                        '\'' => o.push_str("\\'"),
                        '\\' => o.push_str("\\\\"),
                        c => o.push(c),
                    }
                }
                o.push('\'');
                o
            }
            Canon::Float => return None,
        })
    }

    /// Literals of a key on both sides, or None if a part cannot be expressed.
    pub fn key_lits(&self, key: &[Vec<u8>]) -> Option<(Vec<String>, Vec<String>)> {
        let kp = self.key_pairs();
        let mut o = Vec::new();
        let mut d = Vec::new();
        for (p, v) in kp.iter().zip(key) {
            o.push(self.ora_key_lit(p, v)?);
            d.push(self.doris_key_lit(p, v)?);
        }
        Some((o, d))
    }

    /// Filters selecting these keys (literals from key_lits), with the user filters.
    /// `exact` false: on Doris a composite key is only narrowed per column (c1 IN .. AND
    /// c2 IN ..), a superset that is much cheaper than OR-ing every pair; fine for lookups,
    /// where rows of keys not asked for are ignored, not for the row compare.
    pub fn key_filters(&self, lits: &[(Vec<String>, Vec<String>)], exact: bool) -> (String, String) {
        let kp = self.key_pairs();
        let oc: Vec<String> = kp.iter().map(|p| oq(&p.ora.name)).collect();
        let dc: Vec<String> = kp.iter().map(|p| dq(&p.doris.name)).collect();
        let of = if oc.len() == 1 {
            format!("{} IN ({})", oc[0], lits.iter().map(|l| l.0[0].clone()).collect::<Vec<_>>().join(", "))
        } else {
            format!("({}) IN ({})", oc.join(", "), lits.iter().map(|l| format!("({})", l.0.join(", "))).collect::<Vec<_>>().join(", "))
        };
        let df = if dc.len() == 1 {
            format!("{} IN ({})", dc[0], lits.iter().map(|l| l.1[0].clone()).collect::<Vec<_>>().join(", "))
        } else {
            // Doris has no row-value IN: each column IN (its values) to prune, then (exact)
            // the pairs themselves
            let per_col: Vec<String> = (0..dc.len())
                .map(|i| {
                    let mut v: Vec<String> = lits.iter().map(|l| l.1[i].clone()).collect();
                    v.sort();
                    v.dedup();
                    format!("{} IN ({})", dc[i], v.join(", "))
                })
                .collect();
            if exact {
                let terms: Vec<String> = lits
                    .iter()
                    .map(|l| format!("({})", dc.iter().zip(&l.1).map(|(c, v)| format!("{c} = {v}")).collect::<Vec<_>>().join(" AND ")))
                    .collect();
                format!("{} AND ({})", per_col.join(" AND "), terms.join(" OR "))
            } else {
                per_col.join(" AND ")
            }
        };
        let of = match &self.ctx.ora_where {
            Some(w) => format!("({w}) AND {of}"),
            None => of,
        };
        let df = match &self.ctx.doris_where {
            Some(w) => format!("({w}) AND {df}"),
            None => df,
        };
        (of, df)
    }

    /// Random keys from Oracle: block sample (reads only the sampled blocks) or row sample
    /// (reads every block, keeps each row with probability pct).
    pub fn ora_sample(&self, pct: Option<f64>, block: bool, seed: u64) -> String {
        let ex: Vec<String> = self.key_pairs().iter().map(|p| self.ora_key_export(p)).collect();
        let sample = match pct {
            Some(p) => format!(" SAMPLE{} ({p:.6}) SEED ({})", if block { " BLOCK" } else { "" }, seed % 4294967295),
            None => String::new(),
        };
        let mut conds = Vec::new();
        if let Some(w) = &self.ctx.ora_where {
            conds.push(format!("({w})"));
        }
        format!("SELECT {} FROM {}{sample} t{}", ex.join(", "), self.ctx.ora_table, wh(&conds))
    }

    pub fn doris_sample(&self, frac: Option<f64>, limit: usize) -> String {
        let cols: Vec<String> = self.key_pairs().iter().map(|p| dq(&p.doris.name)).collect();
        let mut conds = Vec::new();
        if let Some(w) = &self.ctx.doris_where {
            conds.push(format!("({w})"));
        }
        if let Some(f) = frac {
            conds.push(format!("rand() < {f:.9}"));
        }
        format!("SELECT {} FROM {} t{} LIMIT {limit}", cols.join(", "), self.ctx.doris_table, wh(&conds))
    }

    /// Bind form of one key column at placeholder :i (SQL built-ins on the bind only: the
    /// column itself is untouched, so its index is used), or None if this column needs
    /// literals (NCHAR in a non-Unicode database: a bind would pass through that charset).
    fn ora_bind_expr(&self, p: &Pair, i: usize) -> Option<String> {
        Some(match p.kind {
            OraKind::Number | OraKind::BinFloat => format!("TO_NUMBER(:{i})"),
            OraKind::Date => format!("TO_DATE(:{i}, 'YYYY-MM-DD HH24:MI:SS')"),
            // the bind must have the column's exact type: a TIME ZONE value against a LOCAL
            // TIME ZONE column makes Oracle convert the column, and its index is not used
            OraKind::Timestamp { tz } if tz && self.ctx.tz_utc && p.ora.data_type.contains("LOCAL") => {
                format!("CAST(TO_TIMESTAMP_TZ(:{i}, 'YYYY-MM-DD HH24:MI:SS.FF9 TZH:TZM') AS {})", p.ora.data_type)
            }
            OraKind::Timestamp { tz } if tz && self.ctx.tz_utc => format!("TO_TIMESTAMP_TZ(:{i}, 'YYYY-MM-DD HH24:MI:SS.FF9 TZH:TZM')"),
            OraKind::Timestamp { .. } => format!("TO_TIMESTAMP(:{i}, 'YYYY-MM-DD HH24:MI:SS.FF9')"),
            OraKind::Char => match &self.ctx.text {
                // session client charset = database charset: the UTF-8 bytes arrive as they are
                TextConv::From(cs) => format!("CONVERT(:{i}, {}, 'AL32UTF8')", lit(cs)),
                _ => format!(":{i}"),
            },
            OraKind::NChar if self.ctx.db_unicode => format!("TO_NCHAR(:{i})"),
            _ => return None,
        })
    }

    /// The bind value of one normalized key part (see ora_bind_expr).
    fn ora_bind_value(&self, p: &Pair, v: &[u8]) -> Option<String> {
        let s = std::str::from_utf8(v).ok()?;
        if v == b"\\N" || s.contains('\0') {
            return None;
        }
        let dt = |s: &str| -> String { if s.len() == 10 { format!("{s} 00:00:00.000000000") } else { s.to_string() } };
        Some(match p.kind {
            OraKind::Number | OraKind::BinFloat => {
                if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit() || b"-+.eE".contains(&b)) {
                    return None;
                }
                s.to_string()
            }
            OraKind::Date => dt(s).get(..19)?.to_string(),
            OraKind::Timestamp { tz } if tz && self.ctx.tz_utc => format!("{} +00:00", dt(s)),
            OraKind::Timestamp { .. } => dt(s),
            _ => s.to_string(),
        })
    }

    /// Keys per bound lookup statement; the last batch is padded by repeating its last key,
    /// so every lookup of every run is the same SQL text.
    pub const ORA_BATCH: usize = 500;

    /// The bound key lookup (ORA_BATCH keys), or None if a key column needs literals.
    pub fn ora_lookup_bound(&self) -> Option<String> {
        let kp = self.key_pairs();
        let mut i = 0;
        let mut tuples = Vec::with_capacity(Self::ORA_BATCH);
        for _ in 0..Self::ORA_BATCH {
            let mut parts = Vec::new();
            for p in &kp {
                i += 1;
                parts.push(self.ora_bind_expr(p, i)?);
            }
            tuples.push(if parts.len() == 1 { parts.pop().unwrap() } else { format!("({})", parts.join(", ")) });
        }
        let cols: Vec<String> = kp.iter().map(|p| oq(&p.ora.name)).collect();
        let lhs = if cols.len() == 1 { cols[0].clone() } else { format!("({})", cols.join(", ")) };
        let f = format!("{lhs} IN ({})", tuples.join(", "));
        let f = match &self.ctx.ora_where {
            Some(w) => format!("({w}) AND {f}"),
            None => f,
        };
        Some(self.ora_lookup(&f))
    }

    /// Bind values of one key (None: this key can only be looked up with literals).
    pub fn ora_bind_values(&self, key: &[Vec<u8>]) -> Option<Vec<String>> {
        self.key_pairs().iter().zip(key).map(|(p, v)| self.ora_bind_value(p, v)).collect()
    }

    /// Key exports + row checksum of the rows matching a filter.
    pub fn ora_lookup(&self, filter: &str) -> String {
        let ex: Vec<String> = self.key_pairs().iter().map(|p| self.ora_key_export(p)).collect();
        format!("SELECT {}, TO_CHAR({}) FROM {} t WHERE {filter}", ex.join(", "), self.ora_h, self.ctx.ora_table)
    }

    pub fn doris_lookup(&self, filter: &str) -> String {
        let cols: Vec<String> = self.key_pairs().iter().map(|p| dq(&p.doris.name)).collect();
        format!("SELECT {}, CAST({} AS STRING) FROM {} t WHERE {filter}", cols.join(", "), self.doris_h, self.ctx.doris_table)
    }

    pub fn ora_minmax(&self) -> String {
        let k = self.key_col(true);
        let mut conds = Vec::new();
        if let Some(w) = &self.ctx.ora_where {
            conds.push(format!("({w})"));
        }
        format!("SELECT TO_CHAR(MIN({k})), TO_CHAR(MAX({k})) FROM {} t{}", self.ctx.ora_table, wh(&conds))
    }

    pub fn doris_minmax(&self) -> String {
        let k = self.key_col(false);
        let mut conds = Vec::new();
        if let Some(w) = &self.ctx.doris_where {
            conds.push(format!("({w})"));
        }
        format!("SELECT CAST(MIN({k}) AS STRING), CAST(MAX({k}) AS STRING) FROM {} t{}", self.ctx.doris_table, wh(&conds))
    }
}

/// UNISTR literal of a string: printable ASCII as is, everything else as \XXXX UTF-16 units.
fn unistr(s: &str) -> String {
    let mut o = String::from("UNISTR('");
    for c in s.chars() {
        match c {
            '\'' => o.push_str("''"),
            '\\' => o.push_str("\\005C"),
            ' '..='~' => o.push(c),
            c => {
                let mut buf = [0u16; 2];
                for u in c.encode_utf16(&mut buf) {
                    o.push_str(&format!("\\{u:04X}"));
                }
            }
        }
    }
    o.push_str("')");
    o
}

fn wh(c: &[String]) -> String {
    if c.is_empty() { String::new() } else { format!("\n WHERE {}", c.join(" AND ")) }
}

/// e IN (..) in lists of at most 1000 (Oracle's limit)
fn in_ids(e: &str, ids: &[i128]) -> String {
    let lists: Vec<String> = ids
        .chunks(1000)
        .map(|c| format!("{e} IN ({})", c.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",")))
        .collect();
    format!("({})", lists.join(" OR "))
}

/// Oracle: e IN (ids) for a filter evaluated on every row of a full scan. A long IN list is
/// tried value by value on each row (1000 values: ~7x the scan's CPU); a collection
/// (sys.ODCINUMBERLIST, built in, no grant; at most 999 constructor arguments, so UNION ALL
/// for more) becomes a hash semi join: one lookup per row.
fn ora_in_ids(e: &str, ids: &[i128]) -> String {
    if ids.len() <= 8 {
        return in_ids(e, ids);
    }
    let parts: Vec<String> = ids
        .chunks(999)
        .map(|c| format!("SELECT column_value FROM TABLE(sys.ODCINUMBERLIST({}))", c.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",")))
        .collect();
    format!("{e} IN ({})", parts.join(" UNION ALL "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ora_in() {
        assert_eq!(ora_in_ids("x", &[1, 2]), "(x IN (1,2))");
        let ids: Vec<i128> = (0..1000).collect();
        let s = ora_in_ids("x", &ids);
        assert!(s.starts_with("x IN (SELECT column_value FROM TABLE(sys.ODCINUMBERLIST(0,1,"));
        assert_eq!(s.matches("UNION ALL").count(), 1);
    }

    #[test]
    fn fmt() {
        assert_eq!(dec_fmt(18, 4), "FM99999999999990.0000");
        assert_eq!(dec_fmt(5, 5), "FM0.00000");
        assert_eq!(dec_fmt(10, 0), "FM9999999990");
    }

    #[test]
    fn unistr_literal() {
        assert_eq!(unistr("a'b\\中😀"), "UNISTR('a''b\\005C\\4E2D\\D83D\\DE00')");
    }

    #[test]
    fn ranges() {
        let g = Grid { lo: 10, w: 5 };
        assert_eq!(id_ranges(&g, &[0, 1, 3]), vec![(10, 20), (25, 30)]);
    }
}
