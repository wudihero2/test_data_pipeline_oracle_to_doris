//! Oracle wire formats -> CSV text, written straight into the output buffer (no per-value
//! allocation, no String, no f64 for NUMBER).

use std::sync::OnceLock;

use encoding_rs::{DecoderResult, Encoding};

/// Big5 as Windows code page 950 decodes it, as one lookup table (126 lead x 157 trail).
///
/// encoding_rs's Big5 is the WHATWG one (Big5-HKSCS): it maps the user-defined areas
/// (造字 EUDC: 8140-A0FE, C6A1-C8FE, FA40-FEFE) to HKSCS characters, so a company's own
/// 造字 would silently become unrelated characters. Windows maps them to the Private Use
/// Area U+E000-U+F848 instead, which keeps the original code recoverable; `--eudc-map` can
/// then turn them into real characters.
pub struct Cp950 {
    table: Vec<u32>, // code point, 0 = invalid
}

static CP950: OnceLock<Cp950> = OnceLock::new();

#[inline]
fn trail_index(t: u8) -> Option<usize> {
    match t {
        0x40..=0x7E => Some((t - 0x40) as usize),
        0xA1..=0xFE => Some((t - 0xA1) as usize + 63),
        _ => None,
    }
}

/// Microsoft's EUDC -> PUA layout for code page 950.
fn eudc_pua(lead: u8, trail: u8) -> Option<u32> {
    let t = trail_index(trail)? as u32;
    let l = lead as u32;
    match lead {
        0xFA..=0xFE => Some(0xE000 + (l - 0xFA) * 157 + t),
        0x8E..=0xA0 => Some(0xE311 + (l - 0x8E) * 157 + t),
        0x81..=0x8D => Some(0xEEB8 + (l - 0x81) * 157 + t),
        0xC6 if trail >= 0xA1 => Some(0xF6B1 + t - 63),
        0xC7 => Some(0xF6B1 + 94 + t),
        0xC8 => Some(0xF6B1 + 94 + 157 + t),
        _ => None,
    }
}

impl Cp950 {
    fn build(eudc_map: &[(u16, u32)]) -> Cp950 {
        let mut table = vec![0u32; 126 * 157];
        for lead in 0x81u8..=0xFE {
            for trail in (0x40u8..=0x7E).chain(0xA1..=0xFE) {
                let idx = (lead - 0x81) as usize * 157 + trail_index(trail).unwrap();
                let code = (lead as u16) << 8 | trail as u16;
                table[idx] = if let Some(p) = eudc_pua(lead, trail) {
                    p
                } else if code == 0xF9FE {
                    0x2593 // ▓ (WHATWG: ￭)
                } else if (0xA3C0..=0xA3E0).contains(&code) {
                    0 // unassigned in cp950 (WHATWG: control pictures)
                } else {
                    let b = [lead, trail];
                    let (s, bad) = encoding_rs::BIG5.decode_without_bom_handling(&b);
                    let mut it = s.chars();
                    match (bad, it.next(), it.next()) {
                        (false, Some(c), None) => c as u32,
                        _ => 0,
                    }
                };
            }
        }
        for &(code, cp) in eudc_map {
            let (lead, trail) = ((code >> 8) as u8, code as u8);
            if let (0x81..=0xFE, Some(t)) = (lead, trail_index(trail)) {
                table[(lead - 0x81) as usize * 157 + t] = cp;
            }
        }
        Cp950 { table }
    }

    #[inline]
    fn get(&self, lead: u8, trail: u8) -> u32 {
        match (lead, trail_index(trail)) {
            (0x81..=0xFE, Some(t)) => self.table[(lead - 0x81) as usize * 157 + t],
            _ => 0,
        }
    }
}

/// Loads the cp950 table once, with an optional 造字 map file. Lines: `FA40 U+2A6D6`,
/// `FA40 2A6D6` or `FA40 𪛖`; `#` starts a comment.
pub fn init_cp950(eudc_file: Option<&str>) -> Result<(), String> {
    let mut map = Vec::new();
    if let Some(path) = eudc_file {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
        for (n, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap().trim();
            if line.is_empty() {
                continue;
            }
            let bad = || format!("{path}:{}: expected 'BIG5HEX CODEPOINT', got {line:?}", n + 1);
            let mut it = line.split_whitespace();
            let code = u16::from_str_radix(it.next().ok_or_else(bad)?, 16).map_err(|_| bad())?;
            let v = it.next().ok_or_else(bad)?;
            let cp = if let Some(h) = v.strip_prefix("U+").or(v.strip_prefix("u+")) {
                u32::from_str_radix(h, 16).map_err(|_| bad())?
            } else if v.chars().count() == 1 && !v.chars().all(|c| c.is_ascii_hexdigit()) {
                v.chars().next().unwrap() as u32
            } else {
                u32::from_str_radix(v, 16).map_err(|_| bad())?
            };
            char::from_u32(cp).ok_or_else(bad)?;
            map.push((code, cp));
        }
    }
    CP950.set(Cp950::build(&map)).map_err(|_| "cp950 table already initialised".to_string())
}

