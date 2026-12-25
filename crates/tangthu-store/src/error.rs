//! Error types for `tangthu-store`.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("SQLite ledger error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("Arrow IPC error: {0}")]
    Arrow(#[from] arrow_schema::ArrowError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("YAML frontmatter error: {0}")]
    Yaml(String),
    #[error("schema invariant violated: {0}")]
    SchemaInvariant(String),
    #[error("invalid data: {0}")]
    InvalidData(String),
    #[error("embedding error: {0}")]
    Embedding(String),
    #[error("watcher error: {0}")]
    Watch(String),
}
