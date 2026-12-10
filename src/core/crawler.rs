use crate::config::AppPaths;
use crate::core::fetcher::{build_http_client, fetch_url, save_fetched_page, slugify};
use crate::core::indexer::sha256_hex;
use crate::core::models::{FeedKind, FeedSpec, FetchedPage, SyncEvent};
use crate::error::Result;
use quick_xml::events::Event;
use quick_xml::Reader;
use reqwest::Client;
use std::collections::HashSet;
use std::fs;
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::{debug, warn};
use url::Url;

const DEFAULT_MAX_PAGES: usize = 50;
const POLITE_DELAY_MS: u64 = 250;

/// Summary of a crawl run across configured sitemap/RSS sources.
#[derive(Debug, Default, Clone)]
pub struct CrawlSummary {
    pub pages_saved: usize,
    pub errors: Vec<String>,
}

/// Crawl configured sitemap and RSS/Atom sources into `~/.local/share/chtsht/crawled/`.
pub async fn crawl_feeds(
    paths: &AppPaths,
    sources: &[FeedSpec],
    max_pages_override: Option<usize>,
    events: Option<mpsc::Sender<SyncEvent>>,
) -> Result<CrawlSummary> {
    let client = build_http_client()?;
    let mut summary = CrawlSummary::default();

    emit(
        &events,
        SyncEvent::Started {
            total: sources.len(),
            label: format!("Crawling {} web sources", sources.len()),
        },
    )
    .await;

    for source in sources {
        let limit = max_pages_override
            .or(source.max_pages)
            .unwrap_or(DEFAULT_MAX_PAGES);

        emit(
            &events,
            SyncEvent::Progress {
                item: source.name.clone(),
                message: format!("Discovering entries from {}...", source.url),
            },
        )
        .await;

        let result = match source.kind {
            FeedKind::Sitemap => crawl_sitemap(&client, paths, source, limit, &events).await,
            FeedKind::Rss => crawl_rss(&client, paths, source, limit, &events).await,
        };

        match result {
            Ok(saved) => {
                summary.pages_saved += saved;
                emit(
                    &events,
                    SyncEvent::ItemDone {
                        item: source.name.clone(),
                        detail: format!("Saved {saved} pages"),
                    },
                )
                .await;
            }
            Err(err) => {
                let msg = format!("{}: {err}", source.name);
                warn!(source = %source.name, error = %err, "Feed crawl failed");
                summary.errors.push(msg);
                emit(
                    &events,
                    SyncEvent::ItemFailed {
                        item: source.name.clone(),
                        error: err.to_string(),
                    },
                )
                .await;
            }
        }
    }

    Ok(summary)
}

async fn crawl_sitemap(
    client: &Client,
    paths: &AppPaths,
    source: &FeedSpec,
    max_pages: usize,
    events: &Option<mpsc::Sender<SyncEvent>>,
) -> Result<usize> {
    let sitemap_url = normalize_sitemap_url(&source.url);
    let mut visited_sitemaps = HashSet::new();
    let urls = collect_sitemap_urls(
        client,
        &sitemap_url,
        source.include_prefix.as_deref(),
        source.include_contains.as_deref(),
        max_pages,
        0,
        &mut visited_sitemaps,
    )
    .await?;

    let existing_hashes = load_saved_url_hashes(paths, &source.name);
    let total = urls.len().min(max_pages);
    let mut saved = 0usize;
    let mut fetched_count = 0usize;

    for (idx, page_url) in urls.into_iter().take(max_pages).enumerate() {
        let url_hash = &sha256_hex(page_url.as_bytes())[..8];
        if existing_hashes.contains(url_hash) {
            debug!(url = %page_url, "Skipping already-crawled sitemap page");
            continue;
        }

        if fetched_count > 0 {
            tokio::time::sleep(Duration::from_millis(POLITE_DELAY_MS)).await;
        }
        fetched_count += 1;

        emit(
            events,
            SyncEvent::Progress {
                item: source.name.clone(),
                message: format!("Fetching ({}/{}) {}", idx + 1, total, page_url),
            },
        )
        .await;

        match fetch_url(client, &page_url).await {
            Ok(page) => {
                if let Err(err) = save_fetched_page(paths, &page, &source.name, &source.category) {
                    warn!(url = %page_url, error = %err, "Failed to save crawled page");
                } else {
                    saved += 1;
                }
            }
            Err(err) => {
                debug!(url = %page_url, error = %err, "Failed to fetch sitemap page");
            }
        }
    }

    Ok(saved)
}

