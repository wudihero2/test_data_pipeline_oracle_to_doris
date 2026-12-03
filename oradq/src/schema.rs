//! Both table definitions, paired by column name, and how each pair is compared.

#[derive(Clone, Debug)]
pub struct OraCol {
    pub name: String,
    pub data_type: String,
    /// bytes
    pub data_length: i64,
    /// characters (CHAR/VARCHAR2/NCHAR/NVARCHAR2)
    pub char_length: i64,
    pub precision: Option<i64>,
    pub scale: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct DorisCol {
    pub name: String,
    /// lower case base type: bigint, decimal, datetime, varchar ...
    pub data_type: String,
    /// full type: decimalv3(18, 4), datetime(6), varchar(100) ...
    pub column_type: String,
}

/// The canonical text both sides are reduced to, decided by the Doris column type.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Canon {
    Int,
    Bool,
    Decimal { p: u32, s: u32 },
    /// FLOAT/DOUBLE, compared rounded to `--float-scale` decimals
    Float,
    Date,
    DateTime { frac: u32 },
    Text,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OraKind {
    Number,
    BinFloat,
    Date,
    /// TIMESTAMP(p), with the time zone already removed (SYS_EXTRACT_UTC) when `tz`
    Timestamp { tz: bool },
    Char,
    NChar,
    Clob,
    NClob,
    Boolean,
}

#[derive(Clone, Debug)]
pub struct Pair {
    pub ora: OraCol,
    pub doris: DorisCol,
    pub kind: OraKind,
    pub canon: Canon,
    pub is_pk: bool,
}

pub const ORA_COLUMNS_SQL: &str = "\
SELECT column_name, data_type, TO_CHAR(data_length), TO_CHAR(char_length), TO_CHAR(data_precision), TO_CHAR(data_scale)
FROM all_tab_columns
WHERE owner = NVL(:1, SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')) AND table_name = :2
ORDER BY column_id";

pub const ORA_PK_SQL: &str = "\
SELECT cc.column_name FROM all_constraints c
JOIN all_cons_columns cc ON cc.owner = c.owner AND cc.constraint_name = c.constraint_name
WHERE c.owner = NVL(:1, SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')) AND c.table_name = :2 AND c.constraint_type = 'P'
ORDER BY cc.position";

pub fn ora_col(r: &[Option<String>]) -> OraCol {
    let g = |i: usize| r[i].clone().unwrap_or_default();
    let n = |i: usize| r[i].as_ref().and_then(|v| v.parse::<i64>().ok());
    OraCol {
        name: g(0),
        data_type: g(1),
        data_length: n(2).unwrap_or(0),
        char_length: n(3).unwrap_or(0),
        precision: n(4),
        scale: n(5),
    }
}

fn ora_kind(c: &OraCol) -> Result<OraKind, String> {
    let t = c.data_type.as_str();
    Ok(match t {
        "NUMBER" | "FLOAT" | "INTEGER" => OraKind::Number,
        "BINARY_FLOAT" | "BINARY_DOUBLE" => OraKind::BinFloat,
        "DATE" => OraKind::Date,
        "CHAR" | "VARCHAR2" | "VARCHAR" => OraKind::Char,
        "NCHAR" | "NVARCHAR2" => OraKind::NChar,
        "CLOB" => OraKind::Clob,
        "NCLOB" => OraKind::NClob,
        "BOOLEAN" => OraKind::Boolean,
        _ if t.starts_with("TIMESTAMP") => OraKind::Timestamp { tz: t.contains("TIME ZONE") },
        _ => return Err(format!("Oracle type {t} is not compared")),
    })
}

/// "decimalv3(18, 4)" -> (18, 4); "datetime(6)" -> (6, 0)
fn type_args(t: &str) -> (Option<u32>, Option<u32>) {
    let Some(i) = t.find('(') else { return (None, None) };
    let inner = t[i + 1..].trim_end_matches(')');
    let mut it = inner.split(',').map(|x| x.trim().parse::<u32>().ok());
    (it.next().flatten(), it.next().flatten())
}

fn canon(d: &DorisCol) -> Result<Canon, String> {
    let t = d.data_type.to_ascii_lowercase();
    let full = d.column_type.to_ascii_lowercase();
    Ok(match t.as_str() {
        "tinyint" | "smallint" | "int" | "bigint" | "largeint" | "bigint unsigned" => Canon::Int,
        "boolean" => Canon::Bool,
        "decimal" | "decimalv2" | "decimalv3" => {
            let (p, s) = type_args(&full);
            Canon::Decimal { p: p.unwrap_or(27), s: s.unwrap_or(9) }
        }
        "float" | "double" => Canon::Float,
        "date" | "datev2" => Canon::Date,
        "datetime" | "datetimev2" => Canon::DateTime { frac: type_args(&full).0.unwrap_or(0).min(6) },
        "char" | "varchar" | "string" | "text" => Canon::Text,
        _ => return Err(format!("Doris type {full} is not compared")),
    })
}

/// Can this Oracle kind be reduced to that canonical text in SQL?
fn compatible(k: OraKind, c: Canon) -> bool {
    use Canon as C;
    use OraKind as K;
    match c {
        C::Int | C::Decimal { .. } | C::Float => matches!(k, K::Number | K::BinFloat | K::Boolean),
        C::Bool => matches!(k, K::Number | K::Boolean),
        C::Date | C::DateTime { .. } => matches!(k, K::Date | K::Timestamp { .. }),
        C::Text => true,
    }
}

pub struct Paired {
    pub pairs: Vec<Pair>,
    /// (column, reason) left out of the comparison
    pub skipped: Vec<(String, String)>,
    pub only_oracle: Vec<String>,
    pub only_doris: Vec<String>,
}

pub fn pair(ora: &[OraCol], doris: &[DorisCol], pk: &[String], only: &[String], exclude: &[String]) -> Result<Paired, String> {
    let up = |s: &str| s.to_ascii_uppercase();
    let pk: Vec<String> = pk.iter().map(|p| up(p)).collect();
    let only: Vec<String> = only.iter().map(|p| up(p)).collect();
    let exclude: Vec<String> = exclude.iter().map(|p| up(p)).collect();
    let mut pairs = Vec::new();
    let mut skipped = Vec::new();
    let mut only_oracle = Vec::new();
    for o in ora {
        let name = up(&o.name);
        let is_pk = pk.contains(&name);
        if !is_pk && (exclude.contains(&name) || (!only.is_empty() && !only.contains(&name))) {
            continue;
        }
        let Some(d) = doris.iter().find(|d| up(&d.name) == name) else {
            if is_pk {
                return Err(format!("key column {name} is not in the Doris table"));
            }
            only_oracle.push(o.name.clone());
            continue;
        };
        let res = ora_kind(o).and_then(|k| canon(d).map(|c| (k, c))).and_then(|(k, c)| {
            if compatible(k, c) { Ok((k, c)) } else { Err(format!("Oracle {} -> Doris {} is not compared", o.data_type, d.column_type)) }
        });
        match res {
            Ok((kind, canon)) => {
                if is_pk && matches!(kind, OraKind::Clob | OraKind::NClob) {
                    return Err(format!("key column {name}: LOB keys are not supported"));
                }
                pairs.push(Pair { ora: o.clone(), doris: d.clone(), kind, canon, is_pk })
            }
            Err(e) if is_pk => return Err(format!("key column {name}: {e}")),
            Err(e) => skipped.push((o.name.clone(), e)),
        }
    }
    for p in &pk {
        if !pairs.iter().any(|x| up(&x.ora.name) == *p) {
            return Err(format!("key column {p} is not in the Oracle table"));
        }
    }
    for c in &only {
        if !ora.iter().any(|o| up(&o.name) == *c) {
            return Err(format!("--columns {c}: no such Oracle column"));
        }
    }
    let only_doris = doris.iter().filter(|d| !ora.iter().any(|o| up(&o.name) == up(&d.name))).map(|d| d.name.clone()).collect();
    // key columns first, in key order; then the rest in table order
    pairs.sort_by_key(|p| match pk.iter().position(|k| *k == up(&p.ora.name)) {
        Some(i) => i,
        None => usize::MAX,
    });
    Ok(Paired { pairs, skipped, only_oracle, only_doris })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args() {
        assert_eq!(type_args("decimalv3(18, 4)"), (Some(18), Some(4)));
        assert_eq!(type_args("datetime(6)"), (Some(6), None));
        assert_eq!(type_args("datetime"), (None, None));
    }
}
