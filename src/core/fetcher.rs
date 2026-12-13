use crate::config::AppPaths;
use crate::core::indexer::upsert_single_document;
use crate::core::models::FetchedPage;
use crate::error::{ChtshtError, Result};
use htmd::HtmlToMarkdown;
use reqwest::Client;
use scraper::{Html, Selector};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;
use url::Url;

const USER_AGENT: &str = "chtsht/1.1 (+https://github.com/0xEleven/chtsht)";
/// Maximum response body accepted when fetching web pages (5 MiB) to guard against OOM/DoS.
const MAX_FETCH_BYTES: usize = 5 * 1024 * 1024;

/// Build a pure-Rust TLS HTTP client with HTTP/2 connection pooling, TCP_NODELAY, and gzip/brotli.
pub fn build_http_client() -> Result<Client> {
    let client = Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(8))
        .tcp_nodelay(true)
        .pool_max_idle_per_host(12)
        .pool_idle_timeout(Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()?;
    Ok(client)
}

/// Fetch a web URL, strip DOM boilerplate, and convert the primary content to CommonMark.
pub async fn fetch_url(client: &Client, raw_url: &str) -> Result<FetchedPage> {
    let parsed = Url::parse(raw_url)?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ChtshtError::InvalidInput(format!(
            "Unsupported URL scheme '{}': expected http or https",
            parsed.scheme()
        )));
    }

    // Unwrap Google News RSS redirect wrappers (`news.google.com/rss/articles/...`) to the real URL
    let parsed = resolve_google_news_redirect(client, &parsed).await;

    // Auto-rewrite GitHub `/blob/*.md` URLs to `raw.githubusercontent.com` so writeups load as pure Markdown!
    let parsed = rewrite_github_markdown_blob(&parsed);

    // Specialized clean Markdown fetchers for JS-heavy social threads (Reddit & X/Twitter)
    if let Some(page) = try_fetch_reddit_thread(client, &parsed).await {
        return Ok(page);
    }
    if let Some(page) = try_fetch_x_post(client, &parsed).await {
        return Ok(page);
    }

    let mut response = client.get(parsed.clone()).send().await?.error_for_status()?;
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    if let Some(len) = response.content_length() {
        if len as usize > MAX_FETCH_BYTES {
            return Err(ChtshtError::InvalidInput(format!(
                "Response too large ({len} bytes; max {MAX_FETCH_BYTES} bytes)"
            )));
        }
    }

    let mut raw_bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if raw_bytes.len().saturating_add(chunk.len()) > MAX_FETCH_BYTES {
            return Err(ChtshtError::InvalidInput(format!(
                "Response exceeded maximum allowed size ({MAX_FETCH_BYTES} bytes)"
            )));
        }
        raw_bytes.extend_from_slice(&chunk);
    }
    let body = String::from_utf8_lossy(&raw_bytes).into_owned();

    if content_type.contains("text/markdown")
        || content_type.contains("text/plain")
        || raw_url.ends_with(".md")
    {
        let title = extract_md_title(&body).unwrap_or_else(|| title_from_url(&parsed));
        return Ok(FetchedPage {
            url: parsed.to_string(),
            title,
            markdown: body,
            saved_path: None,
        });
    }

    let (title, markdown) = html_to_clean_markdown(&body, &parsed)?;
    Ok(FetchedPage {
        url: parsed.to_string(),
        title,
        markdown,
        saved_path: None,
    })
}

