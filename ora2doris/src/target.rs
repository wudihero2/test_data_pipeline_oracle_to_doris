//! The Doris target table: its schema (from the FE), plan-time compatibility checks
//! against the Oracle columns, and the per-value checks that stop silent data changes.
//!
//! Policy (data quality first):
//! * Anything that would lose information for every value of a column type is refused before
//!   a single row moves (plan error): DATE -> Doris DATE, TIMESTAMP(6) -> DATETIME(0),
//!   VARCHAR2(10 CHAR) -> VARCHAR(10) (Doris counts bytes), NUMBER -> FLOAT/DOUBLE ...
//! * Anything that depends on the value is checked per value and fails the whole job:
//!   a NUMBER that would be rounded or overflow its DECIMAL/integer target, text longer than
//!   the target in UTF-8 bytes. Doris itself would round decimals silently.
use serde_json::{Value, json};

use crate::doris::{self, BoxError};
use crate::engine::{ColPlan, Kind};

#[derive(Debug, Clone, PartialEq)]
pub enum TType {
    Bool,
    Int(&'static str, i128, i128),
    Float,
    Double,
    Decimal(u32, u32),
    Date,
    DateTime(u32),
    Char(usize),
    Varchar(usize),
    String,
    Json,
    Other(String),
}

#[derive(Debug, Clone)]
pub struct TCol {
    pub name: String,
    pub ty: TType,
    pub nullable: bool,
    pub type_text: String,
}

pub struct Schema {
    pub cols: Vec<TCol>,
    pub keys_type: String,
}

/// Value-level check applied to the text written for one column.
#[derive(Debug, Clone, Copy, Default)]
pub enum Check {
    #[default]
    None,
    Decimal { int_max: u32, scale: u32 },
    Int { min: i128, max: i128 },
    Bytes(usize),
}

fn parse_type(t: &str) -> TType {
    let t = t.trim().to_ascii_lowercase();
    let arg = |s: &str| -> Vec<u32> {
        s.split_once('(')
            .map(|(_, r)| r.trim_end_matches(')').split(',').filter_map(|x| x.trim().parse().ok()).collect())
            .unwrap_or_default()
    };
    let base = t.split('(').next().unwrap_or("").trim();
    match base {
        "boolean" => TType::Bool,
        "tinyint" if t == "tinyint(1)" => TType::Bool,
        "tinyint" => TType::Int("TINYINT", i8::MIN as i128, i8::MAX as i128),
        "smallint" => TType::Int("SMALLINT", i16::MIN as i128, i16::MAX as i128),
        "int" => TType::Int("INT", i32::MIN as i128, i32::MAX as i128),
        "bigint" => TType::Int("BIGINT", i64::MIN as i128, i64::MAX as i128),
        "largeint" => TType::Int("LARGEINT", i128::MIN, i128::MAX),
        "float" => TType::Float,
        "double" => TType::Double,
        "decimal" | "decimalv3" | "decimalv2" => {
            let a = arg(&t);
            TType::Decimal(*a.first().unwrap_or(&9), *a.get(1).unwrap_or(&0))
        }
        "date" | "datev2" => TType::Date,
        "datetime" | "datetimev2" => TType::DateTime(*arg(&t).first().unwrap_or(&0)),
        "char" => TType::Char(*arg(&t).first().unwrap_or(&1) as usize),
        "varchar" => TType::Varchar(*arg(&t).first().unwrap_or(&65533) as usize),
        "string" | "text" => TType::String,
        "json" | "jsonb" => TType::Json,
        _ => TType::Other(t),
    }
}

fn query(fe: &str, user: &str, pw: &str, db: &str, sql: &str) -> Result<Vec<Vec<Value>>, BoxError> {
    let body = json!({ "stmt": sql }).to_string();
    let (status, resp) = doris::request(
        "POST",
        &format!("{fe}/api/query/default_cluster/{db}"),
        user,
        pw,
        &[("Content-Type", "application/json".into())],
        body.as_bytes(),
    )?;
    let v: Value = serde_json::from_slice(&resp).map_err(|_| format!("FE query API HTTP {status}: {}", String::from_utf8_lossy(&resp)))?;
    if v["code"] != 0 {
        return Err(format!("FE query failed: {}", v["msg"]).into());
    }
    Ok(v["data"]["data"].as_array().cloned().unwrap_or_default().into_iter().map(|r| r.as_array().cloned().unwrap_or_default()).collect())
}

pub fn fetch(fe: &str, user: &str, pw: &str, db: &str, table: &str) -> Result<Schema, BoxError> {
    let esc = |s: &str| s.replace('\'', "''");
    let rows = query(
        fe,
        user,
        pw,
        db,
        &format!(
            "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE FROM information_schema.columns \
             WHERE TABLE_SCHEMA = '{}' AND TABLE_NAME = '{}' ORDER BY ORDINAL_POSITION",
            esc(db),
            esc(table)
        ),
    )?;
    if rows.is_empty() {
        return Err(format!("Doris table {db}.{table} not found (or no privilege)").into());
    }
    let cols = rows
        .iter()
        .map(|r| {
            let s = |i: usize| r.get(i).and_then(|v| v.as_str()).unwrap_or("").to_string();
            TCol { name: s(0), ty: parse_type(&s(1)), nullable: s(2) == "YES", type_text: s(1) }
        })
        .collect();
    let (_, body) = doris::request("GET", &format!("{fe}/api/{db}/{table}/_schema"), user, pw, &[], b"")?;
    let keys_type = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v["data"]["keysType"].as_str().map(str::to_string))
        .unwrap_or_default();
    Ok(Schema { cols, keys_type })
}

