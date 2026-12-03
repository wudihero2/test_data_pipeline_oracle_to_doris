//! Row compare: the Oracle value (exactly the text ora2doris loads) and the Doris value (MySQL
//! protocol text) are brought to one form per Doris column type, then compared.
use crate::schema::Canon;

/// Plain decimal text: no '+', no leading zeros, no trailing fraction zeros, "-0" -> "0".
pub fn decimal(s: &str) -> Option<String> {
    let s = s.trim();
    let (neg, body) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    if body.contains(['e', 'E']) {
        return None;
    }
    let (int, frac) = body.split_once('.').unwrap_or((body, ""));
    if int.is_empty() && frac.is_empty() || !int.bytes().all(|b| b.is_ascii_digit()) || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let int = int.trim_start_matches('0');
    let frac = frac.trim_end_matches('0');
    let int = if int.is_empty() { "0" } else { int };
    let mut out = String::with_capacity(s.len());
    if neg && (int != "0" || !frac.is_empty()) {
        out.push('-');
    }
    out.push_str(int);
    if !frac.is_empty() {
        out.push('.');
        out.push_str(frac);
    }
    Some(out)
}

/// "YYYY-MM-DD HH:MM:SS[.f]" -> (date, time, fraction padded to 9 digits)
fn split_dt(s: &str) -> Option<(&str, &str, String)> {
    let s = s.trim();
    let (date, rest) = match s.split_once([' ', 'T']) {
        Some((d, r)) => (d, r),
        None => (s, "00:00:00"),
    };
    let (time, frac) = rest.split_once('.').unwrap_or((rest, ""));
    if date.len() != 10 || time.len() != 8 || frac.len() > 9 || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((date, time, format!("{frac:0<9}")))
}

#[derive(Debug, PartialEq)]
pub enum Norm {
    Null,
    Text(Vec<u8>),
    Float(f64),
}

pub fn norm(canon: Canon, v: Option<&[u8]>) -> Norm {
    let Some(v) = v else { return Norm::Null };
    let s = match std::str::from_utf8(v) {
        Ok(s) => s,
        Err(_) => return Norm::Text(v.to_vec()),
    };
    let t = |x: String| Norm::Text(x.into_bytes());
    match canon {
        Canon::Text => Norm::Text(v.to_vec()),
        Canon::Int | Canon::Decimal { .. } => decimal(s).map(t).unwrap_or_else(|| Norm::Text(v.to_vec())),
        Canon::Bool => match s.trim().to_ascii_lowercase().as_str() {
            "1" | "true" => t("1".into()),
            "0" | "false" => t("0".into()),
            _ => Norm::Text(v.to_vec()),
        },
        Canon::Float => s.trim().parse::<f64>().map(Norm::Float).unwrap_or_else(|_| Norm::Text(v.to_vec())),
        Canon::Date => match split_dt(s) {
            // a time of day on a DATE value is a difference: keep it visible
            Some((d, time, frac)) if time == "00:00:00" && frac == "000000000" => t(d.to_string()),
            Some((d, time, frac)) => t(format!("{d} {time}.{frac}")),
            None => Norm::Text(v.to_vec()),
        },
        Canon::DateTime { .. } => match split_dt(s) {
            Some((d, time, frac)) => t(format!("{d} {time}.{frac}")),
            None => Norm::Text(v.to_vec()),
        },
    }
}

pub fn equal(a: &Norm, b: &Norm, tol: f64) -> bool {
    match (a, b) {
        (Norm::Float(x), Norm::Float(y)) => x == y || (x - y).abs() <= tol * x.abs().max(y.abs()) || (x.is_nan() && y.is_nan()),
        _ => a == b,
    }
}

/// Key part of a row: normalized text (floats are not used as keys).
pub fn key_text(canon: Canon, v: Option<&[u8]>) -> Vec<u8> {
    match norm(canon, v) {
        Norm::Null => b"\\N".to_vec(),
        Norm::Text(t) => t,
        Norm::Float(f) => f.to_string().into_bytes(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimals() {
        assert_eq!(decimal("0012.3400").unwrap(), "12.34");
        assert_eq!(decimal("-0.50").unwrap(), "-0.5");
        assert_eq!(decimal(".5").unwrap(), "0.5");
        assert_eq!(decimal("-0.000").unwrap(), "0");
        assert_eq!(decimal("100").unwrap(), "100");
        assert_eq!(decimal("+7.").unwrap(), "7");
        assert!(decimal("1e5").is_none());
        assert!(decimal("abc").is_none());
    }

    #[test]
    fn datetimes() {
        let dt = Canon::DateTime { frac: 6 };
        assert_eq!(norm(dt, Some(b"2021-03-05 16:04:17")), norm(dt, Some(b"2021-03-05 16:04:17.000000")));
        assert_eq!(norm(dt, Some(b"2021-03-05 16:04:17.12")), norm(dt, Some(b"2021-03-05 16:04:17.120")));
        assert_ne!(norm(dt, Some(b"2021-03-05 16:04:17.12")), norm(dt, Some(b"2021-03-05 16:04:17.121")));
        assert_eq!(norm(Canon::Date, Some(b"2021-03-05 00:00:00")), norm(Canon::Date, Some(b"2021-03-05")));
        assert_ne!(norm(Canon::Date, Some(b"2021-03-05 10:00:00")), norm(Canon::Date, Some(b"2021-03-05")));
    }

    #[test]
    fn floats() {
        let a = norm(Canon::Float, Some(b"0.1"));
        let b = norm(Canon::Float, Some(b"0.10000000000000001"));
        assert!(equal(&a, &b, 1e-12));
        assert!(!equal(&a, &norm(Canon::Float, Some(b"0.1000001")), 1e-12));
        assert!(!equal(&Norm::Null, &norm(Canon::Float, Some(b"0")), 1e-12));
    }
}
