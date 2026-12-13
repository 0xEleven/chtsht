use crate::config::AppPaths;
use crate::core::indexer::upsert_single_document;
use crate::core::models::FetchedPage;
use crate::error::{ChtshtError, Result};
use htmd::HtmlToMarkdown;
use reqwest::Client;
use scraper::{Html, Selector};
use serde::Deserialize;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;
use url::Url;

const USER_AGENT: &str = "chtsht/1.3 (+https://github.com/0xEleven/chtsht)";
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

/// Fetch a web URL, using native Markdown/API fetchers for GitHub, GitLab, HackMD, GitBook,
/// CTFtime, Dev.to, Pastebin/Rentry, Reddit, and X/Twitter, with smart HTML extraction and
/// optional Tavily Extract fallback for JS-only pages.
pub async fn fetch_url(client: &Client, raw_url: &str) -> Result<FetchedPage> {
    fetch_url_inner(client, raw_url, 0).await
}

fn fetch_url_inner<'a>(
    client: &'a Client,
    raw_url: &'a str,
    depth: u8,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<FetchedPage>> + Send + 'a>> {
    Box::pin(async move {
        let parsed = Url::parse(raw_url)?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(ChtshtError::InvalidInput(format!(
                "Unsupported URL scheme '{}': expected http or https",
                parsed.scheme()
            )));
        }

        // 1. Unwrap Google News RSS redirect wrappers (`news.google.com/rss/articles/...`)
        let parsed = resolve_google_news_redirect(client, &parsed).await;

        // 2. Specialized native fetchers (zero-boilerplate Markdown + code + file trees)
        if let Some(page) = try_fetch_hackerone_report(client, &parsed).await {
            return Ok(page);
        }
        if let Some(page) = try_fetch_github(client, &parsed).await {
            return Ok(page);
        }
        if let Some(page) = try_fetch_gitlab(client, &parsed).await {
            return Ok(page);
        }
        if let Some(page) = try_fetch_hackmd(client, &parsed).await {
            return Ok(page);
        }
        if let Some(page) = try_fetch_devto(client, &parsed).await {
            return Ok(page);
        }
        if let Some(page) = try_fetch_paste(client, &parsed).await {
            return Ok(page);
        }
        if let Some(page) = try_fetch_ctftime(client, &parsed, depth).await {
            return Ok(page);
        }
        if let Some(page) = try_fetch_reddit_thread(client, &parsed).await {
            return Ok(page);
        }
        if let Some(page) = try_fetch_x_post(client, &parsed).await {
            return Ok(page);
        }
        if let Some(page) = try_fetch_gitbook_markdown(client, &parsed).await {
            return Ok(page);
        }

        // 3. Standard HTTP fetch with clean Accept headers
        let resp_res = client
            .get(parsed.clone())
            .header(
                reqwest::header::ACCEPT,
                "text/html,application/xhtml+xml,application/xml;q=0.9,text/markdown;q=0.8,*/*;q=0.7",
            )
            .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
            .send()
            .await;

        let response = match resp_res {
            Ok(resp) if resp.status().is_success() => resp,
            Ok(resp) => {
                let status = resp.status();
                if status != reqwest::StatusCode::NOT_FOUND {
                    if let Some(extracted) = try_fetch_tavily_extract(client, &parsed).await {
                        return Ok(extracted);
                    }
                }
                return Err(ChtshtError::Http(
                    resp.error_for_status().expect_err("non-success status"),
                ));
            }
            Err(err) => {
                if let Some(extracted) = try_fetch_tavily_extract(client, &parsed).await {
                    return Ok(extracted);
                }
                return Err(ChtshtError::Http(err));
            }
        };

        let final_url = response.url().clone();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        let body = read_bounded_text(response).await?;

        if content_type.contains("text/markdown")
            || content_type.contains("text/plain")
            || final_url.path().to_ascii_lowercase().ends_with(".md")
        {
            let clean = normalize_markdown_fences(&body);
            let title = extract_md_title(&clean).unwrap_or_else(|| title_from_url(&final_url));
            let markdown = ensure_source_header(&clean, &title, final_url.as_str());
            return Ok(FetchedPage {
                url: final_url.to_string(),
                title,
                markdown,
                saved_path: None,
            });
        }

        let (title, markdown) = html_to_clean_markdown(&body, &final_url)?;

        // 4. If HTML extraction produced a tiny JS-only SPA stub, try Tavily's official Extract API
        if stripped_body_chars(&markdown) < 220 {
            if let Some(extracted) = try_fetch_tavily_extract(client, &final_url).await {
                if stripped_body_chars(&extracted.markdown) > stripped_body_chars(&markdown) {
                    return Ok(extracted);
                }
            }
        }

        Ok(FetchedPage {
            url: final_url.to_string(),
            title,
            markdown,
            saved_path: None,
        })
    })
}

async fn read_bounded_bytes(mut response: reqwest::Response) -> Result<Vec<u8>> {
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
    Ok(raw_bytes)
}

async fn read_bounded_text(response: reqwest::Response) -> Result<String> {
    let raw_bytes = read_bounded_bytes(response).await?;
    Ok(String::from_utf8_lossy(&raw_bytes).into_owned())
}

// ---------------------------------------------------------------------------
// Native HackerOne Disclosed Report Renderer (`[h1]`)
// ---------------------------------------------------------------------------

async fn try_fetch_hackerone_report(client: &Client, url: &Url) -> Option<FetchedPage> {
    let host = url.host_str()?.to_ascii_lowercase();
    if host != "hackerone.com" && host != "www.hackerone.com" {
        return None;
    }
    let segs: Vec<&str> = url
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    if segs.len() < 2 || segs[0] != "reports" {
        return None;
    }
    let report_id = segs[1].trim_end_matches(".json");
    if report_id.is_empty() || !report_id.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }

    let json_url = format!("https://hackerone.com/reports/{report_id}.json");
    let resp = client
        .get(&json_url)
        .header(reqwest::header::ACCEPT, "application/json")
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body = read_bounded_text(resp).await.ok()?;
    render_hackerone_report_json(&body, report_id)
}