fn cp950() -> &'static Cp950 {
    CP950.get_or_init(|| Cp950::build(&[]))
}

#[inline]
fn push_char(out: &mut Vec<u8>, cp: u32) {
    let mut b = [0u8; 4];
    out.extend_from_slice(char::from_u32(cp).unwrap_or('\u{FFFD}').encode_utf8(&mut b).as_bytes());
}

/// CESU-8: like UTF-8, but U+10000.. is a 3-byte high surrogate + 3-byte low surrogate.
fn decode_cesu8(out: &mut Vec<u8>, src: &[u8], on_invalid: OnInvalid) -> Result<usize, String> {
    let mut bad = 0;
    let mut i = 0;
    while i < src.len() {
        // surrogate pair ED A0-AF xx ED B0-BF xx
        if src[i] == 0xED && i + 5 < src.len() && (0xA0..=0xAF).contains(&src[i + 1]) && src[i + 3] == 0xED && (0xB0..=0xBF).contains(&src[i + 4]) {
            let hi = 0xD000 | ((src[i + 1] as u32 & 0x3F) << 6) | (src[i + 2] as u32 & 0x3F);
            let lo = 0xD000 | ((src[i + 4] as u32 & 0x3F) << 6) | (src[i + 5] as u32 & 0x3F);
            push_char(out, 0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00));
            i += 6;
            continue;
        }
        // longest valid UTF-8 run from here
        let run = match std::str::from_utf8(&src[i..]) {
            Ok(s) => s.len(),
            Err(e) => e.valid_up_to(),
        };
        if run > 0 {
            out.extend_from_slice(&src[i..i + run]);
            i += run;
            continue;
        }
        if on_invalid == OnInvalid::Error {
            return Err(format!("invalid CESU-8 bytes at offset {i}: {:02X?}", &src[i..(i + 6).min(src.len())]));
        }
        bad += 1;
        out.extend_from_slice("\u{FFFD}".as_bytes());
        i += 1;
    }
    Ok(bad)
}

fn decode_cp950(out: &mut Vec<u8>, src: &[u8], on_invalid: OnInvalid) -> Result<usize, String> {
    let t = cp950();
    let mut bad = 0;
    let mut i = 0;
    let n = src.len();
    out.reserve(n + n / 2);
    while i < n {
        let run = crate::simd::ascii_prefix(&src[i..]);
        out.extend_from_slice(&src[i..i + run]);
        i += run;
        if i >= n {
            break;
        }
        let lead = src[i];
        let cp = if i + 1 < n { t.get(lead, src[i + 1]) } else { 0 };
        if cp != 0 {
            push_char(out, cp);
            i += 2;
            continue;
        }
        if on_invalid == OnInvalid::Error {
            return Err(format!("invalid cp950 bytes at offset {i}: {:02X?}", &src[i..(i + 2).min(n)]));
        }
        bad += 1;
        out.extend_from_slice("\u{FFFD}".as_bytes());
        // like Python's codec: drop only the bad lead byte, the next byte is decoded again
        i += 1;
    }
    Ok(bad)
}

/// Oracle NUMBER in its internal format (SQLT_NUM, 1..=21 bytes) -> exact decimal text.
///
/// Layout: byte 0 = sign + base-100 exponent, then base-100 digits.
///   positive: exp byte >= 0xC1-ish, digit byte = d + 1
///   negative: exp byte inverted, digit byte = 101 - d, trailing 102 terminator
/// The value is 0.d1d2d3... * 100^(exp+1), i.e. d1 * 100^exp + d2 * 100^(exp-1) ...
/// "00".."99" as byte pairs.
static PAIRS: [[u8; 2]; 100] = {
    let mut t = [[0u8; 2]; 100];
    let mut i = 0;
    while i < 100 {
        t[i] = [b'0' + (i / 10) as u8, b'0' + (i % 10) as u8];
        i += 1;
    }
    t
};

