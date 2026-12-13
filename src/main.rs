mod cli;
mod config;
mod core;
mod error;
mod tui;

use anyhow::Context;
use clap::Parser;
use cli::{Cli, Commands, DbAction, SourcesAction};
use config::AppPaths;
use core::crawler::crawl_feeds;
use core::fetcher::{build_http_client, fetch_url, save_fetched_page};
use core::indexer::{
    count_documents, get_document_by_id, list_categories, open_db, optimize_database, reindex_all,
};
use core::live_search::live_web_search;
use core::models::SyncEvent;
use core::search::search_documents;
use core::sync::sync_repos;
use core::updater::{run_self_update, UpdateOutcome, CURRENT_VERSION};
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    install_panic_hook();

    let cli = Cli::parse();
    let is_tui = matches!(cli.command, None | Some(Commands::Tui { .. }));
    if !is_tui {
        init_tracing(cli.verbose);
    }

    let paths = AppPaths::resolve().context("Failed to resolve XDG paths")?;
    paths
        .ensure_initialized()
        .context("Failed to initialize config/data directories")?;

    match cli.command {
        None => {
            tui::app::run_tui(paths, None, cli.offline)
                .await
                .context("TUI runtime error")?;
        }
        Some(Commands::Tui { query }) => {
            tui::app::run_tui(paths, query, cli.offline)
                .await
                .context("TUI runtime error")?;
        }
        Some(Commands::Sync {
            repo,
            category,
            deepen,
            reindex_only,
        }) => {
            run_cli_sync(
                &paths,
                repo.as_deref(),
                category.as_deref(),
                deepen,
                reindex_only,
            )
            .await?;
        }
        Some(Commands::Sources { action }) => {
            run_cli_sources(&paths, action)?;
        }
        Some(Commands::Crawl { source, max_pages }) => {
            run_cli_crawl(&paths, source.as_deref(), max_pages).await?;
        }
        Some(Commands::Search {
            query,
            web,
            category,
            limit,
            json,
        }) => {
            let joined = query.join(" ");
            run_cli_search(&paths, &joined, web, category.as_deref(), limit, json).await?;
        }
        Some(Commands::Fetch {
            url,
            save,
            category,
        }) => {
            run_cli_fetch(&paths, &url, save, &category).await?;
        }
        Some(Commands::Show { query, category }) => {
            run_cli_show(&paths, &query.join(" "), category.as_deref())?;
        }
        Some(Commands::Doctor) => {
            run_cli_doctor(&paths)?;
        }
        Some(Commands::Update {
            check,
            force,
            version,
            from_source,
        }) => {
            if cli.offline {
                anyhow::bail!("Cannot run `chtsht update` while `--offline` is set.");
            }
            run_cli_update(&paths, check, force, version.as_deref(), from_source).await?;
        }
        Some(Commands::Db { action }) => match action {
            DbAction::Optimize => {
                let before = std::fs::metadata(&paths.db_path)
                    .map(|m| m.len())
                    .unwrap_or(0);
                optimize_database(&paths.db_path).context("Failed to optimize SQLite database")?;
                let after = std::fs::metadata(&paths.db_path)
                    .map(|m| m.len())
                    .unwrap_or(0);
                println!(
                    "Database optimized (FTS5 + VACUUM): {:.1} MiB -> {:.1} MiB",
                    before as f64 / (1024.0 * 1024.0),
                    after as f64 / (1024.0 * 1024.0)
                );
            }
        },
    }

    Ok(())
}

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tui::app::restore_terminal_state();
        default_hook(info);
    }));
}