fn render_hackerone_report_json(json_str: &str, fallback_id: &str) -> Option<FetchedPage> {
    let val: serde_json::Value = serde_json::from_str(json_str).ok()?;
    let title = val
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();

    let id = val
        .get("id")
        .and_then(|v| v.as_u64())
        .map(|n| n.to_string())
        .unwrap_or_else(|| fallback_id.to_string());
    let canonical_url = format!("https://hackerone.com/reports/{id}");

    let program_name = val
        .pointer("/team/profile/name")
        .and_then(|v| v.as_str())
        .or_else(|| val.pointer("/team/handle").and_then(|v| v.as_str()))
        .unwrap_or("Unknown")
        .trim();
    let program_handle = val
        .pointer("/team/handle")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let reporter = val
        .pointer("/reporter/username")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let severity_rating = val
        .get("severity_rating")
        .and_then(|v| v.as_str())
        .or_else(|| val.pointer("/severity/rating").and_then(|v| v.as_str()))
        .unwrap_or("")
        .trim();
    let cvss_score = val.pointer("/severity/score").and_then(|v| v.as_f64());
    let weakness = val
        .pointer("/weakness/name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let bounty = val
        .get("formatted_bounty")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let substate = val
        .get("readable_substate")
        .and_then(|v| v.as_str())
        .or_else(|| val.get("substate").and_then(|v| v.as_str()))
        .unwrap_or("")
        .trim();
    let disclosed_date = val
        .get("disclosed_at")
        .and_then(|v| v.as_str())
        .map(|s| s.get(..10).unwrap_or(s))
        .unwrap_or("");
    let submitted_date = val
        .get("submitted_at")
        .and_then(|v| v.as_str())
        .map(|s| s.get(..10).unwrap_or(s))
        .unwrap_or("");
    let cves: Vec<String> = val
        .get("cve_ids")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|c| c.as_str().map(str::trim))
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let display_title = format!("[h1] {program_name}: {title}");
    let mut md = format!("# [h1] {title}\n\n> Source: {canonical_url}\n\n");

    // Clean, scannable metadata table
    md.push_str("| Field | Details |\n| --- | --- |\n");
    if !program_handle.is_empty() && !program_handle.eq_ignore_ascii_case(program_name) {
        md.push_str(&format!(
            "| **Program** | {program_name} (`@{program_handle}`) |\n"
        ));
    } else {
        md.push_str(&format!("| **Program** | {program_name} |\n"));
    }
    md.push_str(&format!("| **Report ID** | `#{id}` |\n"));
    if !severity_rating.is_empty() && !severity_rating.eq_ignore_ascii_case("none") {
        let sev_upper = severity_rating.to_ascii_uppercase();
        if let Some(score) = cvss_score {
            md.push_str(&format!("| **Severity** | **{sev_upper}** (CVSS {score:.1}) |\n"));
        } else {
            md.push_str(&format!("| **Severity** | **{sev_upper}** |\n"));
        }
    }
    if !weakness.is_empty() {
        md.push_str(&format!("| **Weakness** | {weakness} |\n"));
    }
    if !bounty.is_empty() {
        md.push_str(&format!("| **Bounty** | **{bounty}** |\n"));
    }
    if !reporter.is_empty() {
        md.push_str(&format!("| **Researcher** | `@{reporter}` |\n"));
    }
    if !cves.is_empty() {
        md.push_str(&format!("| **CVEs** | `{}` |\n", cves.join("`, `")));
    }
    let mut timeline = Vec::new();
    if !substate.is_empty() {
        timeline.push(substate.to_string());
    }
    if !submitted_date.is_empty() {
        timeline.push(format!("Submitted {submitted_date}"));
    }
    if !disclosed_date.is_empty() {
        timeline.push(format!("Disclosed {disclosed_date}"));
    }
    if !timeline.is_empty() {
        md.push_str(&format!("| **Status** | {} |\n", timeline.join(" · ")));
    }
    md.push('\n');

    // Disclosure summaries (Team & Researcher)
    if let Some(summaries) = val.get("summaries").and_then(|v| v.as_array()) {
        let mut non_empty = Vec::new();
        for s in summaries {
            let content = s
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if !content.is_empty() {
                let cat = s
                    .get("category")
                    .and_then(|v| v.as_str())
                    .unwrap_or("summary");
                let heading = match cat {
                    "team" => "Team Summary",
                    "researcher" => "Researcher Summary",
                    _ => "Summary",
                };
                non_empty.push((heading, content));
            }
        }
        if !non_empty.is_empty() {
            md.push_str("## Disclosure Summary\n\n");
            for (heading, content) in non_empty {
                md.push_str(&format!(
                    "### {heading}\n\n{}\n\n",
                    normalize_markdown_fences(content).trim()
                ));
            }
        }
    }

    // Full Vulnerability Report body
    if let Some(vuln_info) = val
        .get("vulnerability_information")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        md.push_str("## Vulnerability Report\n\n");
        md.push_str(normalize_markdown_fences(vuln_info).trim());
        md.push_str("\n\n");
    }

    // Public Attachments (render images inline, link other artifacts)
    if let Some(attachments) = val.get("attachments").and_then(|v| v.as_array()) {
        let mut att_lines = Vec::new();
        for att in attachments.iter().take(12) {
            let fname = att
                .get("file_name")
                .and_then(|v| v.as_str())
                .unwrap_or("attachment");
            let ctype = att
                .get("content_type")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let Some(exp_url) = att.get("expiring_url").and_then(|v| v.as_str()) else {
                continue;
            };
            if ctype.starts_with("image/") {
                att_lines.push(format!("![{fname}]({exp_url})"));
            } else {
                att_lines.push(format!("- [{fname}]({exp_url}) (`{ctype}`)"));
            }
        }
        if !att_lines.is_empty() {
            md.push_str("## Attachments\n\n");
            md.push_str(&att_lines.join("\n\n"));
            md.push_str("\n\n");
        }
    }

    // Public discussion / timeline comments
    if let Some(activities) = val.get("activities").and_then(|v| v.as_array()) {
        let mut comments = Vec::new();
        for act in activities.iter().take(30) {
            let msg = act
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if msg.is_empty() {
                continue;
            }
            let actor = act
                .pointer("/actor/username")
                .and_then(|v| v.as_str())
                .unwrap_or("participant");
            let date = act
                .get("created_at")
                .and_then(|v| v.as_str())
                .map(|s| s.get(..10).unwrap_or(s))
                .unwrap_or("");
            comments.push((actor, date, msg));
        }
        if !comments.is_empty() {
            md.push_str("## Public Discussion\n\n");
            for (actor, date, msg) in comments {
                if date.is_empty() {
                    md.push_str(&format!("### @{actor}\n\n"));
                } else {
                    md.push_str(&format!("### @{actor} · {date}\n\n"));
                }
                md.push_str(normalize_markdown_fences(msg).trim());
                md.push_str("\n\n");
            }
        }
    }

    Some(FetchedPage {
        url: canonical_url,
        title: display_title,
        markdown: collapse_blank_lines(&md),
        saved_path: None,
    })
}

// ---------------------------------------------------------------------------
// Native GitHub & Gist Fetcher (zero api.github.com rate limit)
// ---------------------------------------------------------------------------