async fn collect_sitemap_urls(
    client: &Client,
    sitemap_url: &str,
    include_prefix: Option<&str>,
    include_contains: Option<&str>,
    max_pages: usize,
    depth: usize,
    visited: &mut HashSet<String>,
) -> Result<Vec<String>> {
    if depth > 2 || !visited.insert(sitemap_url.to_string()) {
        return Ok(Vec::new());
    }

    let xml = client
        .get(sitemap_url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;

    let (nested_sitemaps, page_locs) = parse_sitemap_xml(&xml)?;
    let mut collected = Vec::new();

    for loc in page_locs {
        if !url_matches_filters(&loc, include_prefix, include_contains) {
            continue;
        }
        collected.push(loc);
        if collected.len() >= max_pages {
            return Ok(collected);
        }
    }

    for nested in nested_sitemaps {
        if collected.len() >= max_pages {
            break;
        }
        tokio::time::sleep(Duration::from_millis(POLITE_DELAY_MS)).await;
        let remaining = max_pages.saturating_sub(collected.len());
        let child_urls = Box::pin(collect_sitemap_urls(
            client,
            &nested,
            include_prefix,
            include_contains,
            remaining,
            depth + 1,
            visited,
        ))
        .await
        .unwrap_or_default();
        collected.extend(child_urls);
    }

    Ok(collected)
}

/// Parse `<sitemapindex>` and `<urlset>` XML documents using `quick-xml`.
pub fn parse_sitemap_xml(xml: &str) -> Result<(Vec<String>, Vec<String>)> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut nested_sitemaps = Vec::new();
    let mut page_urls = Vec::new();
    let mut in_sitemap = false;
    let mut in_url = false;
    let mut in_loc = false;

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                b"sitemap" => in_sitemap = true,
                b"url" => in_url = true,
                b"loc" => in_loc = true,
                _ => {}
            },
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                b"sitemap" => in_sitemap = false,
                b"url" => in_url = false,
                b"loc" => in_loc = false,
                _ => {}
            },
            Ok(Event::Text(text)) if in_loc => {
                if let Ok(unescaped) = text.unescape() {
                    let loc = unescaped.trim().to_string();
                    if !loc.is_empty() {
                        if in_sitemap {
                            nested_sitemaps.push(loc);
                        } else if in_url {
                            page_urls.push(loc);
                        }
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => return Err(err.into()),
            _ => {}
        }
        buf.clear();
    }

    Ok((nested_sitemaps, page_urls))
}

async fn crawl_rss(
    client: &Client,
    paths: &AppPaths,
    source: &FeedSpec,
    max_pages: usize,
    events: &Option<mpsc::Sender<SyncEvent>>,
) -> Result<usize> {
    let bytes = client
        .get(&source.url)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;

    let feed = feed_rs::parser::parse(bytes.as_ref())?;
    let existing_hashes = load_saved_url_hashes(paths, &source.name);
    let mut saved = 0usize;
    let mut fetched_count = 0usize;

    for (idx, entry) in feed.entries.into_iter().take(max_pages).enumerate() {
        let entry_title = entry
            .title
            .as_ref()
            .map(|t| t.content.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("{}-entry-{}", source.name, idx + 1));

        let entry_link = entry
            .links
            .first()
            .map(|l| l.href.clone())
            .filter(|u| !u.is_empty());

        if let Some(ref link) = entry_link {
            if !url_matches_filters(
                link,
                source.include_prefix.as_deref(),
                source.include_contains.as_deref(),
            ) {
                continue;
            }
            let url_hash = &sha256_hex(link.as_bytes())[..8];
            if existing_hashes.contains(url_hash) {
                debug!(url = %link, "Skipping already-crawled RSS entry");
                continue;
            }
        }

        if fetched_count > 0 {
            tokio::time::sleep(Duration::from_millis(POLITE_DELAY_MS)).await;
        }
        fetched_count += 1;

        emit(
            events,
            SyncEvent::Progress {
                item: source.name.clone(),
                message: format!("Fetching article: {entry_title}"),
            },
        )
        .await;

        let fetched = if let Some(ref link) = entry_link {
            match fetch_url(client, link).await {
                Ok(page) => Some(page),
                Err(_) => fallback_feed_entry(&entry_title, link, &entry),
            }
        } else {
            fallback_feed_entry(&entry_title, &source.url, &entry)
        };

        if let Some(page) = fetched {
            if let Err(err) = save_fetched_page(paths, &page, &source.name, &source.category) {
                warn!(title = %entry_title, error = %err, "Failed to save RSS entry");
            } else {
                saved += 1;
            }
        }
    }

    Ok(saved)
}