/// Scalar NUMBER -> text for any value (the general path, and the reference the fast path is
/// fuzz-tested against).
#[inline]
pub fn write_number(out: &mut Vec<u8>, b: &[u8]) -> Result<(), String> {
    let Some(&e) = b.first() else { return Err("empty NUMBER".into()) };
    // zero is exactly [0x80]; [0x80, ..] is a real tiny number (e.g. 1E-130) and 0xFF/0x00
    // are valid exponent bytes of ~1E125 / ~-1E125. Infinities ([0xFF,0x65], [0x00]) fail
    // the digit checks below.
    if b.len() == 1 && e == 0x80 {
        out.push(b'0');
        return Ok(());
    }
    let neg = e & 0x80 == 0;
    let (exp, ds): (i32, &[u8]) = if neg {
        let d = &b[1..];
        let d = if d.last() == Some(&102) { &d[..d.len() - 1] } else { d };
        (62 - e as i32, d)
    } else {
        (e as i32 - 193, &b[1..])
    };
    let n = ds.len();
    if n == 0 || n > 20 {
        return Err(format!("bad NUMBER bytes {b:02X?}"));
    }
    // base-100 digits, validated in one pass
    let mut d = [0u8; 20];
    let mut bad = false;
    for i in 0..n {
        let v = if neg { 101u8.wrapping_sub(ds[i]) } else { ds[i].wrapping_sub(1) };
        bad |= v > 99;
        d[i] = v;
    }
    if bad {
        return Err(format!("bad NUMBER bytes {b:02X?}"));
    }
    // longest text: "-0." + 2*64 zeros + 40 digits, or 2*63 integer digits + 40: < 256
    let mut tmp = [0u8; 256];
    let mut p = 0usize;
    macro_rules! put {
        ($x:expr) => {{
            tmp[p] = $x;
            p += 1;
        }};
    }
    if neg {
        put!(b'-');
    }
    let int_end = if exp < 0 {
        put!(b'0');
        put!(b'.');
        for _ in 0..(-exp - 1) {
            put!(b'0');
            put!(b'0');
        }
        0
    } else {
        let pr = PAIRS[d[0] as usize];
        if d[0] >= 10 {
            put!(pr[0]);
        }
        put!(pr[1]);
        let e = exp as usize;
        for i in 1..=e {
            let pr = PAIRS[if i < n { d[i] as usize } else { 0 }];
            put!(pr[0]);
            put!(pr[1]);
        }
        if n > e + 1 {
            put!(b'.');
        }
        e + 1
    };
    // fraction pairs; the last pair drops its trailing zero (Oracle trims zero pairs already)
    for i in int_end..n {
        let pr = PAIRS[d[i] as usize];
        put!(pr[0]);
        if i + 1 < n || pr[1] != b'0' {
            put!(pr[1]);
        }
    }
    out.extend_from_slice(&tmp[..p]);
    Ok(())
}

#[inline]
fn push2(out: &mut Vec<u8>, v: u32) {
    out.push(b'0' + (v / 10 % 10) as u8);
    out.push(b'0' + (v % 10) as u8);
}

#[inline]
fn write_ymd_hms(out: &mut Vec<u8>, y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) {
    if y < 0 {
        out.push(b'-');
    }
    let y = y.unsigned_abs();
    push2(out, y / 100);
    push2(out, y % 100);
    out.push(b'-');
    push2(out, mo);
    out.push(b'-');
    push2(out, d);
    out.push(b' ');
    push2(out, h);
    out.push(b':');
    push2(out, mi);
    out.push(b':');
    push2(out, s);
}

/// Doris DATETIME holds years 0001..=9999; Oracle goes from -4712 to 9999 (and a TZ value
/// moved to UTC can leave that range). Out-of-range values are an error, never clamped.
#[inline]
fn check_year(y: i32) -> Result<(), String> {
    if (1..=9999).contains(&y) {
        Ok(())
    } else {
        Err(format!("year {y} is outside Doris DATETIME range 0001..9999"))
    }
}

/// Oracle DATE internal 7 bytes (SQLT_DAT): century+100, year+100, month, day, h+1, m+1, s+1.
#[inline]
pub fn write_date(out: &mut Vec<u8>, b: &[u8]) -> Result<(), String> {
    let y = (b[0] as i32 - 100) * 100 + (b[1] as i32 - 100);
    check_year(y)?;
    write_ymd_hms(out, y, b[2] as u32, b[3] as u32, b[4] as u32 - 1, b[5] as u32 - 1, b[6] as u32 - 1);
    Ok(())
}

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