fn init_tracing(verbose: bool) {
    let filter = if verbose {
        EnvFilter::new("chtsht=debug,warn")
    } else {
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("chtsht=warn"))
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

fn run_cli_sources(paths: &AppPaths, action: SourcesAction) -> anyhow::Result<()> {
    match action {
        SourcesAction::List => {
            let repos_manifest = paths.load_repos().context("Failed to load repos.toml")?;
            let feeds_manifest = paths.load_feeds().context("Failed to load feeds.toml")?;

            println!(
                "Git Repositories ({}) — {}:",
                repos_manifest.repos.len(),
                paths.repos_toml.display()
            );
            for repo in &repos_manifest.repos {
                let installed = if paths.repos_dir.join(&repo.name).join(".git").exists() {
                    "synced"
                } else {
                    "not cloned"
                };
                println!(
                    "  - {:<28} [{:<10}] ({:<10}) {}",
                    repo.name, repo.category, installed, repo.url
                );
            }

            println!("\nLocal Note Directories ({}):", repos_manifest.local.len());
            for local in &repos_manifest.local {
                println!(
                    "  - {:<28} [{:<10}] {}",
                    local.name, local.category, local.path
                );
            }

            println!(
                "\nWeb Feeds & Sitemaps ({}) — {}:",
                feeds_manifest.sources.len(),
                paths.feeds_toml.display()
            );
            for feed in &feeds_manifest.sources {
                println!(
                    "  - {:<28} [{:<10}] {:?} {}",
                    feed.name, feed.category, feed.kind, feed.url
                );
            }
            Ok(())
        }
        SourcesAction::MergeDefaults => {
            let summary = paths
                .merge_default_sources()
                .context("Failed to merge default sources")?;
            println!(
                "Merged built-in sources: +{} repos, +{} local folders, +{} feeds.",
                summary.repos_added, summary.local_added, summary.feeds_added
            );
            println!("  repos.toml: {}", paths.repos_toml.display());
            println!("  feeds.toml: {}", paths.feeds_toml.display());
            println!("Run `chtsht sync` (or `chtsht sync --category hacktricks`) to fetch and index.");
            Ok(())
        }
    }
}

async fn run_cli_sync(
    paths: &AppPaths,
    repo_filter: Option<&str>,
    category_filter: Option<&str>,
    deepen: bool,
    reindex_only: bool,
) -> anyhow::Result<()> {
    let manifest = paths.load_repos().context("Failed to load repos.toml")?;
    let selected: Vec<_> = manifest
        .repos
        .iter()
        .filter(|r| repo_filter.is_none_or(|name| r.name.eq_ignore_ascii_case(name)))
        .filter(|r| category_filter.is_none_or(|cat| r.category.eq_ignore_ascii_case(cat)))
        .cloned()
        .collect();

    if !reindex_only {
        let (tx, mut rx) = mpsc::channel::<SyncEvent>(64);
        let printer = tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                match ev {
                    SyncEvent::Started { total, label } => eprintln!("==> {label} ({total})"),
                    SyncEvent::Progress { item, message } => eprintln!("  [..] {item}: {message}"),
                    SyncEvent::ItemDone { item, detail } => eprintln!("  [OK] {item}: {detail}"),
                    SyncEvent::ItemFailed { item, error } => eprintln!("  [ERR] {item}: {error}"),
                    SyncEvent::IndexStats(_) => {}
                }
            }
        });

        let summary = sync_repos(paths, &selected, deepen, Some(tx))
            .await
            .context("Repository sync failed")?;
        let _ = printer.await;
        if summary.failed.is_empty() {
            paths.record_sync_now();
        }
        eprintln!(
            "Git sync complete: {} up to date, {} updated, {} failed.",
            summary.up_to_date.len(),
            summary.updated.len(),
            summary.failed.len()
        );
    }

    let paths_clone = paths.clone();
    let repos_clone = manifest.repos;
    let local_clone = manifest.local;
    let stats =
        tokio::task::spawn_blocking(move || reindex_all(&paths_clone, &repos_clone, &local_clone))
            .await
            .context("Reindex task panicked")?
            .context("Failed to update FTS5 index")?;

    println!(
        "Index updated: {} indexed, {} unchanged, {} removed ({} scanned, {} errors)",
        stats.indexed, stats.skipped, stats.deleted, stats.scanned, stats.errors
    );
    Ok(())
}

async fn run_cli_crawl(
    paths: &AppPaths,
    source_filter: Option<&str>,
    max_pages: Option<usize>,
) -> anyhow::Result<()> {
    let manifest = paths.load_feeds().context("Failed to load feeds.toml")?;
    let selected: Vec<_> = manifest
        .sources
        .iter()
        .filter(|s| source_filter.is_none_or(|name| s.name == name))
        .cloned()
        .collect();

    let (tx, mut rx) = mpsc::channel::<SyncEvent>(64);
    let printer = tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            match ev {
                SyncEvent::Started { total, label } => eprintln!("==> {label} ({total})"),
                SyncEvent::Progress { item, message } => eprintln!("  [..] {item}: {message}"),
                SyncEvent::ItemDone { item, detail } => eprintln!("  [OK] {item}: {detail}"),
                SyncEvent::ItemFailed { item, error } => eprintln!("  [ERR] {item}: {error}"),
                SyncEvent::IndexStats(_) => {}
            }
        }
    });

    let summary = crawl_feeds(paths, &selected, max_pages, Some(tx))
        .await
        .context("Feed crawl failed")?;
    let _ = printer.await;

    println!(
        "Crawl complete: {} pages saved, {} errors.",
        summary.pages_saved,
        summary.errors.len()
    );
    Ok(())
}