/// Strip boilerplate elements and convert `<article>`/`<main>` (or `<body>`) HTML to CommonMark.
pub fn html_to_clean_markdown(raw_html: &str, url: &Url) -> Result<(String, String)> {
    let document = Html::parse_document(raw_html);

    let title = select_first_text(&document, "h1")
        .or_else(|| select_first_text(&document, "title"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| title_from_url(url));

    // Prefer semantic primary content containers (including Wikipedia's parser output)
    let content_selectors = [
        "#mw-content-text .mw-parser-output",
        "article",
        "main",
        "[role=\"main\"]",
        ".markdown-body",
        ".post-content",
        ".entry-content",
        "#content",
        "body",
    ];

    let mut primary_html = None;
    for sel_str in content_selectors {
        if let Ok(sel) = Selector::parse(sel_str) {
            if let Some(el) = document.select(&sel).next() {
                let inner = el.html();
                if inner.trim().len() > 20 {
                    primary_html = Some(inner);
                    break;
                }
            }
        }
    }

    let fragment = primary_html.unwrap_or_else(|| raw_html.to_string());
    let cleaned_html = strip_boilerplate_blocks(&fragment);

    let converter = HtmlToMarkdown::builder()
        .skip_tags(vec![
            "script", "style", "noscript", "nav", "header", "footer", "aside", "iframe", "form",
            "button", "svg",
        ])
        .build();

    let converted = converter
        .convert(&cleaned_html)
        .unwrap_or_else(|_| strip_tags_fallback(&cleaned_html));

    let normalized = collapse_blank_lines(&converted);
    let mut final_md = String::new();
    if !normalized.trim_start().starts_with("# ") {
        final_md.push_str(&format!("# {title}\n\n"));
    }
    final_md.push_str(&format!("> Source: {url}\n\n"));
    final_md.push_str(normalized.trim());
    final_md.push('\n');

    Ok((title, final_md))
}

/// Save a fetched page as a clean Markdown file under `~/.local/share/chtsht/crawled/<source>/`
/// and immediately upsert it into the local FTS5 database.
pub fn save_fetched_page(
    paths: &AppPaths,
    page: &FetchedPage,
    source_name: &str,
    category: &str,
) -> Result<PathBuf> {
    let safe_source = slugify(source_name);
    let dir = paths.crawled_dir.join(&safe_source);
    fs::create_dir_all(&dir)?;

    let slug = slugify(&page.title);
    let url_hash = &crate::core::indexer::sha256_hex(page.url.as_bytes())[..8];
    let filename = format!("{slug}-{url_hash}.md");
    let dest = dir.join(filename);

    let safe_title = sanitize_yaml_scalar(&page.title);
    let safe_category = sanitize_yaml_scalar(category);
    let safe_url = sanitize_yaml_scalar(&page.url);
    let file_content = format!(
        "---\ntitle: \"{safe_title}\"\ncategory: \"{safe_category}\"\nsource_url: \"{safe_url}\"\n---\n\n{}",
        page.markdown
    );

    fs::write(&dest, &file_content)?;
    upsert_single_document(
        &paths.db_path,
        &dest,
        &safe_source,
        category,
        &page.title,
        &page.markdown,
    )?;

    Ok(dest)
}

/// Rewrite `https://github.com/<owner>/<repo>/blob/<ref>/<file>.md` to `raw.githubusercontent.com`
/// so GitHub CTF writeups fetch as clean native Markdown instead of GitHub's HTML shell.
fn rewrite_github_markdown_blob(url: &Url) -> Url {
    if let Some(host) = url.host_str() {
        if host.eq_ignore_ascii_case("github.com") {
            let segs: Vec<&str> = url
                .path_segments()
                .map(|s| s.filter(|p| !p.is_empty()).collect())
                .unwrap_or_default();
            if segs.len() >= 5 && segs[2] == "blob" {
                let last = segs.last().copied().unwrap_or("").to_ascii_lowercase();
                if last.ends_with(".md") || last.ends_with(".markdown") || last.ends_with(".txt") {
                    let raw_str = format!(
                        "https://raw.githubusercontent.com/{}/{}/{}",
                        segs[0],
                        segs[1],
                        segs[3..].join("/")
                    );
                    if let Ok(rewritten) = Url::parse(&raw_str) {
                        return rewritten;
                    }
                }
            }
        }
    }
    url.clone()
}

/// Best-effort unwrapper for `news.google.com/rss/articles/...` redirect URLs so clicking
/// `[Reddit]` or `[Google]` results fetches the real upstream thread/article.
async fn resolve_google_news_redirect(client: &Client, url: &Url) -> Url {
    let Some(host) = url.host_str() else {
        return url.clone();
    };
    if !host.eq_ignore_ascii_case("news.google.com") {
        return url.clone();
    }

    // 1. Fast zero-network check: decode embedded plaintext URL from base64 `CBMi...` path segment
    if let Some(token) = url.path_segments().and_then(|mut s| s.next_back()) {
        use base64::Engine;
        let b64 = token.replace('-', "+").replace('_', "/");
        if let Ok(decoded) = base64::engine::general_purpose::STANDARD_NO_PAD.decode(b64.trim_end_matches('=')) {
            let lossy = String::from_utf8_lossy(&decoded);
            if let Some(start) = lossy.find("https://").or_else(|| lossy.find("http://")) {
                let candidate: String = lossy[start..]
                    .chars()
                    .take_while(|c| !c.is_control() && !c.is_whitespace() && *c != '"' && *c != '<')
                    .collect();
                if let Ok(target) = Url::parse(&candidate) {
                    if target.host_str().is_some_and(|h| !h.contains("google.com")) {
                        return target;
                    }
                }
            }
        }
    }

    // 2. Follow HTTP redirect / inspect HTML `href` fallback
    if let Ok(resp) = client
        .get(url.clone())
        .timeout(Duration::from_secs(5))
        .send()
        .await
    {
        let final_url = resp.url().clone();
        if final_url.host_str().is_some_and(|h| !h.contains("google.com")) {
            return final_url;
        }
    }

    url.clone()
}

fn sanitize_yaml_scalar(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('"', "'")
        .replace(['\r', '\n'], " ")
        .trim()
        .to_string()
}

/// Fetch a Reddit thread via its official JSON endpoint (`<url>.json?raw_json=1`) and render
/// the post body + top comments as clean Markdown (much cleaner than Reddit's JS SPA HTML).
async fn try_fetch_reddit_thread(client: &Client, url: &Url) -> Option<FetchedPage> {
    let host = url.host_str()?.to_ascii_lowercase();
    if !(host == "reddit.com" || host.ends_with(".reddit.com")) {
        return None;
    }
    if !url.path().contains("/comments/") {
        return None;
    }

    let clean_path = url.path().trim_end_matches('/');
    let json_url = format!("https://www.reddit.com{clean_path}.json?raw_json=1&limit=15");
    let body = client
        .get(&json_url)
        .header("Accept", "application/json")
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .text()
        .await
        .ok()?;

    let listings: Vec<serde_json::Value> = serde_json::from_str(&body).ok()?;
    let post = listings
        .first()?
        .pointer("/data/children/0/data")?;

    let title = post
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("Reddit Thread")
        .trim()
        .to_string();
    let sub = post
        .get("subreddit_name_prefixed")
        .and_then(|v| v.as_str())
        .unwrap_or("r/reddit");
    let author = post
        .get("author")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");
    let score = post.get("score").and_then(|v| v.as_i64()).unwrap_or(0);
    let selftext = post
        .get("selftext")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let ext_url = post.get("url").and_then(|v| v.as_str()).unwrap_or("").trim();

    let mut md = format!(
        "# {title}\n\n> Source: {url}\n> {sub} · u/{author} · {score} upvotes\n\n"
    );
    if !selftext.is_empty() {
        md.push_str(selftext);
        md.push_str("\n\n");
    } else if !ext_url.is_empty() && !ext_url.contains("reddit.com") {
        let lower = ext_url.to_ascii_lowercase();
        if lower.ends_with(".png")
            || lower.ends_with(".jpg")
            || lower.ends_with(".jpeg")
            || lower.ends_with(".webp")
            || lower.ends_with(".gif")
        {
            md.push_str(&format!("![{title}]({ext_url})\n\n"));
        } else {
            md.push_str(&format!("External Link: [{ext_url}]({ext_url})\n\n"));
        }
    }

    if let Some(comments) = listings
        .get(1)
        .and_then(|v| v.pointer("/data/children"))
        .and_then(|v| v.as_array())
    {
        let mut pushed_header = false;
        for c in comments.iter().take(12) {
            let Some(cd) = c.get("data") else {
                continue;
            };
            let c_body = cd
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if c_body.is_empty() || c_body == "[deleted]" || c_body == "[removed]" {
                continue;
            }
            if !pushed_header {
                md.push_str("## Top Comments\n\n");
                pushed_header = true;
            }
            let c_author = cd
                .get("author")
                .and_then(|v| v.as_str())
                .unwrap_or("user");
            let c_score = cd.get("score").and_then(|v| v.as_i64()).unwrap_or(0);
            md.push_str(&format!("### u/{c_author} ({c_score}↑)\n\n{c_body}\n\n"));
        }
    }

    Some(FetchedPage {
        url: url.to_string(),
        title,
        markdown: md,
        saved_path: None,
    })
}

/// Fetch an X / Twitter status post cleanly via the public FixTweet JSON API (`api.fxtwitter.com`).
async fn try_fetch_x_post(client: &Client, url: &Url) -> Option<FetchedPage> {
    let host = url.host_str()?.to_ascii_lowercase();
    if !matches!(
        host.as_str(),
        "x.com" | "www.x.com" | "twitter.com" | "www.twitter.com" | "mobile.twitter.com"
    ) {
        return None;
    }
    let segs: Vec<&str> = url
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    if segs.len() < 3 || segs[1] != "status" {
        return None;
    }
    let user = segs[0];
    let status_id = segs[2];
    if !status_id.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }

    let api_url = format!("https://api.fxtwitter.com/{user}/status/{status_id}");
    let body = client
        .get(&api_url)
        .header("Accept", "application/json")
        .timeout(Duration::from_secs(6))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .text()
        .await
        .ok()?;

    let json: serde_json::Value = serde_json::from_str(&body).ok()?;
    let tweet = json.get("tweet")?;
    let text = tweet.get("text").and_then(|v| v.as_str())?.trim();
    let author_name = tweet
        .pointer("/author/name")
        .and_then(|v| v.as_str())
        .unwrap_or(user);
    let screen_name = tweet
        .pointer("/author/screen_name")
        .and_then(|v| v.as_str())
        .unwrap_or(user);
    let likes = tweet.get("likes").and_then(|v| v.as_i64()).unwrap_or(0);
    let retweets = tweet.get("retweets").and_then(|v| v.as_i64()).unwrap_or(0);

    let title = format!("@{screen_name} on X");
    let mut md = format!(
        "# {author_name} (@{screen_name})\n\n> Source: {url}\n> {likes} likes · {retweets} reposts\n\n{text}\n\n"
    );

    if let Some(photos) = tweet
        .pointer("/media/photos")
        .and_then(|v| v.as_array())
    {
        for (i, photo) in photos.iter().enumerate() {
            if let Some(img_url) = photo.get("url").and_then(|v| v.as_str()) {
                md.push_str(&format!("![Image {}]({img_url})\n\n", i + 1));
            }
        }
    }

    Some(FetchedPage {
        url: url.to_string(),
        title,
        markdown: md,
        saved_path: None,
    })
}

