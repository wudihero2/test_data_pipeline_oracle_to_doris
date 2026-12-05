//! Source-table metadata from the Oracle data dictionary (ALL_* views), through the same OCI
//! layer ora2doris uses. Needs the Oracle Instant Client at run time and an account that can
//! see the tables (SELECT on them, or SELECT ANY DICTIONARY / SELECT_CATALOG_ROLE).

use crate::meta::{Column, Index, Key, MetaSource, Partitioning, TableMeta};
use ora2doris::oci::{Conn, Env};
use std::sync::Mutex;

pub struct Oracle {
    env: &'static Env,
    dsn: String,
    user: String,
    password: String,
    idle: Mutex<Vec<Conn<'static>>>,
}

type Rows = Vec<Vec<String>>;

impl Oracle {
    /// Connects once to check the settings.
    pub fn open(dsn: &str, user: &str, password: &str) -> Result<Oracle, String> {
        let env: &'static Env = Box::leak(Box::new(Env::new(Some("AL32UTF8"), Some("AL32UTF8")).map_err(|e| format!("Oracle client: {e}"))?));
        let o = Oracle { env, dsn: dsn.into(), user: user.into(), password: password.into(), idle: Mutex::new(Vec::new()) };
        o.query("SELECT 1 FROM dual", &[])?;
        Ok(o)
    }

    fn query(&self, sql: &str, binds: &[&str]) -> Result<Rows, String> {
        let pooled = self.idle.lock().unwrap().pop();
        let c = match pooled {
            Some(c) => c,
            None => Conn::connect(self.env, &self.user, &self.password, &self.dsn).map_err(|e| format!("Oracle {}: {e}", self.dsn))?,
        };
        let rows = c.query_strings(sql, binds).map_err(|e| format!("Oracle: {e}"))?;
        let mut idle = self.idle.lock().unwrap();
        if idle.len() < 2 {
            idle.push(c);
        }
        Ok(rows.into_iter().map(|r| r.into_iter().map(Option::unwrap_or_default).collect()).collect())
    }
}

const TABLE: &str = "SELECT partitioned FROM all_tables WHERE owner = :1 AND table_name = :2";

const COLUMNS: &str = "SELECT TO_CHAR(column_id), column_name, data_type || CASE \
      WHEN data_type IN ('VARCHAR2', 'NVARCHAR2', 'CHAR', 'NCHAR') THEN '(' || char_length || CASE WHEN char_used = 'C' THEN ' CHAR' END || ')' \
      WHEN data_type = 'RAW' THEN '(' || data_length || ')' \
      WHEN data_type = 'NUMBER' AND data_precision IS NOT NULL THEN '(' || data_precision || NVL2(NULLIF(data_scale, 0), ',' || data_scale, '') || ')' \
    END, nullable \
    FROM all_tab_columns WHERE owner = :1 AND table_name = :2 ORDER BY column_id";

const KEYS: &str = "SELECT c.constraint_name, c.constraint_type, c.status, \
      LISTAGG(cc.column_name, ', ') WITHIN GROUP (ORDER BY cc.position) \
    FROM all_constraints c JOIN all_cons_columns cc \
      ON cc.owner = c.owner AND cc.constraint_name = c.constraint_name AND cc.table_name = c.table_name \
    WHERE c.owner = :1 AND c.table_name = :2 AND c.constraint_type IN ('P', 'U') \
    GROUP BY c.constraint_name, c.constraint_type, c.status ORDER BY c.constraint_type, c.constraint_name";

const INDEXES: &str = "SELECT i.index_name, i.uniqueness, i.status, \
      LISTAGG(ic.column_name, ', ') WITHIN GROUP (ORDER BY ic.column_position) \
    FROM all_indexes i JOIN all_ind_columns ic ON ic.index_owner = i.owner AND ic.index_name = i.index_name \
    WHERE i.table_owner = :1 AND i.table_name = :2 \
    GROUP BY i.index_name, i.uniqueness, i.status ORDER BY i.uniqueness DESC, i.index_name";

const PART: &str = "SELECT p.partitioning_type, p.subpartitioning_type, TO_CHAR(p.partition_count), \
      (SELECT LISTAGG(k.column_name, ', ') WITHIN GROUP (ORDER BY k.column_position) FROM all_part_key_columns k \
        WHERE k.owner = p.owner AND k.name = p.table_name AND k.object_type = 'TABLE') \
    FROM all_part_tables p WHERE p.owner = :1 AND p.table_name = :2";

impl MetaSource for Oracle {
    fn table_meta(&self, owner: &str, table: &str) -> Result<Option<TableMeta>, String> {
        // unquoted Oracle names are stored in upper case
        let (owner, table) = (owner.to_uppercase(), table.to_uppercase());
        let b = [owner.as_str(), table.as_str()];
        let Some(t) = self.query(TABLE, &b)?.into_iter().next() else {
            return Ok(None);
        };
        let keys: Vec<Key> = self
            .query(KEYS, &b)?
            .into_iter()
            .map(|r| Key { name: r[0].clone(), kind: if r[1] == "P" { "PK" } else { "UK" }, status: r[2].clone(), columns: r[3].clone() })
            .collect();
        let in_key = |kind: &str, col: &str| keys.iter().any(|k| k.kind == kind && k.columns.split(", ").any(|c| c == col));
        let columns = self
            .query(COLUMNS, &b)?
            .into_iter()
            .map(|r| Column {
                key: if in_key("PK", &r[1]) { "PK" } else if in_key("UK", &r[1]) { "UK" } else { "" },
                id: r[0].clone(),
                name: r[1].clone(),
                data_type: r[2].clone(),
                nullable: r[3] == "Y",
            })
            .collect();
        let indexes = self
            .query(INDEXES, &b)?
            .into_iter()
            .map(|r| Index { name: r[0].clone(), unique: r[1] == "UNIQUE", status: r[2].clone(), columns: r[3].clone() })
            .collect();
        let partitioning = if t[0] == "YES" {
            self.query(PART, &b)?.into_iter().next().map(|r| Partitioning {
                by: if r[1].is_empty() || r[1] == "NONE" { r[0].clone() } else { format!("{} / {}", r[0], r[1]) },
                count: r[2].clone(),
                key_columns: r[3].clone(),
            })
        } else {
            None
        };
        Ok(Some(TableMeta { owner, table, columns, keys, indexes, partitioning }))
    }
}