fn fallback_feed_entry(
    title: &str,
    url: &str,
    entry: &feed_rs::model::Entry,
) -> Option<FetchedPage> {
    let body = entry
        .content
        .as_ref()
        .and_then(|c| c.body.clone())
        .or_else(|| entry.summary.as_ref().map(|s| s.content.clone()))?;

    let parsed_url = Url::parse(url).ok()?;
    let (_, md) = crate::core::fetcher::html_to_clean_markdown(&body, &parsed_url).ok()?;
    Some(FetchedPage {
        url: url.to_string(),
        title: title.to_string(),
        markdown: md,
        saved_path: None,
    })
}

fn url_matches_filters(
    url: &str,
    include_prefix: Option<&str>,
    include_contains: Option<&str>,
) -> bool {
    if let Some(prefix) = include_prefix {
        if !url.starts_with(prefix) {
            return false;
        }
    }
    if let Some(substr) = include_contains {
        if !url.contains(substr) {
            return false;
        }
    }
    true
}

/// Scan `~/.local/share/chtsht/crawled/<source>/` for the 8-char URL hash suffixes
/// written by `save_fetched_page` so repeated crawls skip already-fetched pages.
fn load_saved_url_hashes(paths: &AppPaths, source_name: &str) -> HashSet<String> {
    let mut hashes = HashSet::new();
    let dir = paths.crawled_dir.join(slugify(source_name));
    let Ok(entries) = fs::read_dir(dir) else {
        return hashes;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if let Some(stem) = name.strip_suffix(".md") {
            if let Some((_, hash)) = stem.rsplit_once('-') {
                if hash.len() == 8 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
                    hashes.insert(hash.to_string());
                }
            }
        }
    }
    hashes
}

fn normalize_sitemap_url(raw: &str) -> String {
    if raw.ends_with(".xml") {
        raw.to_string()
    } else {
        format!("{}/sitemap.xml", raw.trim_end_matches('/'))
    }
}

async fn emit(tx: &Option<mpsc::Sender<SyncEvent>>, event: SyncEvent) {
    if let Some(sender) = tx {
        let _ = sender.send(event).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_urlset_and_sitemapindex() {
        let index_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <sitemapindex xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
          <sitemap><loc>https://docs.example.com/sitemap-1.xml</loc></sitemap>
        </sitemapindex>"#;
        let (nested, pages) = parse_sitemap_xml(index_xml).expect("parse index");
        assert_eq!(nested, vec!["https://docs.example.com/sitemap-1.xml"]);
        assert!(pages.is_empty());

        let urlset_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
          <url><loc>https://docs.example.com/guide/intro</loc></url>
          <url><loc>https://docs.example.com/guide/cli</loc></url>
        </urlset>"#;
        let (nested2, pages2) = parse_sitemap_xml(urlset_xml).expect("parse urlset");
        assert!(nested2.is_empty());
        assert_eq!(pages2.len(), 2);
    }

    #[test]
    fn filters_urls_by_prefix_and_substring() {
        assert!(url_matches_filters(
            "https://0xdf.gitlab.io/cheatsheets/smb",
            Some("https://0xdf.gitlab.io/cheatsheets/"),
            None,
        ));
        assert!(!url_matches_filters(
            "https://0xdf.gitlab.io/2025/01/28/htb-strutted.html",
            Some("https://0xdf.gitlab.io/cheatsheets/"),
            None,
        ));
        assert!(url_matches_filters(
            "https://0xdf.gitlab.io/2025/01/28/htb-strutted.html",
            None,
            Some("/htb-"),
        ));
        assert!(!url_matches_filters(
            "https://0xdf.gitlab.io/cheatsheets/smb",
            None,
            Some("/htb-"),
        ));
    }
}