async fn run_cli_search(
    paths: &AppPaths,
    query: &str,
    web: bool,
    category: Option<&str>,
    limit: usize,
    as_json: bool,
) -> anyhow::Result<()> {
    if web {
        let client = build_http_client().context("Failed to initialize HTTP client")?;
        let results = live_web_search(&client, query, limit)
            .await
            .context("Live web search failed")?;

        if as_json {
            println!("{}", serde_json::to_string_pretty(&results)?);
        } else if results.is_empty() {
            println!("No live web results found for '{query}'.");
        } else {
            for (idx, item) in results.iter().enumerate() {
                println!(
                    "{:>2}. [{}] {}\n    {}\n    {}\n",
                    idx + 1,
                    item.source,
                    item.title,
                    item.url,
                    item.snippet
                );
            }
        }
        return Ok(());
    }

    let db_path = paths.db_path.clone();
    let query_owned = query.to_string();
    let cat_owned = category.map(ToString::to_string);

    let hits = tokio::task::spawn_blocking(move || -> error::Result<_> {
        let conn = open_db(&db_path)?;
        search_documents(&conn, &query_owned, cat_owned.as_deref(), limit)
    })
    .await
    .context("Search task panicked")?
    .context("Local FTS5 search failed")?;

    if as_json {
        println!("{}", serde_json::to_string_pretty(&hits)?);
    } else if hits.is_empty() {
        println!("No local matches for '{query}'. Run `chtsht sync` or retry with `--web`.");
    } else {
        for (idx, hit) in hits.iter().enumerate() {
            println!(
                "{:>2}. {}  [{}/{}]\n    {}\n",
                idx + 1,
                hit.title,
                hit.repo,
                hit.category,
                hit.snippet.replace(['\r', '\n'], " ")
            );
        }
    }
    Ok(())
}

async fn run_cli_fetch(
    paths: &AppPaths,
    url: &str,
    save: bool,
    category: &str,
) -> anyhow::Result<()> {
    let client = build_http_client().context("Failed to initialize HTTP client")?;
    let page = fetch_url(&client, url)
        .await
        .with_context(|| format!("Failed to fetch {url}"))?;

    if save {
        let paths_clone = paths.clone();
        let page_clone = page.clone();
        let cat_owned = category.to_string();
        let saved_path = tokio::task::spawn_blocking(move || {
            save_fetched_page(&paths_clone, &page_clone, "fetched", &cat_owned)
        })
        .await
        .context("Save task panicked")?
        .context("Failed to save and index fetched page")?;

        eprintln!("Saved and indexed: {}", saved_path.display());
    }

    println!("{}", page.markdown);
    Ok(())
}

fn run_cli_show(paths: &AppPaths, query: &str, category: Option<&str>) -> anyhow::Result<()> {
    let conn = open_db(&paths.db_path)?;
    let hits = search_documents(&conn, query, category, 1)?;
    let Some(first) = hits.first() else {
        anyhow::bail!("No offline document matched '{query}'. Try `chtsht search --web` or `chtsht sync`.");
    };
    let Some(doc) = get_document_by_id(&conn, first.id)? else {
        anyhow::bail!("Indexed document #{} could not be loaded.", first.id);
    };
    println!("{}", doc.normalized);
    Ok(())
}