/// Result of matching the extract plan against the Doris table.
pub struct Mapping {
    /// Doris column names in CSV order (sent as the `columns` header)
    pub columns: Vec<String>,
    pub warnings: Vec<String>,
}

/// Matches columns by name and decides each column's value check. All incompatibilities are
/// reported together.
pub fn check_plan(plan: &mut [ColPlan], schema: &Schema, length_plan_check: bool) -> Result<Mapping, String> {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut columns = Vec::new();
    if matches!(schema.keys_type.as_str(), "UNIQUE_KEYS" | "AGG_KEYS") {
        warnings.push(format!(
            "target is a {} table: rows with the same key are merged, so Doris may end up with fewer rows than Oracle",
            schema.keys_type
        ));
    }
    for p in plan.iter_mut().filter(|p| !p.hidden) {
        let Some(t) = schema.cols.iter().find(|t| t.name.eq_ignore_ascii_case(&p.name)) else {
            errors.push(format!("column {}: no column with this name in the Doris table", p.name));
            continue;
        };
        columns.push(t.name.clone());
        let src = describe_src(p);
        let refuse = |why: String| format!("column {} ({src} -> Doris {}): {why}", p.name, t.type_text);
        let text_bytes = |p: &ColPlan, n: usize| -> Result<Check, String> {
            if length_plan_check && p.max_out > n {
                Err(refuse(format!(
                    "values can be up to {} UTF-8 bytes, Doris {} holds {n} bytes (length counts bytes, not characters); \
                     use VARCHAR({}) or STRING, or --length-check value",
                    p.max_out, t.type_text, p.max_out
                )))
            } else {
                Ok(Check::Bytes(n))
            }
        };
        let r: Result<Check, String> = match (&p.kind, &t.ty) {
            // numbers (NUMBER, and BOOLEAN shown as 0/1)
            (Kind::Num, TType::Decimal(pr, sc)) => Ok(Check::Decimal { int_max: pr - sc, scale: *sc }),
            (Kind::Num, TType::Int(_, lo, hi)) => Ok(Check::Int { min: *lo, max: *hi }),
            (Kind::Num, TType::Bool) => Ok(Check::Int { min: 0, max: 1 }),
            (Kind::Num, TType::Char(n) | TType::Varchar(n)) => Ok(Check::Bytes(*n)),
            (Kind::Num, TType::String) => Ok(Check::None),
            (Kind::Num, TType::Float | TType::Double) => {
                Err(refuse("NUMBER is decimal; FLOAT/DOUBLE would round it silently. Use DECIMAL or VARCHAR".into()))
            }
            // binary floats
            (Kind::BFloat, TType::Float | TType::Double) | (Kind::BDouble, TType::Double) => Ok(Check::None),
            (Kind::BDouble, TType::Float) => Err(refuse("BINARY_DOUBLE into FLOAT loses precision; use DOUBLE".into())),
            (Kind::BFloat | Kind::BDouble, TType::Char(n) | TType::Varchar(n)) => Ok(Check::Bytes(*n)),
            (Kind::BFloat | Kind::BDouble, TType::String) => Ok(Check::None),
            // dates and timestamps
            (Kind::Date | Kind::Ts, TType::Date) => {
                Err(refuse("Oracle DATE/TIMESTAMP carry a time of day; Doris DATE would drop it. Use DATETIME".into()))
            }
            (Kind::Date, TType::DateTime(_)) => Ok(Check::None),
            (Kind::Ts, TType::DateTime(q)) => {
                let need = (p.scale.max(0) as u32).min(6);
                if *q < need {
                    Err(refuse(format!("fractional seconds: source keeps {need} digits, DATETIME({q}) would drop them; use DATETIME({need})")))
                } else {
                    Ok(Check::None)
                }
            }
            (Kind::Date | Kind::Ts, TType::Char(n) | TType::Varchar(n)) => text_bytes(p, *n),
            (Kind::Date | Kind::Ts, TType::String) => Ok(Check::None),
            // text (CHAR/VARCHAR2/NCHAR/CLOB/LONG/RAW/ROWID/INTERVAL)
            (Kind::Text, TType::Char(n) | TType::Varchar(n)) => text_bytes(p, *n),
            (Kind::Text, TType::String | TType::Json) => Ok(Check::None),
            (Kind::Text, TType::Decimal(pr, sc)) => Ok(Check::Decimal { int_max: pr - sc, scale: *sc }),
            (Kind::Text, TType::Int(_, lo, hi)) => Ok(Check::Int { min: *lo, max: *hi }),
            (Kind::Text, TType::DateTime(_) | TType::Date | TType::Bool | TType::Float | TType::Double) => {
                warnings.push(format!("column {}: text -> Doris {}; Doris strict mode rejects values it cannot parse", p.name, t.type_text));
                Ok(Check::None)
            }
            _ => Err(refuse("no lossless conversion".into())),
        };
        match r {
            Ok(c) => p.check = c,
            Err(e) => errors.push(e),
        }
        if !t.nullable && p.nullable {
            warnings.push(format!("column {}: Oracle allows NULL, Doris column is NOT NULL (a NULL fails the load)", p.name));
        }
    }
    let mapped: Vec<&String> = columns.iter().collect();
    for t in &schema.cols {
        if !mapped.iter().any(|m| m.eq_ignore_ascii_case(&t.name)) {
            if t.nullable {
                warnings.push(format!("Doris column {} has no source column and will be NULL", t.name));
            } else {
                errors.push(format!("Doris column {} is NOT NULL and has no source column", t.name));
            }
        }
    }
    if errors.is_empty() { Ok(Mapping { columns, warnings }) } else { Err(errors.join("\n  ")) }
}

fn describe_src(p: &ColPlan) -> String {
    match p.kind {
        Kind::Num if p.prec > 0 && p.scale != -127 => format!("NUMBER({},{})", p.prec, p.scale),
        Kind::Ts => format!("{}({})", p.type_name, p.scale),
        _ => p.type_name.to_string(),
    }
}
