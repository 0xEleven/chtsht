use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Full indexed document stored in SQLite.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Document {
    pub id: i64,
    pub filepath: String,
    pub repo: String,
    pub category: String,
    pub title: String,
    pub sha256: String,
    pub normalized: String,
    pub updated_at: i64,
}

/// Lightweight search hit returned by FTS5 BM25 queries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub id: i64,
    pub filepath: String,
    pub repo: String,
    pub category: String,
    pub title: String,
    pub snippet: String,
    pub score: f64,
    #[serde(default)]
    pub doc_len: usize,
}

/// A fenced code block extracted from a Markdown document.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeBlock {
    pub index: usize,
    pub language: String,
    pub raw_code: String,
    pub heading: String,
    pub line_start: usize,
}

/// Repository specification from `~/.config/chtsht/repos.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoSpec {
    pub name: String,
    pub url: String,
    pub category: String,
    #[serde(default = "default_format")]
    pub format: String,
    #[serde(default)]
    pub sparse_paths: Option<Vec<String>>,
}

fn default_format() -> String {
    "markdown".to_string()
}

/// Local notes directory specification from `~/.config/chtsht/repos.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalSourceSpec {
    pub name: String,
    pub path: String,
    pub category: String,
    #[serde(default = "default_format")]
    pub format: String,
}

/// Wrapper for deserializing `repos.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReposManifest {
    #[serde(default)]
    pub repos: Vec<RepoSpec>,
    #[serde(default)]
    pub local: Vec<LocalSourceSpec>,
}

/// Type of web crawl source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FeedKind {
    Sitemap,
    Rss,
}

/// Web feed or sitemap specification from `~/.config/chtsht/feeds.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedSpec {
    pub name: String,
    pub kind: FeedKind,
    pub url: String,
    pub category: String,
    #[serde(default)]
    pub include_prefix: Option<String>,
    #[serde(default)]
    pub include_contains: Option<String>,
    #[serde(default)]
    pub max_pages: Option<usize>,
}

/// Wrapper for deserializing `feeds.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FeedsManifest {
    #[serde(default)]
    pub sources: Vec<FeedSpec>,
}

/// Result returned from on-demand live web search (DuckDuckGo or GitHub).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveSearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub source: String,
}

/// Result of fetching and converting a web page to CommonMark.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchedPage {
    pub url: String,
    pub title: String,
    pub markdown: String,
    pub saved_path: Option<PathBuf>,
}

/// Summary statistics from an indexing run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IndexStats {
    pub scanned: usize,
    pub indexed: usize,
    pub skipped: usize,
    pub deleted: usize,
    pub errors: usize,
}

/// Progress & status events emitted by background sync/crawl/index tasks.
#[derive(Debug, Clone)]
pub enum SyncEvent {
    Started { total: usize, label: String },
    Progress { item: String, message: String },
    ItemDone { item: String, detail: String },
    ItemFailed { item: String, error: String },
    IndexStats(IndexStats),
}