fn run_cli_doctor(paths: &AppPaths) -> anyhow::Result<()> {
    println!("chtsht doctor — environment & index diagnostics\n");
    println!("  version    : v{CURRENT_VERSION} ({})", core::updater::current_target_triple());

    let git_ver = std::process::Command::new("git")
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "MISSING".to_string());
    println!("  git        : {git_ver}");

    let clip_tools: Vec<&str> = ["wl-copy", "xclip", "xsel", "pbcopy"]
        .into_iter()
        .filter(|bin| {
            std::process::Command::new("which")
                .arg(bin)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        })
        .collect();
    let clip_str = if clip_tools.is_empty() {
        "arboard / OSC52 fallback".to_string()
    } else {
        format!("arboard + {} + OSC52", clip_tools.join(", "))
    };
    println!("  clipboard  : {clip_str}");

    let repos_ok = paths.load_repos();
    let feeds_ok = paths.load_feeds();
    let vars_ok = paths.load_vars();
    println!(
        "  repos.toml : {} ({})",
        paths.repos_toml.display(),
        match &repos_ok {
            Ok(m) => format!("OK — {} repos, {} local", m.repos.len(), m.local.len()),
            Err(e) => format!("ERROR — {e}"),
        }
    );
    println!(
        "  feeds.toml : {} ({})",
        paths.feeds_toml.display(),
        match &feeds_ok {
            Ok(m) => format!("OK — {} feeds", m.sources.len()),
            Err(e) => format!("ERROR — {e}"),
        }
    );
    println!(
        "  vars.toml  : {} ({})",
        paths.vars_toml.display(),
        match &vars_ok {
            Ok(v) => format!("OK — {} vars", v.vars.len()),
            Err(e) => format!("ERROR — {e}"),
        }
    );
    println!("  theme      : {}", paths.load_theme_id());
    let tavily_status = match paths.resolve_tavily_api_key() {
        Some((_, source)) => format!("configured ({source})"),
        None => format!(
            "not configured (set TAVILY_API_KEY or {})",
            paths.secrets_toml.display()
        ),
    };
    println!("  tavily     : {tavily_status}");

    let conn = open_db(&paths.db_path)?;
    let docs = count_documents(&conn)?;
    let cats = list_categories(&conn)?;
    let db_bytes = std::fs::metadata(&paths.db_path)
        .map(|m| m.len())
        .unwrap_or(0);
    println!(
        "  index.db   : {} ({docs} docs across {} categories, {:.1} MiB)",
        paths.db_path.display(),
        cats.len(),
        db_bytes as f64 / (1024.0 * 1024.0)
    );
    println!("  img cache  : {}", paths.images_cache_dir.display());
    Ok(())
}

async fn run_cli_update(
    paths: &AppPaths,
    check_only: bool,
    force: bool,
    version: Option<&str>,
    from_source: bool,
) -> anyhow::Result<()> {
    let client = build_http_client().context("Failed to initialize HTTP client")?;
    let outcome = run_self_update(&client, paths, check_only, force, version, from_source).await?;

    match outcome {
        UpdateOutcome::AlreadyUpToDate { current, latest } => {
            println!("chtsht is already up to date ({current}, latest: {latest}).");
        }
        UpdateOutcome::UpdateAvailable {
            current,
            latest,
            release_url,
        } => {
            println!("Update available: {current} -> {latest}");
            println!("  Release notes: {release_url}");
            println!("  Run `chtsht update` to install it in-place.");
        }
        UpdateOutcome::UpdatedBinary {
            from,
            to,
            exe_path,
            verified_sha256,
            sources_merged,
        } => {
            let sig = if verified_sha256 {
                "SHA-256 verified"
            } else {
                "installed"
            };
            println!("Updated chtsht: {from} -> {to} ({sig})");
            println!("  Binary: {}", exe_path.display());
            if sources_merged.repos_added > 0
                || sources_merged.local_added > 0
                || sources_merged.feeds_added > 0
            {
                println!(
                    "  Merged new built-in sources: +{} repos, +{} local, +{} feeds (run `chtsht sync` to fetch).",
                    sources_merged.repos_added,
                    sources_merged.local_added,
                    sources_merged.feeds_added
                );
            }
        }
        UpdateOutcome::UpdatedFromSource {
            from,
            exe_path,
            sources_merged,
        } => {
            println!("Rebuilt & updated chtsht from source (previous: {from}).");
            println!("  Binary: {}", exe_path.display());
            if sources_merged.repos_added > 0
                || sources_merged.local_added > 0
                || sources_merged.feeds_added > 0
            {
                println!(
                    "  Merged new built-in sources: +{} repos, +{} local, +{} feeds (run `chtsht sync` to fetch).",
                    sources_merged.repos_added,
                    sources_merged.local_added,
                    sources_merged.feeds_added
                );
            }
        }
    }

    Ok(())
}