fn select_first_text(doc: &Html, selector_str: &str) -> Option<String> {
    let sel = Selector::parse(selector_str).ok()?;
    let el = doc.select(&sel).next()?;
    let text: String = el.text().collect::<Vec<_>>().join(" ");
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        None
    } else {
        Some(collapsed)
    }
}

/// Remove sidebar/navigation/footer containers identified by common CSS classes/IDs
/// before HTML-to-Markdown conversion.
fn strip_boilerplate_blocks(html: &str) -> String {
    let doc = Html::parse_fragment(html);
    let boilerplate_selectors = [
        "nav",
        "header",
        "footer",
        "aside",
        "script",
        "style",
        ".sidebar",
        "#sidebar",
        ".navbar",
        ".nav",
        ".toc",
        ".table-of-contents",
        ".breadcrumbs",
        ".breadcrumb",
        ".cookie-banner",
        ".comments",
        "#comments",
        ".mw-editsection",
        ".navbox",
        ".vertical-navbox",
        ".sistersitebox",
        ".hatnote",
        ".ambox",
        ".mbox-small",
        ".shortdescription",
    ];

    let mut result = html.to_string();
    for sel_str in boilerplate_selectors {
        if let Ok(sel) = Selector::parse(sel_str) {
            for el in doc.select(&sel) {
                let raw = el.html();
                if !raw.is_empty() && raw.len() < result.len() {
                    result = result.replace(&raw, "");
                }
            }
        }
    }
    result
}