async fn try_fetch_github(client: &Client, url: &Url) -> Option<FetchedPage> {
    let host = url.host_str()?.to_ascii_lowercase();

    if host == "gist.github.com" {
        return try_fetch_github_gist(client, url).await;
    }

    if host != "github.com" && host != "www.github.com" {
        return None;
    }

    let segs: Vec<&str> = url
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();

    if segs.len() < 2 {
        return None;
    }

    let owner = segs[0];
    let repo = segs[1];

    // Skip non-repository GitHub top-level pages
    if matches!(
        owner.to_ascii_lowercase().as_str(),
        "topics"
            | "search"
            | "explore"
            | "marketplace"
            | "features"
            | "orgs"
            | "settings"
            | "login"
            | "signup"
            | "sponsors"
            | "about"
            | "pricing"
            | "security"
            | "advisories"
    ) {
        return None;
    }

    // 1. Repo root: https://github.com/<owner>/<repo>
    if segs.len() == 2 {
        return fetch_github_tree_or_repo(client, owner, repo, None, "", url).await;
    }

    match segs[2] {
        // 2. Directory tree: https://github.com/<owner>/<repo>/tree/<ref>[/<path...>]
        "tree" if segs.len() >= 4 => {
            let branch = segs[3];
            let subpath = if segs.len() > 4 {
                segs[4..].join("/")
            } else {
                String::new()
            };
            fetch_github_tree_or_repo(client, owner, repo, Some(branch), &subpath, url).await
        }
        // 3. File blob: https://github.com/<owner>/<repo>/blob/<ref>/<path...>
        //    (Automatically falls back to tree view if GitHub actually treats the path as a folder!)
        "blob" | "raw" if segs.len() >= 5 => {
            let branch = segs[3];
            let subpath = segs[4..].join("/");
            if let Some(page) = fetch_github_blob(client, owner, repo, branch, &subpath, url).await
            {
                return Some(page);
            }
            fetch_github_tree_or_repo(client, owner, repo, Some(branch), &subpath, url).await
        }
        // 4. GitHub Wiki: https://github.com/<owner>/<repo>/wiki[/<page>]
        "wiki" => {
            let page_name = if segs.len() >= 4 { segs[3] } else { "Home" };
            let raw_url = format!("https://raw.githubusercontent.com/wiki/{owner}/{repo}/{page_name}.md");
            let resp = client
                .get(&raw_url)
                .timeout(Duration::from_secs(10))
                .send()
                .await
                .ok()?;
            if !resp.status().is_success() {
                return None;
            }
            let text = read_bounded_text(resp).await.ok()?;
            let clean = normalize_markdown_fences(&text);
            let title = extract_md_title(&clean).unwrap_or_else(|| format!("{repo} Wiki: {page_name}"));
            let md = ensure_source_header(&clean, &title, url.as_str());
            Some(FetchedPage {
                url: url.to_string(),
                title,
                markdown: md,
                saved_path: None,
            })
        }
        // 5. GitHub Issues & Pull Requests: clean comment extraction
        "issues" | "pull" if segs.len() >= 4 && segs[3].chars().all(|c| c.is_ascii_digit()) => {
            fetch_github_issue_or_pr(client, owner, repo, segs[2], segs[3], url).await
        }
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct GitHubTreeItem {
    name: String,
    path: String,
    is_dir: bool,
}

async fn fetch_github_tree_or_repo(
    client: &Client,
    owner: &str,
    repo: &str,
    ref_opt: Option<&str>,
    subpath: &str,
    original_url: &Url,
) -> Option<FetchedPage> {
    let target_url = match ref_opt {
        Some(branch) if !subpath.is_empty() => {
            format!("https://github.com/{owner}/{repo}/tree/{branch}/{subpath}")
        }
        Some(branch) => format!("https://github.com/{owner}/{repo}/tree/{branch}"),
        None => format!("https://github.com/{owner}/{repo}"),
    };

    // GitHub serves a tiny, fast, rate-limit-free JSON payload when `Accept: application/json` is sent!
    let json_val: Option<serde_json::Value> = async {
        let resp = client
            .get(&target_url)
            .header(reqwest::header::ACCEPT, "application/json")
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let body = read_bounded_text(resp).await.ok()?;
        serde_json::from_str(&body).ok()
    }
    .await;

    let mut branch = ref_opt.unwrap_or("main").to_string();
    let mut meta_title = String::new();
    let mut items: Vec<GitHubTreeItem> = Vec::new();
    let mut readme_name: Option<String> = None;

    if let Some(ref val) = json_val {
        if let Some(t) = val.pointer("/meta/title").and_then(|v| v.as_str()) {
            meta_title = t.trim().to_string();
        }
        let route = val
            .pointer("/payload/codeViewTreeRoute")
            .or_else(|| val.pointer("/payload/codeViewRepoRoute"));

        if let Some(r) = route {
            if let Some(b) = r.pointer("/refInfo/name").and_then(|v| v.as_str()) {
                if !b.is_empty() {
                    branch = b.to_string();
                }
            }
            if let Some(arr) = r.pointer("/tree/items").and_then(|v| v.as_array()) {
                for item in arr {
                    let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let path = item
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or(name)
                        .to_string();
                    let ctype = item
                        .get("contentType")
                        .and_then(|v| v.as_str())
                        .unwrap_or("file");
                    items.push(GitHubTreeItem {
                        name: name.to_string(),
                        path,
                        is_dir: ctype == "directory",
                    });
                }
            }
            if let Some(rm) = r.pointer("/tree/readme") {
                if !rm.is_null() {
                    readme_name = rm
                        .get("displayName")
                        .or_else(|| rm.get("name"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                }
            }
        }
    }

    // Pick the best Markdown doc inside this directory to render inline
    let inline_md_path: Option<String> = if let Some(ref rm) = readme_name {
        Some(if subpath.is_empty() {
            rm.clone()
        } else {
            format!("{subpath}/{rm}")
        })
    } else {
        pick_best_dir_markdown(&items)
    };

    // Fetch raw Markdown (or fallback probe HEAD/README.md if JSON had no items)
    let raw_readme: Option<(String, String)> = if let Some(md_path) = inline_md_path {
        fetch_github_raw_text(client, owner, repo, &branch, &md_path)
            .await
            .map(|text| (md_path, text))
    } else if items.is_empty() && subpath.is_empty() {
        let mut found = None;
        let candidates = [branch.clone(), "main".to_string(), "master".to_string()];
        for candidate_branch in &candidates {
            for candidate_file in ["README.md", "readme.md", "Readme.md"] {
                if let Some(text) =
                    fetch_github_raw_text(client, owner, repo, candidate_branch, candidate_file)
                        .await
                {
                    branch = candidate_branch.clone();
                    found = Some((candidate_file.to_string(), text));
                    break;
                }
            }
            if found.is_some() {
                break;
            }
        }
        found
    } else {
        None
    };

    if items.is_empty() && raw_readme.is_none() {
        return None;
    }

    // Sort items: directories first, then Markdown files, then other files (alphabetically)
    items.sort_by(|a, b| {
        let rank = |it: &GitHubTreeItem| -> u8 {
            if it.is_dir {
                0
            } else if is_markdown_filename(&it.name) {
                1
            } else {
                2
            }
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });

    let title = if subpath.is_empty() {
        format!("{owner}/{repo}")
    } else {
        format!("{owner}/{repo}/{subpath}")
    };

    let mut md = format!("# {title}\n\n> Source: {original_url}\n");
    if !meta_title.is_empty() {
        if let Some((_, desc)) = meta_title.split_once(": ") {
            let desc = desc.trim();
            if !desc.is_empty() {
                md.push_str(&format!("> {desc}\n"));
            }
        }
    }

    // Navigation breadcrumbs
    let mut nav_parts = vec![format!("Branch: `{branch}`")];
    if !items.is_empty() {
        nav_parts.push(format!("{} items", items.len()));
    }
    if !subpath.is_empty() {
        let parent_url = match subpath.rsplit_once('/') {
            Some((parent, _)) if !parent.is_empty() => {
                format!("https://github.com/{owner}/{repo}/tree/{branch}/{parent}")
            }
            _ => format!("https://github.com/{owner}/{repo}"),
        };
        nav_parts.push(format!("[⬅ Parent folder]({parent_url})"));
        nav_parts.push(format!("[Repo root](https://github.com/{owner}/{repo})"));
    }
    md.push_str(&format!("> {}\n\n", nav_parts.join(" · ")));

    let file_tree_section = build_github_tree_markdown(owner, repo, &branch, &items);

    if let Some((md_path, raw_text)) = raw_readme {
        let md_dir = md_path
            .rsplit_once('/')
            .map(|(d, _)| d)
            .unwrap_or("");
        let rewritten = rewrite_github_relative_refs(
            &normalize_markdown_fences(&raw_text),
            owner,
            repo,
            &branch,
            md_dir,
        );
        // When inside a folder with multiple files, show a compact directory listing before or after
        if !items.is_empty() && !subpath.is_empty() {
            md.push_str(&file_tree_section);
            md.push_str("\n---\n\n");
            md.push_str(rewritten.trim());
            md.push('\n');
        } else {
            md.push_str(rewritten.trim());
            md.push('\n');
            if !items.is_empty() {
                md.push_str("\n---\n\n");
                md.push_str(&file_tree_section);
            }
        }
    } else {
        md.push_str(&file_tree_section);
    }

    Some(FetchedPage {
        url: original_url.to_string(),
        title,
        markdown: md,
        saved_path: None,
    })
}

fn build_github_tree_markdown(
    owner: &str,
    repo: &str,
    branch: &str,
    items: &[GitHubTreeItem],
) -> String {
    if items.is_empty() {
        return String::new();
    }
    let mut out = String::from("## Files & Folders\n\n");
    for item in items.iter().take(180) {
        let encoded_path = encode_url_path_segments(&item.path);
        if item.is_dir {
            let link = format!("https://github.com/{owner}/{repo}/tree/{branch}/{encoded_path}");
            out.push_str(&format!("- 📁 [{}/]({link})\n", item.name));
        } else {
            let link = format!("https://github.com/{owner}/{repo}/blob/{branch}/{encoded_path}");
            let icon = if is_markdown_filename(&item.name) {
                "📝"
            } else {
                "📄"
            };
            out.push_str(&format!("- {icon} [{}]({link})\n", item.name));
        }
    }
    if items.len() > 180 {
        out.push_str(&format!(
            "\n*…and {} more items (press `o` to view all on GitHub)*\n",
            items.len() - 180
        ));
    }
    out
}

fn pick_best_dir_markdown(items: &[GitHubTreeItem]) -> Option<String> {
    let priorities = [
        "readme.md",
        "writeup.md",
        "solution.md",
        "walkthrough.md",
        "index.md",
        "notes.md",
    ];
    for wanted in priorities {
        if let Some(it) = items
            .iter()
            .find(|i| !i.is_dir && i.name.eq_ignore_ascii_case(wanted))
        {
            return Some(it.path.clone());
        }
    }
    let md_files: Vec<&GitHubTreeItem> = items
        .iter()
        .filter(|i| !i.is_dir && is_markdown_filename(&i.name))
        .collect();
    if md_files.len() == 1 {
        return Some(md_files[0].path.clone());
    }
    None
}

async fn fetch_github_blob(
    client: &Client,
    owner: &str,
    repo: &str,
    branch: &str,
    subpath: &str,
    original_url: &Url,
) -> Option<FetchedPage> {
    let raw_url = format!("https://raw.githubusercontent.com/{owner}/{repo}/{branch}/{subpath}");
    let resp = client
        .get(&raw_url)
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }

    let bytes = read_bounded_bytes(resp).await.ok()?;
    let filename = subpath.rsplit('/').next().unwrap_or(subpath);
    let parent_dir = subpath.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let parent_url = if parent_dir.is_empty() {
        format!("https://github.com/{owner}/{repo}")
    } else {
        format!("https://github.com/{owner}/{repo}/tree/{branch}/{parent_dir}")
    };

    // Guard against binary files (images, ELF binaries, PCAPs, ZIPs)
    if looks_binary(&bytes) {
        let lower = filename.to_ascii_lowercase();
        let md = if lower.ends_with(".png")
            || lower.ends_with(".jpg")
            || lower.ends_with(".jpeg")
            || lower.ends_with(".webp")
            || lower.ends_with(".gif")
        {
            format!(
                "# {filename}\n\n> Source: {original_url}\n> [⬅ Parent folder]({parent_url})\n\n![{filename}]({raw_url})\n"
            )
        } else {
            format!(
                "# {filename}\n\n> Source: {original_url}\n> [⬅ Parent folder]({parent_url})\n\nBinary file ({} bytes). Press `o` to open/download in your browser.\n",
                bytes.len()
            )
        };
        return Some(FetchedPage {
            url: original_url.to_string(),
            title: filename.to_string(),
            markdown: md,
            saved_path: None,
        });
    }

    let text = String::from_utf8_lossy(&bytes).into_owned();

    if is_markdown_filename(filename) {
        let normalized = normalize_markdown_fences(&text);
        let rewritten =
            rewrite_github_relative_refs(&normalized, owner, repo, branch, parent_dir);
        let title = extract_md_title(&rewritten).unwrap_or_else(|| filename.to_string());
        let mut md = String::new();
        if !rewritten.trim_start().starts_with("# ") {
            md.push_str(&format!("# {title}\n\n"));
        }
        md.push_str(&format!(
            "> Source: {original_url}\n> Repository: [{owner}/{repo}](https://github.com/{owner}/{repo}) · [⬅ Parent folder]({parent_url})\n\n"
        ));
        md.push_str(rewritten.trim());
        md.push('\n');
        return Some(FetchedPage {
            url: original_url.to_string(),
            title,
            markdown: md,
            saved_path: None,
        });
    }

    let lang = detect_code_language(filename);
    let fence = safe_code_fence(&text);
    let md = format!(
        "# {filename}\n\n> Source: {original_url}\n> Repository: [{owner}/{repo}](https://github.com/{owner}/{repo}) · [⬅ Parent folder]({parent_url})\n\n{fence}{lang}\n{}\n{fence}\n",
        text.trim_end_matches('\n')
    );

    Some(FetchedPage {
        url: original_url.to_string(),
        title: format!("{filename} — {owner}/{repo}"),
        markdown: md,
        saved_path: None,
    })
}

async fn fetch_github_raw_text(
    client: &Client,
    owner: &str,
    repo: &str,
    branch: &str,
    path: &str,
) -> Option<String> {
    let encoded_path = encode_url_path_segments(path);
    let raw_url = format!("https://raw.githubusercontent.com/{owner}/{repo}/{branch}/{encoded_path}");
    let resp = client
        .get(&raw_url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    read_bounded_text(resp).await.ok()
}

async fn fetch_github_issue_or_pr(
    client: &Client,
    owner: &str,
    repo: &str,
    kind: &str,
    number: &str,
    original_url: &Url,
) -> Option<FetchedPage> {
    let resp = client
        .get(original_url.clone())
        .header(reqwest::header::ACCEPT, "text/html,application/xhtml+xml")
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let html = read_bounded_text(resp).await.ok()?;
    let doc = Html::parse_document(&html);

    let title = select_first_text(&doc, "bdi.js-issue-title")
        .or_else(|| select_first_text(&doc, "h1"))
        .or_else(|| select_first_text(&doc, "title"))
        .unwrap_or_else(|| format!("{owner}/{repo} #{number}"));

    let comment_sel = Selector::parse(".comment-body.markdown-body").ok()?;
    let bodies: Vec<String> = doc
        .select(&comment_sel)
        .map(|el| convert_html_fragment(&el.html()))
        .filter(|s| !s.trim().is_empty())
        .collect();

    if bodies.is_empty() {
        return None;
    }

    let label = if kind == "pull" { "PR" } else { "Issue" };
    let mut md = format!(
        "# {title}\n\n> Source: {original_url}\n> {label} #{number} · [{owner}/{repo}](https://github.com/{owner}/{repo})\n\n"
    );
    for (i, body) in bodies.iter().enumerate() {
        if i == 0 {
            md.push_str(body.trim());
            md.push_str("\n\n");
        } else {
            md.push_str(&format!("## Comment #{i}\n\n{}\n\n", body.trim()));
        }
    }

    Some(FetchedPage {
        url: original_url.to_string(),
        title,
        markdown: md,
        saved_path: None,
    })
}

async fn try_fetch_github_gist(client: &Client, url: &Url) -> Option<FetchedPage> {
    let resp = client
        .get(url.clone())
        .header(reqwest::header::ACCEPT, "text/html,application/xhtml+xml")
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let html = read_bounded_text(resp).await.ok()?;
    let doc = Html::parse_document(&html);

    let title = select_first_text(&doc, "strong.gist-header-title")
        .or_else(|| select_first_text(&doc, "title"))
        .unwrap_or_else(|| title_from_url(url));

    let file_sel = Selector::parse("div.file").ok()?;
    let name_sel = Selector::parse(".gist-blob-name").ok()?;
    let md_sel = Selector::parse(".markdown-body").ok()?;
    let line_sel = Selector::parse("td.blob-code-inner").ok()?;

    let mut md = format!("# {title}\n\n> Source: {url}\n\n");
    let mut file_count = 0usize;

    for file_el in doc.select(&file_sel) {
        let fname = file_el
            .select(&name_sel)
            .next()
            .map(|e| e.text().collect::<String>().trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("file-{}", file_count + 1));

        if let Some(md_el) = file_el.select(&md_sel).next() {
            let converted = convert_html_fragment(&md_el.html());
            if !converted.trim().is_empty() {
                md.push_str(&format!("## {fname}\n\n{}\n\n", converted.trim()));
                file_count += 1;
                continue;
            }
        }

        let lines: Vec<String> = file_el
            .select(&line_sel)
            .map(|td| td.text().collect::<String>())
            .collect();
        if !lines.is_empty() {
            let code = lines.join("\n");
            let lang = detect_code_language(&fname);
            let fence = safe_code_fence(&code);
            md.push_str(&format!("## {fname}\n\n{fence}{lang}\n{code}\n{fence}\n\n"));
            file_count += 1;
        }
    }

    if file_count == 0 {
        return None;
    }

    Some(FetchedPage {
        url: url.to_string(),
        title,
        markdown: md,
        saved_path: None,
    })
}

/// Rewrite relative Markdown links & images inside a GitHub README/writeup so images fetch from
/// `raw.githubusercontent.com` and links point to clickable `github.com` URLs.
fn rewrite_github_relative_refs(
    md: &str,
    owner: &str,
    repo: &str,
    branch: &str,
    base_dir: &str,
) -> String {
    let mut out = String::with_capacity(md.len() + 256);
    let mut in_fence = false;
    let mut fence_char = '`';

    for line in md.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let ch = trimmed.chars().next().unwrap_or('`');
            if !in_fence {
                in_fence = true;
                fence_char = ch;
            } else if ch == fence_char {
                in_fence = false;
            }
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if in_fence {
            out.push_str(line);
            out.push('\n');
            continue;
        }

        let rewritten_line = rewrite_md_links_in_line(line, owner, repo, branch, base_dir);
        let rewritten_line = rewrite_html_img_srcs_in_line(&rewritten_line, owner, repo, branch, base_dir);
        out.push_str(&rewritten_line);
        out.push('\n');
    }
    out
}

fn rewrite_md_links_in_line(
    line: &str,
    owner: &str,
    repo: &str,
    branch: &str,
    base_dir: &str,
) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len() + 32);
    let mut i = 0;

    while i < bytes.len() {
        // Detect `![...](target)` or `[...](target)`
        let is_img = bytes[i] == b'!' && i + 1 < bytes.len() && bytes[i + 1] == b'[';
        if is_img || bytes[i] == b'[' {
            let bracket_start = if is_img { i + 1 } else { i };
            if let Some(rel_close) = line[bracket_start + 1..].find(']') {
                let bracket_end = bracket_start + 1 + rel_close;
                if bracket_end + 1 < bytes.len() && bytes[bracket_end + 1] == b'(' {
                    if let Some(rel_paren) = line[bracket_end + 2..].find(')') {
                        let paren_end = bracket_end + 2 + rel_paren;
                        let raw_target = line[bracket_end + 2..paren_end].trim();
                        let (url_part, title_part) = split_md_link_target(raw_target);
                        if let Some(resolved) = resolve_github_relative_target(
                            url_part, owner, repo, branch, base_dir, is_img,
                        ) {
                            out.push_str(&line[i..bracket_end + 2]);
                            out.push_str(&resolved);
                            if !title_part.is_empty() {
                                out.push(' ');
                                out.push_str(title_part);
                            }
                            out.push(')');
                            i = paren_end + 1;
                            continue;
                        }
                    }
                }
            }
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn rewrite_html_img_srcs_in_line(
    line: &str,
    owner: &str,
    repo: &str,
    branch: &str,
    base_dir: &str,
) -> String {
    if !line.contains("<img") && !line.contains("<IMG") {
        return line.to_string();
    }
    let mut cur = line.to_string();
    let mut search_from = 0usize;
    while let Some(rel) = cur[search_from..].to_ascii_lowercase().find("src=") {
        let attr_pos = search_from + rel + 4;
        if attr_pos >= cur.len() {
            break;
        }
        let quote = cur.as_bytes()[attr_pos];
        if quote == b'"' || quote == b'\'' {
            let val_start = attr_pos + 1;
            if let Some(rel_end) = cur[val_start..].find(quote as char) {
                let val_end = val_start + rel_end;
                let src_val = cur[val_start..val_end].to_string();
                if let Some(resolved) =
                    resolve_github_relative_target(&src_val, owner, repo, branch, base_dir, true)
                {
                    cur.replace_range(val_start..val_end, &resolved);
                    search_from = val_start + resolved.len() + 1;
                    continue;
                }
                search_from = val_end + 1;
                continue;
            }
        }
        search_from = attr_pos + 1;
    }
    cur
}

fn split_md_link_target(target: &str) -> (&str, &str) {
    let trimmed = target.trim();
    if let Some(rest) = trimmed.strip_prefix('<') {
        if let Some((u, after)) = rest.split_once('>') {
            return (u.trim(), after.trim());
        }
    }
    match trimmed.split_once(char::is_whitespace) {
        Some((u, rest)) => (u.trim(), rest.trim()),
        None => (trimmed, ""),
    }
}

fn resolve_github_relative_target(
    target: &str,
    owner: &str,
    repo: &str,
    branch: &str,
    base_dir: &str,
    is_image: bool,
) -> Option<String> {
    let t = target.trim();
    if t.is_empty()
        || t.starts_with('#')
        || t.starts_with("http://")
        || t.starts_with("https://")
        || t.starts_with("mailto:")
        || t.starts_with("data:")
    {
        return None;
    }

    // Separate optional `#fragment`
    let (path_only, frag) = match t.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (t, None),
    };

    // Handle root-relative GitHub paths (`/owner/repo/...` vs `/assets/foo.png`)
    if let Some(stripped) = path_only.strip_prefix('/') {
        let prefix = format!("{owner}/{repo}/");
        if stripped.starts_with(&prefix) {
            let mut full = format!("https://github.com/{stripped}");
            if let Some(f) = frag {
                full.push('#');
                full.push_str(f);
            }
            return Some(full);
        }
        let encoded = encode_url_path_segments(stripped);
        let mut full = if is_image {
            format!("https://raw.githubusercontent.com/{owner}/{repo}/{branch}/{encoded}")
        } else {
            format!("https://github.com/{owner}/{repo}/blob/{branch}/{encoded}")
        };
        if let Some(f) = frag {
            full.push('#');
            full.push_str(f);
        }
        return Some(full);
    }

    // Resolve `./` and `../` against `base_dir`
    let mut parts: Vec<&str> = base_dir.split('/').filter(|s| !s.is_empty()).collect();
    for seg in path_only.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    let encoded = encode_url_path_segments(&joined);
    let mut full = if is_image {
        format!("https://raw.githubusercontent.com/{owner}/{repo}/{branch}/{encoded}")
    } else {
        format!("https://github.com/{owner}/{repo}/blob/{branch}/{encoded}")
    };
    if let Some(f) = frag {
        full.push('#');
        full.push_str(f);
    }
    Some(full)
}

// ---------------------------------------------------------------------------
// Native GitLab Fetcher
// ---------------------------------------------------------------------------

async fn try_fetch_gitlab(client: &Client, url: &Url) -> Option<FetchedPage> {
    let host = url.host_str()?.to_ascii_lowercase();
    if host != "gitlab.com" && host != "www.gitlab.com" {
        return None;
    }
    let path = url.path();
    // Handle `gitlab.com/<group>/<project>/-/blob/<ref>/<file>`
    if let Some((proj, rest)) = path.split_once("/-/blob/") {
        let raw_url = format!("https://gitlab.com{proj}/-/raw/{rest}");
        let resp = client
            .get(&raw_url)
            .timeout(Duration::from_secs(12))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let bytes = read_bounded_bytes(resp).await.ok()?;
        if looks_binary(&bytes) {
            return None;
        }
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let filename = rest.rsplit('/').next().unwrap_or("file");
        if is_markdown_filename(filename) {
            let clean = normalize_markdown_fences(&text);
            let title = extract_md_title(&clean).unwrap_or_else(|| filename.to_string());
            let md = ensure_source_header(&clean, &title, url.as_str());
            return Some(FetchedPage {
                url: url.to_string(),
                title,
                markdown: md,
                saved_path: None,
            });
        }
        let lang = detect_code_language(filename);
        let fence = safe_code_fence(&text);
        let md = format!(
            "# {filename}\n\n> Source: {url}\n\n{fence}{lang}\n{}\n{fence}\n",
            text.trim_end_matches('\n')
        );
        return Some(FetchedPage {
            url: url.to_string(),
            title: filename.to_string(),
            markdown: md,
            saved_path: None,
        });
    }

    // Handle repo root `gitlab.com/<group>/<project>` -> try `/-/raw/HEAD/README.md`
    let segs: Vec<&str> = url
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    if segs.len() == 2 && !path.contains("/-/") {
        let project = format!("{}/{}", segs[0], segs[1]);
        for branch in ["main", "master"] {
            let raw_readme = format!("https://gitlab.com/{project}/-/raw/{branch}/README.md");
            if let Ok(resp) = client
                .get(&raw_readme)
                .timeout(Duration::from_secs(8))
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(text) = read_bounded_text(resp).await {
                        let clean = normalize_markdown_fences(&text);
                        let title = extract_md_title(&clean).unwrap_or_else(|| project.clone());
                        let md = ensure_source_header(&clean, &title, url.as_str());
                        return Some(FetchedPage {
                            url: url.to_string(),
                            title,
                            markdown: md,
                            saved_path: None,
                        });
                    }
                }
            }
        }
    }

    None
}

// ---------------------------------------------------------------------------
// Native HackMD / HedgeDoc Fetcher
// ---------------------------------------------------------------------------

async fn try_fetch_hackmd(client: &Client, url: &Url) -> Option<FetchedPage> {
    let host = url.host_str()?.to_ascii_lowercase();
    let is_hackmd_family = host == "hackmd.io"
        || host.ends_with(".hackmd.io")
        || host.starts_with("codimd.")
        || host.starts_with("hedgedoc.");
    if !is_hackmd_family {
        return None;
    }

    let clean_path = url.path().trim_end_matches('/');
    if clean_path.is_empty()
        || matches!(
            clean_path,
            "/login" | "/join" | "/pricing" | "/features" | "/settings" | "/overview"
        )
    {
        return None;
    }

    let download_url = if clean_path.ends_with("/download") {
        format!("https://{host}{clean_path}")
    } else {
        format!("https://{host}{clean_path}/download")
    };

    let resp = client
        .get(&download_url)
        .header(reqwest::header::ACCEPT, "text/markdown,text/plain,*/*")
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }

    let body = read_bounded_text(resp).await.ok()?;
    let trimmed = body.trim_start();
    if trimmed.is_empty()
        || trimmed.starts_with("<!DOCTYPE")
        || trimmed.starts_with("<!doctype")
        || trimmed.starts_with("<html")
    {
        return None;
    }

    let (fm_title, without_fm) = strip_yaml_frontmatter(&body);
    let clean = normalize_markdown_fences(without_fm);
    let title = extract_md_title(&clean)
        .or(fm_title)
        .unwrap_or_else(|| title_from_url(url));
    let md = ensure_source_header(&clean, &title, url.as_str());

    Some(FetchedPage {
        url: url.to_string(),
        title,
        markdown: md,
        saved_path: None,
    })
}

// ---------------------------------------------------------------------------
// Native Dev.to Fetcher (official JSON API with `body_markdown`)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct DevToArticle {
    #[serde(default)]
    title: String,
    #[serde(default)]
    body_markdown: String,
    #[serde(default)]
    readable_publish_date: String,
    #[serde(default)]
    cover_image: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    user: Option<DevToUser>,
}

