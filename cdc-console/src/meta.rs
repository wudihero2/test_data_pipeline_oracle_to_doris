//! What the "look up in Oracle" dialog shows about a source table: columns, PK / UK, indexes
//! and partitioning. The Oracle implementation is in oracle.rs (cargo feature `oracle`).

pub trait MetaSource: Send + Sync {
    /// None = no such table, or the account may not see it
    fn table_meta(&self, owner: &str, table: &str) -> Result<Option<TableMeta>, String>;
}

pub struct TableMeta {
    pub owner: String,
    pub table: String,
    pub columns: Vec<Column>,
    pub keys: Vec<Key>,
    pub indexes: Vec<Index>,
    /// None = not partitioned
    pub partitioning: Option<Partitioning>,
}

pub struct Column {
    pub id: String,
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    /// "PK", "UK" or "" (PK wins when a column is in both)
    pub key: &'static str,
}

pub struct Key {
    pub name: String,
    /// "PK" or "UK"
    pub kind: &'static str,
    /// "ENABLED" normally
    pub status: String,
    /// comma separated, in key order
    pub columns: String,
}

pub struct Index {
    pub name: String,
    pub unique: bool,
    /// "VALID", "N/A" (partitioned) or "UNUSABLE"
    pub status: String,
    pub columns: String,
}

impl Index {
    pub fn usable(&self) -> bool {
        self.status == "VALID" || self.status == "N/A"
    }
}

pub struct Partitioning {
    /// RANGE, LIST, HASH, ... ; with a sub-partitioning "RANGE / HASH"
    pub by: String,
    pub key_columns: String,
    pub count: String,
}