/// Local time with a UTC offset (minutes) -> UTC. Crosses day/month/year boundaries exactly.
pub fn to_utc(p: (i16, u8, u8, u8, u8, u8, u32), offset_min: i32) -> (i32, u8, u8, u8, u8, u8, u32) {
    let (y, mo, d, h, mi, s, ns) = p;
    let secs = days_from_civil(y as i64, mo as i64, d as i64) * 86400 + h as i64 * 3600 + mi as i64 * 60 + s as i64
        - offset_min as i64 * 60;
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let (y, mo, d) = civil_from_days(days);
    (y as i32, mo as u8, d as u8, (rem / 3600) as u8, (rem / 60 % 60) as u8, (rem % 60) as u8, ns)
}

/// TIMESTAMP: fraction only when non-zero, microsecond precision (Doris DATETIME(6)).
/// Digits past microseconds are truncated, never rounded (rounding can roll into the next
/// day/year, or year 10000).
#[inline]
pub fn write_timestamp(out: &mut Vec<u8>, p: (i32, u8, u8, u8, u8, u8, u32)) -> Result<(), String> {
    let (y, mo, d, h, mi, s, ns) = p;
    check_year(y)?;
    write_ymd_hms(out, y, mo as u32, d as u32, h as u32, mi as u32, s as u32);
    let us = ns / 1000;
    if us > 0 {
        out.push(b'.');
        push2(out, us / 10000);
        push2(out, us / 100 % 100);
        push2(out, us % 100);
    }
    Ok(())
}

/// Checks that decimal text (as written by write_number, or text from the source) fits
/// DECIMAL(p, s) without rounding: at most p - s integer digits and s fraction digits.
pub fn decimal_fits(text: &[u8], int_max: u32, scale: u32) -> Result<(), String> {
    let t = text.strip_prefix(b"-").or(text.strip_prefix(b"+")).unwrap_or(text);
    let (int, frac) = match t.iter().position(|&c| c == b'.') {
        Some(i) => (&t[..i], &t[i + 1..]),
        None => (t, &t[..0]),
    };
    if int.is_empty() && frac.is_empty() || !int.iter().chain(frac).all(u8::is_ascii_digit) {
        return Err(format!("{:?} is not a decimal number", String::from_utf8_lossy(text)));
    }
    let int_digits = int.iter().skip_while(|&&c| c == b'0').count() as u32;
    let frac_digits = frac.len() - frac.iter().rev().take_while(|&&c| c == b'0').count();
    if frac_digits as u32 > scale {
        return Err(format!("{} has {frac_digits} decimal places, target scale is {scale} (would be rounded)", String::from_utf8_lossy(text)));
    }
    if int_digits > int_max {
        return Err(format!("{} has {int_digits} integer digits, target allows {int_max} (overflow)", String::from_utf8_lossy(text)));
    }
    Ok(())
}

/// Checks that integer text fits [min, max] (no fraction, no overflow).
pub fn int_fits(text: &[u8], min: i128, max: i128) -> Result<(), String> {
    let s = std::str::from_utf8(text).unwrap_or("");
    match s.parse::<i128>() {
        Ok(v) if v >= min && v <= max => Ok(()),
        Ok(_) | Err(_) if s.contains('.') => Err(format!("{s} has a fraction, target is an integer type (would be truncated)")),
        _ => Err(format!("{s} is outside the target integer range {min}..{max}")),
    }
}