#[derive(Debug, Deserialize)]
struct DevToUser {
    #[serde(default)]
    username: String,
}

async fn try_fetch_devto(client: &Client, url: &Url) -> Option<FetchedPage> {
    let host = url.host_str()?.to_ascii_lowercase();
    if host != "dev.to" && host != "www.dev.to" {
        return None;
    }
    let segs: Vec<&str> = url
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    if segs.len() != 2 {
        return None;
    }
    if matches!(
        segs[0].to_ascii_lowercase().as_str(),
        "t" | "tag" | "tags" | "search" | "top" | "latest" | "listings" | "podcasts" | "videos"
            | "api"
    ) {
        return None;
    }

    let api_url = format!("https://dev.to/api/articles/{}/{}", segs[0], segs[1]);
    let resp = client
        .get(&api_url)
        .header(reqwest::header::ACCEPT, "application/json")
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let text = read_bounded_text(resp).await.ok()?;
    let article: DevToArticle = serde_json::from_str(&text).ok()?;
    if article.body_markdown.trim().is_empty() {
        return None;
    }

    let title = if article.title.trim().is_empty() {
        title_from_url(url)
    } else {
        article.title.trim().to_string()
    };
    let author = article
        .user
        .as_ref()
        .map(|u| u.username.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(segs[0]);
    let mut meta = vec![format!("@{author}")];
    if !article.readable_publish_date.is_empty() {
        meta.push(article.readable_publish_date.clone());
    }
    if !article.tags.is_empty() {
        meta.push(
            article
                .tags
                .iter()
                .map(|t| format!("#{t}"))
                .collect::<Vec<_>>()
                .join(" "),
        );
    }

    let mut md = format!(
        "# {title}\n\n> Source: {url}\n> {}\n\n",
        meta.join(" · ")
    );
    if let Some(cover) = article.cover_image.as_deref().filter(|s| !s.is_empty()) {
        md.push_str(&format!("![Cover]({cover})\n\n"));
    }
    let clean = normalize_markdown_fences(&article.body_markdown);
    md.push_str(clean.trim());
    md.push('\n');

    Some(FetchedPage {
        url: url.to_string(),
        title,
        markdown: md,
        saved_path: None,
    })
}

// ---------------------------------------------------------------------------
// Native Pastebin & Rentry Fetcher
// ---------------------------------------------------------------------------

async fn try_fetch_paste(client: &Client, url: &Url) -> Option<FetchedPage> {
    let host = url.host_str()?.to_ascii_lowercase();
    let segs: Vec<&str> = url
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();

    let (raw_url, is_md) = if (host == "pastebin.com" || host == "www.pastebin.com")
        && segs.len() == 1
        && segs[0].chars().all(|c| c.is_ascii_alphanumeric())
    {
        (format!("https://pastebin.com/raw/{}", segs[0]), false)
    } else if (host == "rentry.co" || host == "rentry.org") && segs.len() == 1 {
        (format!("https://{host}/{}/raw", segs[0]), true)
    } else {
        return None;
    };

    let resp = client
        .get(&raw_url)
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body = read_bounded_text(resp).await.ok()?;
    if body.trim().is_empty() {
        return None;
    }

    let title = if is_md {
        extract_md_title(&body).unwrap_or_else(|| format!("Rentry: {}", segs[0]))
    } else {
        format!("Pastebin: {}", segs[0])
    };
    let md = if is_md {
        ensure_source_header(&normalize_markdown_fences(&body), &title, url.as_str())
    } else {
        let fence = safe_code_fence(&body);
        format!(
            "# {title}\n\n> Source: {url}\n\n{fence}\n{}\n{fence}\n",
            body.trim_end_matches('\n')
        )
    };

    Some(FetchedPage {
        url: url.to_string(),
        title,
        markdown: md,
        saved_path: None,
    })
}

// ---------------------------------------------------------------------------
// Native CTFtime Writeup Cleaner (strips nav/login, unescapes Markdown, auto-follows stubs)
// ---------------------------------------------------------------------------

async fn try_fetch_ctftime(client: &Client, url: &Url, depth: u8) -> Option<FetchedPage> {
    let host = url.host_str()?.to_ascii_lowercase();
    if host != "ctftime.org" && host != "www.ctftime.org" {
        return None;
    }
    let segs: Vec<&str> = url
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    if segs.len() < 2 || segs[0] != "writeup" {
        return None;
    }

    let resp = client
        .get(url.clone())
        .header(reqwest::header::ACCEPT, "text/html,application/xhtml+xml")
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let html = read_bounded_text(resp).await.ok()?;
    let (title, orig_url, body_md) = {
        let doc = Html::parse_document(&html);

        let title = select_first_text(&doc, ".page-header h2")
            .or_else(|| select_first_text(&doc, "title"))
            .map(|t| {
                t.trim_start_matches("CTFtime.org / ")
                    .trim_end_matches(" / Writeup")
                    .trim()
                    .to_string()
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| title_from_url(url));

        // Find optional "Original writeup" link
        let orig_url: Option<String> = Selector::parse("a[href]").ok().and_then(|sel| {
            doc.select(&sel).find_map(|a| {
                let text = a.text().collect::<String>().to_ascii_lowercase();
                if text.contains("original writeup") {
                    a.value()
                        .attr("href")
                        .filter(|h| h.starts_with("http://") || h.starts_with("https://"))
                        .map(|h| h.to_string())
                } else {
                    None
                }
            })
        });

        let body_md = Selector::parse("#id_description")
            .ok()
            .and_then(|sel| doc.select(&sel).next())
            .map(|el| {
                let inner_html = el.inner_html();
                // CTFtime often stores raw Markdown text with `<br/>` newlines inside `#id_description`
                if inner_html.contains("```") || inner_html.contains("<br") {
                    extract_br_markdown(&inner_html)
                } else {
                    convert_html_fragment(&inner_html)
                }
            })
            .unwrap_or_default();

        (title, orig_url, body_md)
    };

    // If CTFtime body is just a stub pointing to an external original writeup, auto-follow it!
    if depth == 0 && body_md.trim().len() < 160 {
        if let Some(ref ext) = orig_url {
            if let Ok(mut page) = fetch_url_inner(client, ext, 1).await {
                let note = format!("> CTFtime Mirror: {url}\n");
                if let Some(pos) = page.markdown.find("> Source:") {
                    if let Some(nl) = page.markdown[pos..].find('\n') {
                        page.markdown.insert_str(pos + nl + 1, &note);
                    }
                }
                return Some(page);
            }
        }
    }

    if body_md.trim().is_empty() && orig_url.is_none() {
        return None;
    }

    let mut md = format!("# {title}\n\n> Source: {url}\n");
    if let Some(ref ext) = orig_url {
        md.push_str(&format!("> Original Writeup: [{ext}]({ext})\n"));
    }
    md.push('\n');
    if !body_md.trim().is_empty() {
        md.push_str(normalize_markdown_fences(body_md.trim()).trim());
        md.push('\n');
    }

    Some(FetchedPage {
        url: url.to_string(),
        title,
        markdown: md,
        saved_path: None,
    })
}

fn extract_br_markdown(html: &str) -> String {
    let with_newlines = html
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("<br>", "\n")
        .replace("</p>", "\n\n")
        .replace("<p>", "");
    let frag = Html::parse_fragment(&with_newlines);
    let raw: String = frag.root_element().text().collect();
    collapse_blank_lines(&raw)
}

// ---------------------------------------------------------------------------
// GitBook Native `.md` Probe (GitBook v2 & Mintlify expose clean `.md` endpoints)
// ---------------------------------------------------------------------------

async fn try_fetch_gitbook_markdown(client: &Client, url: &Url) -> Option<FetchedPage> {
    let host = url.host_str()?.to_ascii_lowercase();
    if !(host.ends_with(".gitbook.io") || host.ends_with(".gitbook.site")) {
        return None;
    }
    let path = url.path().trim_end_matches('/');
    if path.is_empty() || path.ends_with(".md") || path.ends_with(".html") {
        return None;
    }

    let md_url = format!("https://{host}{path}.md");
    let resp = client
        .get(&md_url)
        .header(reqwest::header::ACCEPT, "text/markdown,text/plain")
        .timeout(Duration::from_secs(6))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let ctype = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ctype.contains("text/html") {
        return None;
    }
    let body = read_bounded_text(resp).await.ok()?;
    let trimmed = body.trim_start();
    if trimmed.is_empty() || trimmed.starts_with("<!DOCTYPE") || trimmed.starts_with("<html") {
        return None;
    }

    let cleaned_body: String = body
        .lines()
        .filter(|l| !l.contains("For the complete documentation index, see [llms.txt]"))
        .collect::<Vec<_>>()
        .join("\n");
    let clean = normalize_markdown_fences(&cleaned_body);
    let title = extract_md_title(&clean).unwrap_or_else(|| title_from_url(url));
    let md = ensure_source_header(&clean, &title, url.as_str());
    Some(FetchedPage {
        url: url.to_string(),
        title,
        markdown: md,
        saved_path: None,
    })
}

// ---------------------------------------------------------------------------
// Tavily Official Extract API Fallback (for JS-only SPA blogs when API key configured)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct TavilyExtractResponse {
    #[serde(default)]
    results: Vec<TavilyExtractResult>,
}

#[derive(Debug, Deserialize)]
struct TavilyExtractResult {
    #[serde(default)]
    url: String,
    #[serde(default)]
    raw_content: String,
}

fn resolve_tavily_key() -> Option<String> {
    if let Ok(env_key) = std::env::var("TAVILY_API_KEY") {
        let trimmed = env_key.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    AppPaths::resolve()
        .ok()
        .and_then(|p| p.resolve_tavily_api_key())
        .map(|(key, _)| key)
}

async fn try_fetch_tavily_extract(client: &Client, url: &Url) -> Option<FetchedPage> {
    let api_key = resolve_tavily_key()?;
    let payload = serde_json::json!({
        "urls": [url.as_str()],
        "format": "markdown"
    });
    let resp = client
        .post("https://api.tavily.com/extract")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .bearer_auth(api_key)
        .timeout(Duration::from_secs(12))
        .body(payload.to_string())
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body = read_bounded_text(resp).await.ok()?;
    let parsed: TavilyExtractResponse = serde_json::from_str(&body).ok()?;
    let first = parsed.results.into_iter().next()?;
    let content = first.raw_content.trim();
    if content.len() < 120 {
        return None;
    }
    let clean = normalize_markdown_fences(content);
    let title = extract_md_title(&clean).unwrap_or_else(|| title_from_url(url));
    let final_url = if first.url.starts_with("http") {
        first.url
    } else {
        url.to_string()
    };
    let md = ensure_source_header(&clean, &title, &final_url);
    Some(FetchedPage {
        url: final_url,
        title,
        markdown: md,
        saved_path: None,
    })
}

// ---------------------------------------------------------------------------
// Smart HTML-to-CommonMark Extractor (Readability-style container scoring)
// ---------------------------------------------------------------------------

/// Strip boilerplate elements and convert the highest-signal content container to CommonMark.
pub fn html_to_clean_markdown(raw_html: &str, url: &Url) -> Result<(String, String)> {
    let document = Html::parse_document(raw_html);

    let title = select_first_text(&document, "h1")
        .or_else(|| select_first_text(&document, "title"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| title_from_url(url));

    // Evaluate all semantic containers and pick the one with the largest non-boilerplate text.
    // This avoids getting trapped by empty/promo `<article>` or `<main>` banners (e.g. DFIR Report).
    let content_selectors = [
        "#mw-content-text .mw-parser-output",
        ".markdown-body",
        ".markdown-section",
        ".post-content",
        ".entry-content",
        ".article-content",
        ".post-body",
        ".available-content",
        ".body.markup",
        "article",
        "main",
        "[role=\"main\"]",
        ".prose",
        ".page-content",
        "#content",
        "#main-content",
    ];

    let mut best_html: Option<String> = None;
    let mut best_text_len: usize = 0;

    for sel_str in content_selectors {
        if let Ok(sel) = Selector::parse(sel_str) {
            for el in document.select(&sel) {
                let inner = el.html();
                if inner.trim().len() < 40 {
                    continue;
                }
                let stripped = strip_boilerplate_blocks(&inner);
                let visible_len = visible_text_len(&stripped);
                if visible_len > best_text_len {
                    best_text_len = visible_len;
                    best_html = Some(stripped);
                }
            }
        }
    }

    // Safety guard: compare against boilerplate-stripped `<body>` so pages whose real article
    // lives outside a tiny `<main>` banner (like WordPress/Elementor blogs) are never truncated.
    let body_stripped = Selector::parse("body")
        .ok()
        .and_then(|sel| document.select(&sel).next())
        .map(|el| strip_boilerplate_blocks(&el.html()));

    let chosen_html = match (best_html, body_stripped) {
        (Some(best), Some(body_clean)) => {
            let body_len = visible_text_len(&body_clean);
            if body_len > 1_200 && best_text_len * 4 < body_len {
                body_clean
            } else {
                best
            }
        }
        (Some(best), None) => best,
        (None, Some(body_clean)) => body_clean,
        (None, None) => strip_boilerplate_blocks(raw_html),
    };

    let converted = convert_html_fragment(&chosen_html);
    let cleaned = postprocess_converted_markdown(&converted);
    let normalized = collapse_blank_lines(&cleaned);

    let mut final_md = String::new();
    if !normalized.trim_start().starts_with("# ") {
        final_md.push_str(&format!("# {title}\n\n"));
    }
    final_md.push_str(&format!("> Source: {url}\n\n"));
    final_md.push_str(normalized.trim());
    final_md.push('\n');

    Ok((title, final_md))
}

fn convert_html_fragment(cleaned_html: &str) -> String {
    let converter = HtmlToMarkdown::builder()
        .skip_tags(vec![
            "script", "style", "noscript", "nav", "header", "footer", "aside", "iframe", "form",
            "button", "svg",
        ])
        .build();

    converter
        .convert(cleaned_html)
        .unwrap_or_else(|_| strip_tags_fallback(cleaned_html))
}

/// Remove empty anchor noise (`[](#foo)`), unwrap heading self-links (`# [Title](#title)`),
/// drop empty image link wrappers (`[Sponsored ![]()]()`), and normalize code fences.
fn postprocess_converted_markdown(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_fence = false;

    for raw_line in input.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            out.push_str(&normalize_fence_line(raw_line));
            out.push('\n');
            continue;
        }
        if in_fence {
            out.push_str(raw_line);
            out.push('\n');
            continue;
        }

        // Drop standalone empty anchor lines like `[](#challenges)` or `[Sponsored ![]()]()`
        if is_empty_anchor_line(trimmed) {
            continue;
        }

        // Clean heading self-links: `## [What is SQLi?](#what-is-sqli)` -> `## What is SQLi?`
        let line = if trimmed.starts_with('#') {
            clean_heading_self_links(raw_line)
        } else {
            strip_inline_empty_anchors(raw_line)
        };

        out.push_str(&line);
        out.push('\n');
    }

    out
}

fn is_empty_anchor_line(trimmed: &str) -> bool {
    if trimmed.starts_with("[](") && trimmed.ends_with(')') && trimmed.matches("](").count() == 1 {
        return true;
    }
    if trimmed == "[Sponsored ![]()]()" || trimmed == "[![]()]()" {
        return true;
    }
    false
}

fn clean_heading_self_links(line: &str) -> String {
    let stripped = strip_inline_empty_anchors(line);
    let hashes_len = stripped.bytes().take_while(|&b| b == b'#').count();
    if hashes_len == 0 || hashes_len > 6 {
        return stripped;
    }
    let rest = stripped[hashes_len..].trim();
    // Match `[Heading Text](#anchor)`
    if let Some(inner) = rest.strip_prefix('[') {
        if let Some(close) = inner.find("](#") {
            if inner.ends_with(')') {
                let text = inner[..close].trim();
                let hashes = &stripped[..hashes_len];
                return format!("{hashes} {text}");
            }
        }
    }
    stripped
}

fn strip_inline_empty_anchors(line: &str) -> String {
    let mut cur = line.to_string();
    while let Some(start) = cur.find("[](#") {
        if let Some(rel_end) = cur[start + 4..].find(')') {
            let end = start + 4 + rel_end + 1;
            cur.replace_range(start..end, "");
        } else {
            break;
        }
    }
    cur
}

fn visible_text_len(html: &str) -> usize {
    let doc = Html::parse_fragment(html);
    let mut count = 0usize;
    for chunk in doc.root_element().text() {
        for word in chunk.split_whitespace() {
            count += word.len() + 1;
        }
    }
    count
}

fn stripped_body_chars(md: &str) -> usize {
    md.lines()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with("# ") && !t.starts_with("> Source:")
        })
        .map(|l| l.trim().len())
        .sum()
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
        if let Ok(decoded) =
            base64::engine::general_purpose::STANDARD_NO_PAD.decode(b64.trim_end_matches('='))
        {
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

    // 2. Follow HTTP redirect fallback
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
    let post = listings.first()?.pointer("/data/children/0/data")?;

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

// ---------------------------------------------------------------------------
// Shared Markdown, HTML & Filename Utilities
// ---------------------------------------------------------------------------

fn ensure_source_header(body: &str, title: &str, source_url: &str) -> String {
    let trimmed = body.trim();
    let mut out = String::with_capacity(trimmed.len() + 128);
    if !trimmed.starts_with("# ") {
        out.push_str(&format!("# {title}\n\n"));
    }
    if !trimmed.lines().take(12).any(|l| l.trim().starts_with("> Source:")) {
        out.push_str(&format!("> Source: {source_url}\n\n"));
    }
    out.push_str(trimmed);
    out.push('\n');
    out
}

/// Normalize HackMD / HedgeDoc fenced code info strings (` ```python= ` -> ` ```python `).
fn normalize_markdown_fences(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for line in input.lines() {
        out.push_str(&normalize_fence_line(line));
        out.push('\n');
    }
    out
}

fn normalize_fence_line(line: &str) -> String {
    let trimmed = line.trim_start();
    let indent_len = line.len() - trimmed.len();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let info = rest.trim();
        if !info.is_empty() {
            let cleaned = info
                .split(['=', '{', ' '])
                .next()
                .unwrap_or(info)
                .trim_end_matches('=');
            if cleaned != info {
                return format!("{}```{cleaned}", &line[..indent_len]);
            }
        }
    }
    line.to_string()
}