fn strip_tags_fallback(html: &str) -> String {
    let doc = Html::parse_fragment(html);
    doc.root_element()
        .text()
        .collect::<Vec<_>>()
        .join(" ")
}

fn collapse_blank_lines(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut consecutive_empty = 0usize;
    for line in input.lines() {
        if line.trim().is_empty() {
            consecutive_empty += 1;
            if consecutive_empty <= 2 {
                out.push('\n');
            }
        } else {
            consecutive_empty = 0;
            out.push_str(line.trim_end());
            out.push('\n');
        }
    }
    out
}

fn extract_md_title(md: &str) -> Option<String> {
    for line in md.lines() {
        if let Some(rest) = line.trim().strip_prefix("# ") {
            let clean = rest.trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    None
}

fn title_from_url(url: &Url) -> String {
    let seg = url
        .path_segments()
        .and_then(|mut s| s.rfind(|p| !p.is_empty()))
        .unwrap_or_else(|| url.host_str().unwrap_or("page"));
    seg.replace(['-', '_'], " ")
}

pub fn slugify(input: &str) -> String {
    let mut slug = String::with_capacity(input.len().min(64));
    let mut last_dash = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
        if slug.len() >= 60 {
            break;
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "note".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_boilerplate_and_converts_html() {
        let html = r#"
        <html>
          <head><title>Example Domain</title><style>body{color:red;}</style></head>
          <body>
            <nav><a href="/">Home</a></nav>
            <main>
              <h1>Example Domain</h1>
              <p>This domain is for use in illustrative examples.</p>
              <pre><code>echo hello</code></pre>
            </main>
            <footer>Copyright 2026</footer>
            <script>console.log('ignore');</script>
          </body>
        </html>
        "#;
        let url = Url::parse("https://example.com").expect("url");
        let (title, md) = html_to_clean_markdown(html, &url).expect("convert");
        assert_eq!(title, "Example Domain");
        assert!(md.contains("illustrative examples"));
        assert!(md.contains("echo hello"));
        assert!(!md.contains("console.log"));
        assert!(!md.contains("Copyright 2026"));
    }
}
