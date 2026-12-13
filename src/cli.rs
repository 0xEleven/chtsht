use clap::{Parser, Subcommand};

/// Offline-first CLI & TUI documentation indexer, RSS/sitemap reader, and Markdown viewer.
#[derive(Debug, Parser)]
#[command(name = "chtsht", version, about, long_about = None)]
pub struct Cli {
    /// Enable verbose debug logging to stderr (in CLI subcommands).
    #[arg(short, long, global = true)]
    pub verbose: bool,

    /// Disable automatic background sync and live web queries (pure offline mode).
    #[arg(long, global = true)]
    pub offline: bool,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Launch the interactive full-screen TUI (default when no subcommand is given).
    Tui {
        /// Optional initial search query to execute on startup.
        #[arg(short, long)]
        query: Option<String>,
    },

    /// Clone or pull configured Git repositories and incrementally update the FTS5 index.
    Sync {
        /// Sync only a specific repository by name.
        #[arg(short, long)]
        repo: Option<String>,

        /// Sync only repositories belonging to a specific category (e.g. hacktricks, ctf, privesc).
        #[arg(short, long)]
        category: Option<String>,

        /// Unshallow any previously shallow-cloned repos to full deep history (blobless).
        #[arg(long)]
        deepen: bool,

        /// Skip git operations and only rebuild/update the local FTS5 index.
        #[arg(long)]
        reindex_only: bool,
    },

    /// Inspect or upgrade configured Git repositories, local note directories, and feeds.
    Sources {
        #[command(subcommand)]
        action: SourcesAction,
    },

    /// Crawl configured sitemaps and RSS/Atom feeds into local Markdown and index them.
    Crawl {
        /// Crawl only a specific source by name.
        #[arg(short, long)]
        source: Option<String>,

        /// Maximum number of pages to fetch per source (overrides manifest default).
        #[arg(long)]
        max_pages: Option<usize>,
    },

    /// Search the local FTS5 index (or live web sources with --web) from the CLI.
    Search {
        /// Search query terms.
        #[arg(required = true)]
        query: Vec<String>,

        /// Search live web sources (DuckDuckGo & GitHub) instead of the local index.
        #[arg(long)]
        web: bool,

        /// Filter local search results by category.
        #[arg(short, long)]
        category: Option<String>,

        /// Maximum number of results to display.
        #[arg(short, long, default_value_t = 30)]
        limit: usize,

        /// Output results as JSON.
        #[arg(long)]
        json: bool,
    },

    /// Fetch a web URL, strip boilerplate, convert to clean CommonMark, and optionally save/index it.
    Fetch {
        /// Target HTTP/HTTPS URL to fetch.
        url: String,

        /// Save the fetched Markdown note locally and add it to the FTS5 index.
        #[arg(long)]
        save: bool,

        /// Category to assign when saving the fetched note.
        #[arg(short, long, default_value = "notes")]
        category: String,
    },

    /// Print the top matching offline guide directly to stdout.
    Show {
        /// Search query terms to locate the guide.
        #[arg(required = true)]
        query: Vec<String>,

        /// Filter by category.
        #[arg(short, long)]
        category: Option<String>,
    },

    /// Verify environment, config files, git, clipboard tools, and database health.
    Doctor,

    /// Check for or install the latest chtsht release in-place (no repo re-clone required).
    Update {
        /// Check whether a newer release is available without installing it.
        #[arg(long)]
        check: bool,

        /// Reinstall even if already on the latest version.
        #[arg(long)]
        force: bool,

        /// Install a specific release tag (e.g. v1.2.0) instead of latest.
        #[arg(long)]
        version: Option<String>,

        /// Build and install directly from GitHub via `cargo install --git` (no repo clone needed).
        #[arg(long)]
        from_source: bool,
    },

    /// Database maintenance operations (FTS5 optimize + VACUUM).
    Db {
        #[command(subcommand)]
        action: DbAction,
    },
}

#[derive(Debug, Subcommand)]
pub enum DbAction {
    /// Optimize the SQLite FTS5 inverted index and reclaim unused space.
    Optimize,
}

#[derive(Debug, Subcommand)]
pub enum SourcesAction {
    /// List all configured Git repositories, local note directories, and web feeds.
    List,

    /// Merge newly added built-in curated sources into existing repos.toml and feeds.toml.
    MergeDefaults,
}
