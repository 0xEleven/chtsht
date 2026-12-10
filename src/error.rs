use std::path::PathBuf;
use thiserror::Error;

/// Domain-level result alias used across all library/core/tui modules.
pub type Result<T> = std::result::Result<T, ChtshtError>;

/// Typed domain errors for `chtsht`.
#[derive(Debug, Error)]
pub enum ChtshtError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("HTTP request error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("URL parse error: {0}")]
    Url(#[from] url::ParseError),

    #[error("TOML deserialization error: {0}")]
    TomlDe(#[from] toml::de::Error),

    #[error("TOML serialization error: {0}")]
    TomlSer(#[from] toml::ser::Error),

    #[error("YAML parse error: {0}")]
    Yaml(#[from] serde_yaml::Error),

    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("CSV parse error: {0}")]
    Csv(#[from] csv::Error),

    #[error("XML parse error: {0}")]
    Xml(#[from] quick_xml::Error),

    #[error("Feed parse error: {0}")]
    Feed(#[from] feed_rs::parser::ParseFeedError),

    #[error("Git operation failed for '{repo}': {message}")]
    Git { repo: String, message: String },

    #[error("Configuration error at {path}: {message}")]
    Config { path: PathBuf, message: String },

    #[error("Clipboard error: {0}")]
    Clipboard(String),

    #[error("Task join error: {0}")]
    Join(#[from] tokio::task::JoinError),

    #[error("Invalid input: {0}")]
    InvalidInput(String),
}