fn strip_yaml_frontmatter(input: &str) -> (Option<String>, &str) {
    let trimmed = input.trim_start_matches('\u{feff}');
    if let Some(after_open) = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))
    {
        if let Some(end_idx) = after_open.find("\n---\n").or_else(|| after_open.find("\n---\r\n")) {
            let fm = &after_open[..end_idx];
            let title = fm.lines().find_map(|l| {
                let rest = l.trim().strip_prefix("title:")?;
                let val = rest.trim().trim_matches(|c| c == '"' || c == '\'');
                if val.is_empty() {
                    None
                } else {
                    Some(val.to_string())
                }
            });
            let body_start = end_idx + 5;
            if body_start <= after_open.len() {
                return (title, &after_open[body_start..]);
            }
        }
    }
    (None, input)
}

fn is_markdown_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".md")
        || lower.ends_with(".markdown")
        || lower.ends_with(".mdx")
        || lower.ends_with(".mkd")
}

fn looks_binary(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(1024)];
    sample.contains(&0u8)
}

fn safe_code_fence(code: &str) -> &'static str {
    if code.contains("````") {
        "`````"
    } else if code.contains("```") {
        "````"
    } else {
        "```"
    }
}

fn detect_code_language(filename: &str) -> &'static str {
    let lower = filename.to_ascii_lowercase();
    if lower == "dockerfile" || lower.ends_with(".dockerfile") {
        return "dockerfile";
    }
    if lower == "makefile" || lower == "gnumakefile" {
        return "makefile";
    }
    match lower.rsplit('.').next().unwrap_or("") {
        "py" | "pyw" => "python",
        "rs" => "rust",
        "go" => "go",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" | "hh" => "cpp",
        "js" | "mjs" | "cjs" => "javascript",
        "ts" | "tsx" => "typescript",
        "jsx" => "jsx",
        "sh" | "bash" | "zsh" => "bash",
        "ps1" | "psm1" => "powershell",
        "rb" => "ruby",
        "php" => "php",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "cs" => "csharp",
        "sql" => "sql",
        "yml" | "yaml" => "yaml",
        "json" | "jsonl" => "json",
        "toml" => "toml",
        "xml" | "svg" => "xml",
        "html" | "htm" => "html",
        "css" | "scss" => "css",
        "sol" => "rust",
        "asm" | "s" => "nasm",
        "lua" => "lua",
        "pl" | "pm" => "perl",
        "r" => "r",
        "diff" | "patch" => "diff",
        "ini" | "cfg" | "conf" => "ini",
        _ => "text",
    }
}