/// How the bytes of a text column are turned into UTF-8.
#[derive(Clone, Copy)]
pub enum TextCodec {
    /// bytes are UTF-8 already: validate and copy
    Utf8,
    /// any encoding_rs encoding (big5, gbk, gb18030, shift_jis, euc-kr, windows-125x, utf-16be ...)
    Enc(&'static Encoding),
    /// Windows code page 950 (Big5 + Microsoft extensions, 造字 -> PUA / --eudc-map)
    Cp950,
    /// CESU-8 (Oracle charset UTF8): UTF-8 except supplementary chars as surrogate pairs
    Cesu8,
    /// ISO-8859-1: byte value = code point (0x80..0x9F are C1 controls). encoding_rs maps
    /// the label "iso-8859-1" to windows-1252 (WHATWG), where 0x80 is €.
    Latin1,
    /// hex of the raw bytes (real binary RAW columns)
    Hex,
}

impl TextCodec {
    pub fn parse(label: &str) -> Result<TextCodec, String> {
        let l = label.trim().to_ascii_lowercase();
        if let Some(c) = oracle_charset(&l) {
            return Ok(c);
        }
        match l.as_str() {
            "utf-8" => Ok(TextCodec::Utf8),
            "cesu-8" | "cesu8" => Ok(TextCodec::Cesu8),
            "iso-8859-1" | "iso8859-1" | "latin1" | "latin-1" | "l1" => Ok(TextCodec::Latin1),
            "hex" => Ok(TextCodec::Hex),
            "big5" | "cp950" | "ms950" | "windows-950" => Ok(TextCodec::Cp950),
            "big5-hkscs" | "whatwg-big5" => Ok(TextCodec::Enc(encoding_rs::BIG5)),
            "cp936" => Ok(TextCodec::Enc(encoding_rs::GBK)),
            _ => match Encoding::for_label(l.as_bytes()) {
                Some(e) if e == encoding_rs::UTF_8 => Ok(TextCodec::Utf8),
                Some(e) if e == encoding_rs::REPLACEMENT => Err(format!("encoding '{label}' is not supported")),
                Some(e) => Ok(TextCodec::Enc(e)),
                None => Err(format!("unknown encoding '{label}' (see --list-encodings)")),
            },
        }
    }

    /// Bytes 0x00-0x7F are those ASCII characters on their own (false for UTF-16 and hex).
    pub fn ascii_transparent(&self) -> bool {
        match self {
            TextCodec::Hex => false,
            TextCodec::Enc(e) => *e != encoding_rs::UTF_16BE && *e != encoding_rs::UTF_16LE,
            _ => true,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            TextCodec::Utf8 => "utf-8",
            TextCodec::Enc(e) => e.name(),
            TextCodec::Cp950 => "cp950",
            TextCodec::Cesu8 => "cesu-8",
            TextCodec::Latin1 => "iso-8859-1",
            TextCodec::Hex => "hex",
        }
    }

    /// Worst-case UTF-8 bytes per source byte (for plan-time length checks against
    /// Doris VARCHAR(n), where n counts bytes).
    pub fn max_utf8_ratio(&self, eudc_map: bool) -> f64 {
        match self {
            TextCodec::Utf8 | TextCodec::Cesu8 => 1.0,
            TextCodec::Hex | TextCodec::Latin1 => 2.0,
            // 2 bytes -> 3 (BMP / PUA); a 造字 map can point at 4-byte characters
            TextCodec::Cp950 => if eudc_map { 2.0 } else { 1.5 },
            TextCodec::Enc(e) if *e == encoding_rs::BIG5 => 2.0,
            TextCodec::Enc(e) if *e == encoding_rs::UTF_16BE || *e == encoding_rs::UTF_16LE => 1.5,
            TextCodec::Enc(e) if e.is_single_byte() => 3.0,
            TextCodec::Enc(_) => 1.5,
        }
    }
}

/// Oracle NLS character set name -> decoder for its bytes. None = not an Oracle name we know.
pub fn oracle_charset(name: &str) -> Option<TextCodec> {
    use encoding_rs as e;
    let enc = |x: &'static Encoding| Some(TextCodec::Enc(x));
    match name.to_ascii_lowercase().as_str() {
        "al32utf8" | "us7ascii" => Some(TextCodec::Utf8),
        // Oracle's old "UTF8" is CESU-8: characters above U+FFFF are two 3-byte surrogates
        "utf8" => Some(TextCodec::Cesu8),
        "al16utf16" => enc(e::UTF_16BE),
        "zht16big5" | "zht16mswin950" => Some(TextCodec::Cp950),
        "zht16hkscs" | "zht16hkscs31" => enc(e::BIG5),
        "zhs16gbk" | "zhs16cgb231280" => enc(e::GBK),
        "zhs32gb18030" => enc(e::GB18030),
        "ja16sjis" | "ja16sjistilde" => enc(e::SHIFT_JIS),
        "ja16euc" | "ja16euctilde" => enc(e::EUC_JP),
        "ko16mswin949" | "ko16ksc5601" => enc(e::EUC_KR),
        "we8iso8859p1" => Some(TextCodec::Latin1),
        "we8mswin1252" => enc(e::WINDOWS_1252),
        "we8iso8859p15" => enc(e::ISO_8859_15),
        "ee8iso8859p2" => enc(e::ISO_8859_2),
        "ee8mswin1250" => enc(e::WINDOWS_1250),
        "cl8mswin1251" => enc(e::WINDOWS_1251),
        "cl8iso8859p5" => enc(e::ISO_8859_5),
        "cl8koi8r" => enc(e::KOI8_R),
        "el8mswin1253" => enc(e::WINDOWS_1253),
        "el8iso8859p7" => enc(e::ISO_8859_7),
        "tr8mswin1254" => enc(e::WINDOWS_1254),
        "iw8mswin1255" => enc(e::WINDOWS_1255),
        "iw8iso8859p8" => enc(e::ISO_8859_8),
        "ar8mswin1256" => enc(e::WINDOWS_1256),
        "ar8iso8859p6" => enc(e::ISO_8859_6),
        "blt8mswin1257" => enc(e::WINDOWS_1257),
        "vn8mswin1258" => enc(e::WINDOWS_1258),
        "th8tisascii" => enc(e::WINDOWS_874),
        _ => None,
    }
}

pub const ENCODINGS_HELP: &str = "\
--encoding / --col-encoding accept:

  big5, cp950, ms950          Windows code page 950 (Big5 + MS extensions). 造字 areas
                              8140-A0FE, C6A1-C8FE, FA40-FEFE -> PUA U+E000-U+F848, or your
                              own characters with --eudc-map
  big5-hkscs                  WHATWG Big5 (HKSCS characters in the 造字 areas)
  gbk, gb18030, gb2312        Simplified Chinese
  shift_jis, euc-jp, iso-2022-jp, euc-kr
  windows-874, windows-1250 .. windows-1258, iso-8859-1 .. iso-8859-16, koi8-r, koi8-u,
  macintosh, ibm866, utf-16be, utf-16le
  utf-8                       validated and copied
  hex                         raw bytes as hex (binary RAW/BLOB)
  any other WHATWG label (https://encoding.spec.whatwg.org/#names-and-labels)

  Oracle NLS names work too and are what the database charset maps to by default:
  AL32UTF8 UTF8 US7ASCII(utf-8) ZHT16BIG5 ZHT16MSWIN950(cp950) ZHT16HKSCS(big5-hkscs)
  ZHS16GBK ZHS16CGB231280 ZHS32GB18030 JA16SJIS JA16EUC KO16MSWIN949 KO16KSC5601
  WE8ISO8859P1 WE8MSWIN1252 WE8ISO8859P15 EE8ISO8859P2 EE8MSWIN1250 CL8MSWIN1251
  CL8ISO8859P5 CL8KOI8R EL8MSWIN1253 EL8ISO8859P7 TR8MSWIN1254 IW8MSWIN1255 IW8ISO8859P8
  AR8MSWIN1256 AR8ISO8859P6 BLT8MSWIN1257 VN8MSWIN1258 TH8TISASCII AL16UTF16

  Not supported (no decoder): EUC-TW (ZHT32EUC), EBCDIC code pages. Use --client-charset
  AL32UTF8 to let Oracle convert those instead.
";

#[derive(Clone, Copy, PartialEq)]
pub enum OnInvalid {
    /// U+FFFD for each bad sequence (counted)
    Replace,
    /// stop the load
    Error,
}

/// Decodes `src` with `codec` and appends UTF-8 to `out`. Returns the number of malformed
/// sequences replaced.
#[inline]
pub fn write_text(out: &mut Vec<u8>, src: &[u8], codec: TextCodec, on_invalid: OnInvalid) -> Result<usize, String> {
    match codec {
        TextCodec::Hex => {
            const H: &[u8; 16] = b"0123456789ABCDEF";
            out.reserve(src.len() * 2);
            for &b in src {
                out.push(H[(b >> 4) as usize]);
                out.push(H[(b & 15) as usize]);
            }
            Ok(0)
        }
        // ASCII bytes mean the same in every supported encoding except UTF-16: one memcpy
        _ if codec.ascii_transparent() && src.is_ascii() => {
            out.extend_from_slice(src);
            Ok(0)
        }
        TextCodec::Utf8 => match std::str::from_utf8(src) {
            Ok(_) => {
                out.extend_from_slice(src);
                Ok(0)
            }
            Err(_) => decode_slow(out, src, encoding_rs::UTF_8, on_invalid),
        },
        TextCodec::Cp950 => decode_cp950(out, src, on_invalid),
        TextCodec::Latin1 => {
            out.reserve(src.len() * 2);
            for &b in src {
                if b < 0x80 {
                    out.push(b);
                } else {
                    out.push(0xC0 | (b >> 6));
                    out.push(0x80 | (b & 0x3F));
                }
            }
            Ok(0)
        }
        TextCodec::Cesu8 => match std::str::from_utf8(src) {
            Ok(_) => {
                out.extend_from_slice(src);
                Ok(0)
            }
            Err(_) => decode_cesu8(out, src, on_invalid),
        },
        TextCodec::Enc(enc) => decode_slow(out, src, enc, on_invalid),
    }
}

fn decode_slow(out: &mut Vec<u8>, src: &[u8], enc: &'static Encoding, on_invalid: OnInvalid) -> Result<usize, String> {
    let mut dec = enc.new_decoder_without_bom_handling();
    let mut bad = 0;
    let mut rest = src;
    loop {
        let need = dec.max_utf8_buffer_length_without_replacement(rest.len()).unwrap_or(rest.len() * 3 + 16);
        let start = out.len();
        out.resize(start + need, 0);
        let (res, read, written) = dec.decode_to_utf8_without_replacement(rest, &mut out[start..], true);
        out.truncate(start + written);
        rest = &rest[read..];
        match res {
            DecoderResult::InputEmpty => return Ok(bad),
            DecoderResult::OutputFull => continue,
            DecoderResult::Malformed(len, _) => {
                if on_invalid == OnInvalid::Error {
                    let at = src.len() - rest.len();
                    let from = at.saturating_sub(len as usize + 4);
                    return Err(format!(
                        "invalid {} bytes at offset {at}: ...{:02X?}...",
                        enc.name(),
                        &src[from..(at + 4).min(src.len())]
                    ));
                }
                bad += 1;
                out.extend_from_slice("\u{FFFD}".as_bytes());
            }
        }
    }
}

/// Turns the value written at out[start..] into a Doris CSV enclosed field:
/// `"` + value with `"` and `\` escaped by `\` + `"` (stream load headers enclose:" escape:\).
pub fn enclose(out: &mut Vec<u8>, start: usize) {
    let val = out.split_off(start);
    out.reserve(val.len() + 8);
    out.push(b'"');
    for &b in &val {
        if b == b'"' || b == b'\\' {
            out.push(b'\\');
        }
        out.push(b);
    }
    out.push(b'"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_fuzz_never_panics() {
        let mut seed = 99u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as u32
        };
        for _ in 0..2_000_000 {
            let n = 1 + next() as usize % 22;
            let mut b: Vec<u8> = (0..n).map(|_| match next() % 4 { 0 => next() as u8, _ => 1 + (next() % 100) as u8 }).collect();
            if next() % 3 == 0 {
                b[0] = 0x80 + (next() % 128) as u8; // positive exponent range
            } else if next() % 2 == 0 {
                b[0] = (next() % 128) as u8;
                for x in &mut b[1..] {
                    *x = 101 - (*x).min(100); // negative digits
                }
                if n < 22 && next() % 2 == 0 {
                    b.push(102);
                }
            }
            let mut y = Vec::new();
            let _ = write_number(&mut y, &b);
        }
    }

    fn num(b: &[u8]) -> String {
        let mut o = Vec::new();
        write_number(&mut o, b).unwrap();
        String::from_utf8(o).unwrap()
    }

    #[test]
    fn numbers() {
        assert_eq!(num(&[0x80]), "0");
        assert_eq!(num(&[0xC2, 0x02, 0x18, 0x2E]), "123.45");
        assert_eq!(num(&[0xC1, 0x02]), "1");
        assert_eq!(num(&[0xC1, 0x0B]), "10");
        assert_eq!(num(&[0xC2, 0x02]), "100");
        assert_eq!(num(&[0xC0, 0x33]), "0.5");
        assert_eq!(num(&[0xC0, 0x02]), "0.01");
        assert_eq!(num(&[0xBF, 0x02]), "0.0001");
        assert_eq!(num(&[0x3E, 0x64, 0x66]), "-1");
        assert_eq!(num(&[0x3D, 0x64, 0x4E, 0x38, 0x66]), "-123.45");
        assert_eq!(num(&[0x3F, 0x10, 0x66]), "-0.85");
        assert_eq!(num(&[0x80, 0x02]), format!("0.{}1", "0".repeat(129)));
        assert_eq!(num(&[0x7F, 0x64, 0x66]), format!("-0.{}1", "0".repeat(129)));
        assert_eq!(num(&[0xFF, 0x0A]), format!("9{}", "0".repeat(124)));
        let mut o = Vec::new();
        assert!(write_number(&mut o, &[0xFF, 0x65]).is_err());
        assert!(write_number(&mut o, &[0x00]).is_err());
    }

    #[test]
    fn cp950_eudc() {
        let mut o = Vec::new();
        let n = write_text(&mut o, &[0xFA, 0x40, 0x8E, 0x40, 0x81, 0x40, 0xC6, 0xA1, 0xF9, 0xFE, 0xA4, 0xA4], TextCodec::Cp950, OnInvalid::Error).unwrap();
        assert_eq!((std::str::from_utf8(&o).unwrap(), n), ("\u{E000}\u{E311}\u{EEB8}\u{F6B1}▓中", 0));
        assert_eq!(cp950().get(0xFE, 0xFE), 0xE310);
        assert_eq!(cp950().get(0xA0, 0xFE), 0xEEB7);
        assert_eq!(cp950().get(0x8D, 0xFE), 0xF6B0);
        assert_eq!(cp950().get(0xC8, 0xFE), 0xF848);
    }

    #[test]
    fn utc_and_checks() {
        assert_eq!(to_utc((2024, 1, 1, 0, 0, 0, 0), 14 * 60), (2023, 12, 31, 10, 0, 0, 0));
        assert_eq!(to_utc((2023, 12, 31, 23, 0, 0, 0), -12 * 60), (2024, 1, 1, 11, 0, 0, 0));
        assert_eq!(to_utc((2024, 1, 1, 0, 0, 0, 0), 5 * 60 + 45), (2023, 12, 31, 18, 15, 0, 0));
        assert_eq!(to_utc((2024, 3, 1, 0, 30, 0, 7), 60), (2024, 2, 29, 23, 30, 0, 7));
        assert_eq!(to_utc((9999, 12, 31, 23, 0, 0, 0), -5 * 60).0, 10000);
        assert_eq!(to_utc((1, 1, 1, 0, 30, 0, 0), 60).0, 0);
        assert!(decimal_fits(b"0.3", 28, 10).is_ok());
        assert!(decimal_fits(b"0.33333333333", 28, 10).is_err());
        assert!(decimal_fits(b"99999999.99", 8, 2).is_ok());
        assert!(decimal_fits(b"100000000", 8, 2).is_err());
        assert!(decimal_fits(b"-0.01", 8, 2).is_ok());
        assert!(int_fits(b"9223372036854775807", i64::MIN as i128, i64::MAX as i128).is_ok());
        assert!(int_fits(b"9223372036854775808", i64::MIN as i128, i64::MAX as i128).is_err());
        assert!(int_fits(b"1.5", -100, 100).is_err());
        let mut o = Vec::new();
        write_text(&mut o, &[0x80, 0xE9], TextCodec::parse("iso-8859-1").unwrap(), OnInvalid::Error).unwrap();
        assert_eq!(o, [0xC2, 0x80, 0xC3, 0xA9]);
    }

    #[test]
    fn cesu8() {
        let mut o = Vec::new();
        // "a😀中" with the emoji as CESU-8 surrogates ED A0 BD ED B8 80
        let n = write_text(&mut o, &[b'a', 0xED, 0xA0, 0xBD, 0xED, 0xB8, 0x80, 0xE4, 0xB8, 0xAD], TextCodec::Cesu8, OnInvalid::Error).unwrap();
        assert_eq!((std::str::from_utf8(&o).unwrap(), n), ("a😀中", 0));
    }

    #[test]
    fn big5() {
        let mut o = Vec::new();
        let n = write_text(&mut o, &[0xA7, 0xDA, b'a', 0xA4, 0xA4], TextCodec::parse("big5").unwrap(), OnInvalid::Replace).unwrap();
        assert_eq!((std::str::from_utf8(&o).unwrap(), n), ("我a中", 0));
        o.clear();
        let n = write_text(&mut o, &[0xA7, b' '], TextCodec::parse("big5").unwrap(), OnInvalid::Replace).unwrap();
        assert_eq!(n, 1);
        assert!(write_text(&mut o, &[0xA7, b' '], TextCodec::parse("big5").unwrap(), OnInvalid::Error).is_err());
    }
}