fn encode_url_path_segments(path: &str) -> String {
    path.split('/')
        .map(|seg| {
            let mut enc = String::with_capacity(seg.len());
            for b in seg.bytes() {
                if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                    enc.push(b as char);
                } else {
                    enc.push_str(&format!("%{b:02X}"));
                }
            }
            enc
        })
        .collect::<Vec<_>>()
        .join("/")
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
        "noscript",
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
        ".share-buttons",
        ".related-posts",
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

    #[test]
    fn falls_back_to_body_when_main_is_tiny_promo_banner() {
        let long_body = "Real forensic analysis of BlackSuit ransomware payload. ".repeat(40);
        let html = format!(
            r#"<html><body>
                <main><p>Book a Demo</p></main>
                <div class="elementor-post"><h1>BlackSuit Report</h1><p>{long_body}</p></div>
            </body></html>"#
        );
        let url = Url::parse("https://thedfirreport.com/blacksuit").expect("url");
        let (_, md) = html_to_clean_markdown(&html, &url).expect("convert");
        assert!(md.contains("Real forensic analysis of BlackSuit ransomware"));
    }

    #[test]
    fn rewrites_github_relative_images_and_links() {
        let md = "See ![banner](assets/banner.png) and [Kewiri](crypto/Kewiri) or [parent](../README.md).\n```\n![ignore](inside/code.png)\n```";
        let out = rewrite_github_relative_refs(md, "hackthebox", "ca-2025", "main", "web/chal");
        assert!(out.contains(
            "![banner](https://raw.githubusercontent.com/hackthebox/ca-2025/main/web/chal/assets/banner.png)"
        ));
        assert!(out.contains(
            "[Kewiri](https://github.com/hackthebox/ca-2025/blob/main/web/chal/crypto/Kewiri)"
        ));
        assert!(out.contains(
            "[parent](https://github.com/hackthebox/ca-2025/blob/main/web/README.md)"
        ));
        assert!(out.contains("![ignore](inside/code.png)"));
    }

    #[test]
    fn normalizes_hackmd_code_fences_and_heading_links() {
        assert_eq!(normalize_fence_line("```python="), "```python");
        assert_eq!(normalize_fence_line("```bash=10"), "```bash");
        assert_eq!(
            clean_heading_self_links("## [SQL Injection](#sql-injection)"),
            "## SQL Injection"
        );
        assert!(is_empty_anchor_line("[](#challenges)"));
    }

    #[test]
    fn renders_hackerone_report_json_cleanly() {
        let json = r###"{
            "id": 510152,
            "title": "Bypass enables stored XSS",
            "severity_rating": "high",
            "severity": {"score": 8.7},
            "weakness": {"name": "HTTP Request Smuggling"},
            "formatted_bounty": "$20,000",
            "readable_substate": "Resolved",
            "disclosed_at": "2019-08-07T21:55:24.339Z",
            "reporter": {"username": "albinowax"},
            "team": {"handle": "paypal", "profile": {"name": "PayPal"}},
            "summaries": [{"category": "team", "content": "Request smuggling cached redirect."}],
            "vulnerability_information": "## Steps\nSend smuggling payload."
        }"###;
        let page = render_hackerone_report_json(json, "510152").expect("h1 render");
        assert!(page.title.contains("[h1] PayPal:"));
        assert!(page.markdown.contains("| **Bounty** | **$20,000** |"));
        assert!(page.markdown.contains("| **Severity** | **HIGH** (CVSS 8.7) |"));
        assert!(page.markdown.contains("HTTP Request Smuggling"));
        assert!(page.markdown.contains("## Disclosure Summary"));
        assert!(page.markdown.contains("## Vulnerability Report"));
    }
}
