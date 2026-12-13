use crate::config::AppPaths;
use crate::core::models::LiveSearchResult;
use crate::core::search::{distill_query_for_web, rrf_scores};
use crate::error::Result;
use reqwest::Client;
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::{Mutex, OnceCell};
use tracing::debug;
use url::Url;

const ZEROXDF_BASE_URL: &str = "https://0xdf.gitlab.io";
const FORTISEC_H1_REPORTS_URL: &str = "https://reports.fortisec.co.uk/data/reports.json";
const FORTISEC_H1_ENRICHMENT_URL: &str = "https://reports.fortisec.co.uk/data/enrichment.json";
const FORTISEC_H1_POC_URL: &str = "https://reports.fortisec.co.uk/data/poc-flags.json";
const FORTISEC_CACHE_TTL_SECS: u64 = 12 * 60 * 60;
const LIVE_CACHE_CAPACITY: usize = 64;

type LiveQueryCache = Mutex<VecDeque<(String, Vec<LiveSearchResult>)>>;

fn live_query_cache() -> &'static LiveQueryCache {
    static CACHE: OnceLock<LiveQueryCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(VecDeque::with_capacity(LIVE_CACHE_CAPACITY)))
}

/// Cached metadata for a single post or cheatsheet parsed from `https://0xdf.gitlab.io/`.
#[derive(Debug, Clone)]
struct ZeroXdfEntry {
    title: String,
    title_lower: String,
    url: String,
    date: String,
    tags: Vec<String>,
    summary: String,
    summary_lower: String,
    is_cheatsheet: bool,
}

static ZEROXDF_INDEX: OnceCell<Vec<ZeroXdfEntry>> = OnceCell::const_new();

/// Cached metadata for a publicly disclosed HackerOne report indexed from `reports.fortisec.co.uk`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct H1ReportRecord {
    id: String,
    program: String,
    title: String,
    link: String,
    upvotes: u64,
    bounty: f64,
    vuln_type: String,
    severity: String,
    cves: Vec<String>,
    disclosed_date: String,
    researcher: String,
    has_poc: bool,
}

#[derive(Debug, Clone)]
struct H1ReportEntry {
    rec: H1ReportRecord,
    title_lower: String,
    program_lower: String,
    vuln_lower: String,
    researcher_lower: String,
    cves_lower: String,
}

impl From<H1ReportRecord> for H1ReportEntry {
    fn from(rec: H1ReportRecord) -> Self {
        let title_lower = rec.title.to_ascii_lowercase();
        let program_lower = rec.program.to_ascii_lowercase();
        let vuln_lower = rec.vuln_type.to_ascii_lowercase();
        let researcher_lower = rec.researcher.to_ascii_lowercase();
        let cves_lower = rec.cves.join(" ").to_ascii_lowercase();
        Self {
            rec,
            title_lower,
            program_lower,
            vuln_lower,
            researcher_lower,
            cves_lower,
        }
    }
}

static FORTISEC_H1_INDEX: OnceCell<Vec<H1ReportEntry>> = OnceCell::const_new();

/// Perform on-demand real-time search across Tavily (when configured via `TAVILY_API_KEY` or
/// `~/.config/chtsht/secrets.toml`), Reddit, X/Twitter, 0xdf (HTB writeups + cheatsheets),
/// Wikipedia, Google, DuckDuckGo HTML, and GitHub repositories — fused via Reciprocal Rank
/// Fusion (RRF) with an LRU query cache.
///
/// Prefix a query with `tavily `, `reddit `, `r/<sub> `, `x `, `0xdf `, or `wiki ` to scope
/// live search to that source.
pub async fn live_web_search(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<LiveSearchResult>> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let cache_key = format!("{}|{}", trimmed.to_ascii_lowercase(), limit);
    {
        let cache = live_query_cache().lock().await;
        if let Some((_, cached)) = cache.iter().find(|(k, _)| k == &cache_key) {
            return Ok(cached.clone());
        }
    }

    if let Some(rest) = strip_h1_prefix(trimmed) {
        let res = search_fortisec_h1(client, rest, limit).await?;
        cache_live_results(cache_key, &res).await;
        return Ok(res);
    }

    if let Some((subreddit, rest)) = strip_reddit_prefix(trimmed) {
        if rest.is_empty() {
            return Ok(Vec::new());
        }
        let res = search_reddit(client, rest, subreddit, limit).await?;
        cache_live_results(cache_key, &res).await;
        return Ok(res);
    }

    if let Some(rest) = strip_x_prefix(trimmed) {
        if rest.is_empty() {
            return Ok(Vec::new());
        }
        let res = search_x(client, rest, limit).await?;
        cache_live_results(cache_key, &res).await;
        return Ok(res);
    }

    if let Some(rest) = strip_writeup_prefix(trimmed) {
        if rest.is_empty() {
            return Ok(Vec::new());
        }
        let res = search_writeups_focused(client, rest, limit).await?;
        cache_live_results(cache_key, &res).await;
        return Ok(res);
    }

    if let Some(rest) = strip_tavily_prefix(trimmed) {
        if rest.is_empty() {
            return Ok(Vec::new());
        }
        let res = search_tavily(client, rest, limit).await?;
        cache_live_results(cache_key, &res).await;
        return Ok(res);
    }

    if let Some(rest) = strip_0xdf_prefix(trimmed) {
        if rest.is_empty() {
            return Ok(Vec::new());
        }
        let res = search_0xdf(client, rest, limit).await?;
        cache_live_results(cache_key, &res).await;
        return Ok(res);
    }

    if let Some(rest) = strip_wiki_prefix(trimmed) {
        if rest.is_empty() {
            return Ok(Vec::new());
        }
        let res = search_wikipedia(client, rest, limit).await?;
        cache_live_results(cache_key, &res).await;
        return Ok(res);
    }

    // Distill huge pasted paragraphs (e.g. challenge descriptions / logs) into concise
    // high-signal fingerprint terms so external web APIs respond fast instead of choking.
    let effective_query = distill_query_for_web(trimmed);
    let q = effective_query.as_str();

    let oxdf_limit = (limit / 2).clamp(6, 12);
    let h1_limit = (limit / 2).clamp(6, 14);
    let tavily_query = enrich_security_web_query(q);
    let gh_writeup_query = format!("{q} writeup OR ctf");
    let (
        tavily_res,
        h1_res,
        reddit_res,
        x_res,
        oxdf_res,
        wiki_res,
        google_res,
        ddg_res,
        gh_res,
        gh_wu_res,
    ) = tokio::join!(
        search_tavily(client, &tavily_query, limit.min(18)),
        search_fortisec_h1(client, q, h1_limit),
        search_reddit(client, q, None, limit.min(8)),
        search_x(client, &tavily_query, limit.min(8)),
        search_0xdf(client, q, oxdf_limit),
        search_wikipedia(client, q, limit.min(8)),
        search_google(client, q, limit.min(8)),
        search_duckduckgo_html(client, q, limit.min(12)),
        search_github_repos(client, q, limit.min(8)),
        search_github_repos(client, &gh_writeup_query, limit.min(8))
    );

    let tavily_items = match tavily_res {
        Ok(items) => items,
        Err(err) => {
            debug!(error = %err, "Tavily live search failed");
            Vec::new()
        }
    };
    let h1_items = match h1_res {
        Ok(items) => items,
        Err(err) => {
            debug!(error = %err, "FortiSec [h1] live search failed");
            Vec::new()
        }
    };
    let reddit_items = match reddit_res {
        Ok(items) => items,
        Err(err) => {
            debug!(error = %err, "Reddit live search failed");
            Vec::new()
        }
    };
    let x_items = match x_res {
        Ok(items) => items,
        Err(err) => {
            debug!(error = %err, "X live search failed");
            Vec::new()
        }
    };
    let oxdf_items = match oxdf_res {
        Ok(items) => items,
        Err(err) => {
            debug!(error = %err, "0xdf live search failed");
            Vec::new()
        }
    };
    let wiki_items = match wiki_res {
        Ok(items) => items,
        Err(err) => {
            debug!(error = %err, "Wikipedia live search failed");
            Vec::new()
        }
    };
    let google_items = match google_res {
        Ok(items) => items,
        Err(err) => {
            debug!(error = %err, "Google live search failed");
            Vec::new()
        }
    };
    let ddg_items = match ddg_res {
        Ok(items) => items,
        Err(err) => {
            debug!(error = %err, "DuckDuckGo live search failed");
            Vec::new()
        }
    };
    let mut gh_items = match gh_res {
        Ok(items) => items,
        Err(err) => {
            debug!(error = %err, "GitHub live search failed");
            Vec::new()
        }
    };
    if let Ok(wu_items) = gh_wu_res {
        gh_items.extend(wu_items);
    }

    let combined = fuse_live_results_rrf(
        tavily_items,
        h1_items,
        reddit_items,
        x_items,
        oxdf_items,
        wiki_items,
        google_items,
        ddg_items,
        gh_items,
        limit,
    );
    cache_live_results(cache_key, &combined).await;
    Ok(combined)
}

fn strip_h1_prefix(query: &str) -> Option<&str> {
    let trimmed = query.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower == "h1" || lower == "[h1]" || lower == "hackerone" {
        Some("")
    } else if lower.starts_with("h1 ") || lower.starts_with("h1:") {
        Some(trimmed[3..].trim())
    } else if lower.starts_with("[h1] ") || lower.starts_with("[h1]:") {
        Some(trimmed[5..].trim())
    } else if lower.starts_with("hackerone ") || lower.starts_with("hackerone:") {
        Some(trimmed[10..].trim())
    } else {
        None
    }
}

fn strip_reddit_prefix(query: &str) -> Option<(Option<&str>, &str)> {
    let lower = query.to_ascii_lowercase();
    if lower.starts_with("reddit ") || lower.starts_with("reddit:") {
        return Some((None, query[7..].trim()));
    }
    if lower.starts_with("r/") {
        let rest = &query[2..];
        let (sub, q) = rest
            .split_once(char::is_whitespace)
            .map(|(s, q)| (s.trim(), q.trim()))
            .unwrap_or((rest.trim(), ""));
        if !sub.is_empty() && sub.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Some((Some(sub), q));
        }
    }
    None
}

fn strip_x_prefix(query: &str) -> Option<&str> {
    let lower = query.to_ascii_lowercase();
    if lower.starts_with("x ") || lower.starts_with("x:") {
        Some(query[2..].trim())
    } else if lower.starts_with("twitter ") || lower.starts_with("twitter:") {
        Some(query[8..].trim())
    } else {
        None
    }
}

fn strip_writeup_prefix(query: &str) -> Option<&str> {
    let lower = query.to_ascii_lowercase();
    if lower.starts_with("writeup ") || lower.starts_with("writeup:") {
        Some(query[8..].trim())
    } else if lower.starts_with("writeups ") || lower.starts_with("writeups:") {
        Some(query[9..].trim())
    } else if lower.starts_with("ctftime ") || lower.starts_with("ctftime:") {
        Some(query[8..].trim())
    } else {
        None
    }
}

/// Focused writeup hunter across CTFtime, 0xdf, Medium InfoSec Write-ups, HackTricks, Exploit-Notes,
/// PortSwigger, and GitHub CTF writeup repositories.
async fn search_writeups_focused(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<LiveSearchResult>> {
    let writeup_domains = [
        "ctftime.org",
        "0xdf.gitlab.io",
        "github.com",
        "gist.github.com",
        "hackmd.io",
        "gitbook.io",
        "gitbook.site",
        "book.hacktricks.wiki",
        "exploit-notes.hdks.org",
        "medium.com",
        "infosecwriteups.com",
        "dev.to",
        "substack.com",
        "portswigger.net",
        "thedfirreport.com",
        "posts.specterops.io",
        "blog.trailofbits.com",
        "synacktiv.com",
    ];
    let wu_q = format!("{query} writeup OR walkthrough");
    let gh_q = format!("{query} writeup OR ctf");
    let (tavily_res, h1_res, oxdf_res, gh_res) = tokio::join!(
        search_tavily_domains(
            client,
            &wu_q,
            &writeup_domains,
            "Writeup",
            limit.min(20),
        ),
        search_fortisec_h1(client, query, limit.min(10)),
        search_0xdf(client, query, limit.min(8)),
        search_github_repos(client, &gh_q, limit.min(10))
    );

    let tavily_items = tavily_res.unwrap_or_default();
    let h1_items = h1_res.unwrap_or_default();
    let oxdf_items = oxdf_res.unwrap_or_default();
    let gh_items = gh_res.unwrap_or_default();

    Ok(fuse_live_results_rrf(
        tavily_items,
        h1_items,
        Vec::new(),
        Vec::new(),
        oxdf_items,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        gh_items,
        limit,
    ))
}

fn strip_tavily_prefix(query: &str) -> Option<&str> {
    let lower = query.to_ascii_lowercase();
    if lower.starts_with("tavily ") || lower.starts_with("tavily:") {
        Some(query[7..].trim())
    } else if lower.starts_with("tvly ") || lower.starts_with("tvly:") {
        Some(query[5..].trim())
    } else {
        None
    }
}

fn strip_wiki_prefix(query: &str) -> Option<&str> {
    let lower = query.to_ascii_lowercase();
    if lower.starts_with("wiki ") || lower.starts_with("wiki:") {
        Some(query[5..].trim())
    } else if lower.starts_with("wikipedia ") || lower.starts_with("wikipedia:") {
        Some(query[10..].trim())
    } else {
        None
    }
}

async fn cache_live_results(key: String, results: &[LiveSearchResult]) {
    if results.is_empty() {
        return;
    }
    let mut cache = live_query_cache().lock().await;
    if let Some(pos) = cache.iter().position(|(k, _)| k == &key) {
        cache.remove(pos);
    }
    if cache.len() >= LIVE_CACHE_CAPACITY {
        cache.pop_front();
    }
    cache.push_back((key, results.to_vec()));
}

/// Fuse multi-engine web results with Reciprocal Rank Fusion (RRF, k=60) + domain authority boost.
#[allow(clippy::too_many_arguments)]
fn fuse_live_results_rrf(
    tavily: Vec<LiveSearchResult>,
    h1_reports: Vec<LiveSearchResult>,
    reddit: Vec<LiveSearchResult>,
    x_posts: Vec<LiveSearchResult>,
    oxdf: Vec<LiveSearchResult>,
    wiki: Vec<LiveSearchResult>,
    google: Vec<LiveSearchResult>,
    ddg: Vec<LiveSearchResult>,
    gh: Vec<LiveSearchResult>,
    limit: usize,
) -> Vec<LiveSearchResult> {
    let tavily_keys: Vec<String> = tavily.iter().map(|r| canonical_url_key(&r.url)).collect();
    let h1_keys: Vec<String> = h1_reports.iter().map(|r| canonical_url_key(&r.url)).collect();
    let reddit_keys: Vec<String> = reddit.iter().map(|r| canonical_url_key(&r.url)).collect();
    let x_keys: Vec<String> = x_posts.iter().map(|r| canonical_url_key(&r.url)).collect();
    let oxdf_keys: Vec<String> = oxdf.iter().map(|r| canonical_url_key(&r.url)).collect();
    let wiki_keys: Vec<String> = wiki.iter().map(|r| canonical_url_key(&r.url)).collect();
    let google_keys: Vec<String> = google.iter().map(|r| canonical_url_key(&r.url)).collect();
    let ddg_keys: Vec<String> = ddg.iter().map(|r| canonical_url_key(&r.url)).collect();
    let gh_keys: Vec<String> = gh.iter().map(|r| canonical_url_key(&r.url)).collect();

    let fused = rrf_scores(&[
        (&tavily_keys, 1.55),
        (&h1_keys, 1.52),
        (&oxdf_keys, 1.50),
        (&reddit_keys, 1.45),
        (&x_keys, 1.40),
        (&wiki_keys, 1.35),
        (&ddg_keys, 1.25),
        (&google_keys, 1.15),
        (&gh_keys, 1.05),
    ]);

    let mut by_key: HashMap<String, LiveSearchResult> = HashMap::new();
    for item in h1_reports
        .into_iter()
        .chain(reddit)
        .chain(x_posts)
        .chain(tavily)
        .chain(oxdf)
        .chain(wiki)
        .chain(ddg)
        .chain(google)
        .chain(gh)
    {
        let key = canonical_url_key(&item.url);
        by_key.entry(key).or_insert(item);
    }

    let mut ranked: Vec<(f64, LiveSearchResult)> = by_key
        .into_iter()
        .map(|(key, item)| {
            let base = fused.get(&key).copied().unwrap_or(0.0);
            let boost = domain_authority_boost(&item.url);
            (base * boost, item)
        })
        .collect();

    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));

    // Enforce source diversity (max 2 per source in the first pass, then fill remaining slots)
    // so Tavily, Reddit, X, 0xdf, Wikipedia & GitHub all stay visible in the Web Live pane.
    let mut per_source: HashMap<String, usize> = HashMap::new();
    let mut selected: Vec<LiveSearchResult> = Vec::with_capacity(limit);
    let mut overflow: Vec<LiveSearchResult> = Vec::new();

    for (_, item) in ranked {
        let count = per_source.entry(item.source.clone()).or_insert(0);
        if *count < 2 && selected.len() < limit {
            *count += 1;
            selected.push(item);
        } else {
            overflow.push(item);
        }
    }
    for item in overflow {
        if selected.len() >= limit {
            break;
        }
        selected.push(item);
    }
    selected
}

#[derive(Debug, Serialize)]
struct TavilySearchRequest<'a> {
    query: &'a str,
    search_depth: &'static str,
    topic: &'static str,
    max_results: usize,
    include_answer: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    include_domains: Vec<&'a str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    exclude_domains: Vec<&'a str>,
}

/// Expand short security abbreviations and add subtle cybersecurity/CTF intent for Tavily & X
/// so queries like `sqli` or `Free services` return security writeups instead of corporate SaaS/LinkedIn pages.
fn enrich_security_web_query(raw: &str) -> String {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let expanded = match lower.as_str() {
        "sqli" => "SQL injection cybersecurity pentest",
        "xss" => "cross site scripting XSS cybersecurity pentest",
        "privesc" => "privilege escalation linux windows pentest",
        "lfi" => "local file inclusion LFI pentest",
        "rfi" => "remote file inclusion RFI pentest",
        "rce" => "remote code execution RCE exploit",
        "ssrf" => "server side request forgery SSRF pentest",
        "ssti" => "server side template injection SSTI pentest",
        "xxe" => "XML external entity XXE pentest",
        "csrf" => "cross site request forgery CSRF pentest",
        "idor" | "bola" => "IDOR BOLA broken object level authorization pentest",
        "adcs" => "Active Directory Certificate Services ADCS pentest",
        "bof" => "buffer overflow binary exploitation",
        "rop" => "return oriented programming ROP binary exploitation",
        "jwt" => "JSON Web Token JWT vulnerability pentest",
        "revshell" => "reverse shell pentest cheatsheet",
        _ => "",
    };
    if !expanded.is_empty() {
        return expanded.to_string();
    }

    let security_markers = [
        "ctf", "htb", "hackthebox", "writeup", "walkthrough", "pentest", "exploit", "cve-",
        "hacktricks", "owasp", "kerberoast", "adcs", "bloodhound", "injection", "bypass",
        "privesc", "malware", "forensics", "reverse", "pwn", "payload", "vulnerability",
        "security", "cyber", "apocalypse", "picoctf", "thm", "tryhackme", "burp", "nmap",
        "metasploit", "impacket", "shells", "xss", "sqli", "ssrf", "ssti", "lfi", "xxe",
    ];
    if security_markers.iter().any(|m| lower.contains(m)) {
        trimmed.to_string()
    } else {
        format!("{trimmed} cybersecurity OR ctf OR writeup")
    }
}

#[derive(Debug, Deserialize)]
struct TavilySearchResponse {
    #[serde(default)]
    results: Vec<TavilySearchItem>,
}

#[derive(Debug, Deserialize)]
struct TavilySearchItem {
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    content: String,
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

/// Tag results by authoritative domain (`Reddit`, `X`, `CTFtime`, `Medium`, `HackTricks`, `ExploitNotes`).
fn classify_live_source(url_str: &str, default_source: &str) -> String {
    if let Ok(parsed) = Url::parse(url_str) {
        if let Some(host) = parsed.host_str() {
            let h = host.to_ascii_lowercase();
            if h == "hackerone.com"
                || h.ends_with(".hackerone.com")
                || h == "reports.fortisec.co.uk"
            {
                return "h1".to_string();
            }
            if h == "reddit.com" || h.ends_with(".reddit.com") {
                return "Reddit".to_string();
            }
            if h == "x.com"
                || h.ends_with(".x.com")
                || h == "twitter.com"
                || h.ends_with(".twitter.com")
            {
                return "X".to_string();
            }
            if h == "ctftime.org" || h.ends_with(".ctftime.org") {
                return "CTFtime".to_string();
            }
            if h == "hackmd.io" || h.ends_with(".hackmd.io") {
                return "HackMD".to_string();
            }
            if h.ends_with(".gitbook.io") || h.ends_with(".gitbook.site") {
                return "GitBook".to_string();
            }
            if h == "github.com" || h == "www.github.com" || h == "gist.github.com" {
                return "GitHub".to_string();
            }
            if h == "gitlab.com" || h == "www.gitlab.com" {
                return "GitLab".to_string();
            }
            if h == "hacktricks.wiki" || h.ends_with(".hacktricks.wiki") || h.contains("hacktricks") {
                return "HackTricks".to_string();
            }
            if h.contains("exploit-notes") || h.contains("exploitnotes") {
                return "ExploitNotes".to_string();
            }
            if h == "medium.com" || h.ends_with(".medium.com") || h == "infosecwriteups.com" {
                return "Medium".to_string();
            }
            if h == "dev.to" || h == "www.dev.to" {
                return "Dev.to".to_string();
            }
            if h.ends_with(".substack.com") {
                return "Substack".to_string();
            }
            if h == "thedfirreport.com" || h.ends_with(".thedfirreport.com") {
                return "DFIR".to_string();
            }
            if h.contains("specterops.io")
                || h.contains("trailofbits.com")
                || h.contains("synacktiv.com")
                || h.contains("portswigger.net")
                || h.contains("googleprojectzero.blogspot.com")
            {
                return "Blog".to_string();
            }
        }
    }
    default_source.to_string()
}

/// Query Tavily Search REST API (`POST https://api.tavily.com/search`) when `TAVILY_API_KEY`
/// or `~/.config/chtsht/secrets.toml` (`tavily_api_key`) is configured.
async fn search_tavily(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<LiveSearchResult>> {
    search_tavily_domains(client, query, &[], "Tavily", limit).await
}

async fn search_tavily_domains(
    client: &Client,
    query: &str,
    domains: &[&str],
    default_source: &str,
    limit: usize,
) -> Result<Vec<LiveSearchResult>> {
    let Some(api_key) = resolve_tavily_key() else {
        return Ok(Vec::new());
    };

    let exclude_domains = if domains.is_empty() {
        vec![
            "linkedin.com",
            "rocketreach.co",
            "zoominfo.com",
            "crunchbase.com",
            "glassdoor.com",
            "indeed.com",
            "pinterest.com",
        ]
    } else {
        Vec::new()
    };

    let payload = TavilySearchRequest {
        query,
        search_depth: "basic",
        topic: "general",
        max_results: limit.clamp(1, 20),
        include_answer: false,
        include_domains: domains.to_vec(),
        exclude_domains,
    };
    let body = serde_json::to_string(&payload)?;

    let text = client
        .post("https://api.tavily.com/search")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .bearer_auth(api_key)
        .timeout(Duration::from_secs(6))
        .body(body)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;

    Ok(parse_tavily_json(&text, default_source, limit))
}

fn parse_tavily_json(
    json_str: &str,
    default_source: &str,
    limit: usize,
) -> Vec<LiveSearchResult> {
    let Ok(parsed) = serde_json::from_str::<TavilySearchResponse>(json_str) else {
        return Vec::new();
    };

    parsed
        .results
        .into_iter()
        .filter_map(|item| {
            let url = item.url.trim().to_string();
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return None;
            }
            let title = item.title.trim().to_string();
            let display_title = if title.is_empty() { url.clone() } else { title };
            let snippet: String = item
                .content
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(220)
                .collect();
            let source = classify_live_source(&url, default_source);
            Some(LiveSearchResult {
                title: display_title,
                url,
                snippet,
                source,
            })
        })
        .take(limit)
        .collect()
}

#[derive(Debug, Deserialize)]
struct RedditSearchEnvelope {
    data: Option<RedditListingData>,
}

#[derive(Debug, Deserialize)]
struct RedditListingData {
    #[serde(default)]
    children: Vec<RedditChild>,
}

#[derive(Debug, Deserialize)]
struct RedditChild {
    data: RedditPostData,
}

#[derive(Debug, Deserialize)]
struct RedditPostData {
    #[serde(default)]
    title: String,
    #[serde(default)]
    permalink: String,
    #[serde(default)]
    selftext: String,
    #[serde(default)]
    subreddit_name_prefixed: String,
    #[serde(default)]
    score: i64,
    #[serde(default)]
    num_comments: i64,
}

/// Search Reddit via direct JSON API first, falling back to Google News RSS `site:reddit.com`
/// (fast, CAPTCHA-free, zero API key) when Reddit blocks unauthenticated JSON requests.
async fn search_reddit(
    client: &Client,
    query: &str,
    subreddit: Option<&str>,
    limit: usize,
) -> Result<Vec<LiveSearchResult>> {
    if let Ok(direct) = search_reddit_json(client, query, subreddit, limit).await {
        if !direct.is_empty() {
            return Ok(direct);
        }
    }
    let scoped_query = match subreddit {
        Some(sub) => format!("site:reddit.com/r/{sub} {query}"),
        None => format!("site:reddit.com {query}"),
    };
    let mut items = search_google_news_rss(client, &scoped_query, limit).await?;
    for item in &mut items {
        item.source = "Reddit".to_string();
        if let Some(clean_title) = item.title.strip_suffix(" - Reddit") {
            item.title = clean_title.trim().to_string();
        }
    }
    Ok(items)
}

async fn search_reddit_json(
    client: &Client,
    query: &str,
    subreddit: Option<&str>,
    limit: usize,
) -> Result<Vec<LiveSearchResult>> {
    let base = match subreddit {
        Some(sub) => format!("https://www.reddit.com/r/{sub}/search.json"),
        None => "https://www.reddit.com/search.json".to_string(),
    };
    let mut url = Url::parse(&base)?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("q", query);
        pairs.append_pair("sort", "relevance");
        pairs.append_pair("limit", &limit.clamp(1, 15).to_string());
        pairs.append_pair("raw_json", "1");
        if subreddit.is_some() {
            pairs.append_pair("restrict_sr", "1");
        }
    }

    let text = client
        .get(url)
        .header("Accept", "application/json")
        .timeout(Duration::from_secs(2))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;

    Ok(parse_reddit_json(&text, limit))
}

fn parse_reddit_json(json_str: &str, limit: usize) -> Vec<LiveSearchResult> {
    let Ok(parsed) = serde_json::from_str::<RedditSearchEnvelope>(json_str) else {
        return Vec::new();
    };
    let Some(listing) = parsed.data else {
        return Vec::new();
    };

    listing
        .children
        .into_iter()
        .filter_map(|child| {
            let p = child.data;
            if p.title.trim().is_empty() || p.permalink.trim().is_empty() {
                return None;
            }
            let url = if p.permalink.starts_with("http") {
                p.permalink
            } else {
                format!("https://www.reddit.com{}", p.permalink)
            };
            let meta = format!(
                "{} · {}↑ · {} comments",
                p.subreddit_name_prefixed, p.score, p.num_comments
            );
            let body: String = p
                .selftext
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(160)
                .collect();
            let snippet = if body.is_empty() {
                meta
            } else {
                format!("{meta} — {body}")
            };
            Some(LiveSearchResult {
                title: p.title.trim().to_string(),
                url,
                snippet,
                source: "Reddit".to_string(),
            })
        })
        .take(limit)
        .collect()
}

/// Search X / Twitter posts via Tavily domain-scoped index (`x.com`, `twitter.com`).
async fn search_x(client: &Client, query: &str, limit: usize) -> Result<Vec<LiveSearchResult>> {
    search_tavily_domains(client, query, &["x.com", "twitter.com"], "X", limit).await
}

#[derive(Debug, Deserialize)]
struct WikiSearchEnvelope {
    query: Option<WikiSearchQuery>,
}

#[derive(Debug, Deserialize)]
struct WikiSearchQuery {
    #[serde(default)]
    search: Vec<WikiSearchItem>,
}

#[derive(Debug, Deserialize)]
struct WikiSearchItem {
    title: String,
    #[serde(default)]
    snippet: String,
}

/// Query Wikipedia's official MediaWiki JSON search API (fast, reliable, zero-CAPTCHA).
async fn search_wikipedia(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<LiveSearchResult>> {
    let mut url = Url::parse("https://en.wikipedia.org/w/api.php")?;
    url.query_pairs_mut()
        .append_pair("action", "query")
        .append_pair("list", "search")
        .append_pair("srsearch", query)
        .append_pair("srlimit", &limit.clamp(1, 10).to_string())
        .append_pair("format", "json")
        .append_pair("utf8", "1");

    let text = client
        .get(url)
        .header("Accept", "application/json")
        .timeout(Duration::from_secs(4))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;

    Ok(parse_wikipedia_json(&text))
}

fn parse_wikipedia_json(json_str: &str) -> Vec<LiveSearchResult> {
    let Ok(parsed) = serde_json::from_str::<WikiSearchEnvelope>(json_str) else {
        return Vec::new();
    };
    let Some(query) = parsed.query else {
        return Vec::new();
    };

    query
        .search
        .into_iter()
        .map(|item| {
            let slug = item.title.replace(' ', "_");
            let article_url = format!("https://en.wikipedia.org/wiki/{slug}");
            let clean_snip = strip_html_tags(&item.snippet);
            LiveSearchResult {
                title: item.title,
                url: article_url,
                snippet: if clean_snip.is_empty() {
                    "Wikipedia technical encyclopedia article".to_string()
                } else {
                    truncate_chars(&clean_snip, 180)
                },
                source: "Wikipedia".to_string(),
            }
        })
        .collect()
}

fn strip_html_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    collapse_ws(
        &out.replace("&quot;", "\"")
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&#039;", "'"),
    )
}

fn canonical_url_key(url: &str) -> String {
    url.trim()
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

fn domain_authority_boost(url: &str) -> f64 {
    let lower = url.to_ascii_lowercase();
    if lower.contains("0xdf.gitlab.io")
        || lower.contains("hackerone.com/reports")
        || lower.contains("hacktricks")
        || lower.contains("owasp.org")
        || lower.contains("portswigger.net")
        || lower.contains("thehacker.recipes")
        || lower.contains("gtfobins")
        || lower.contains("lolbas-project")
        || lower.contains("ired.team")
        || lower.contains("thedfirreport.com")
        || lower.contains("specterops.io")
    {
        1.25
    } else if lower.contains("en.wikipedia.org")
        || lower.contains("github.com")
        || lower.contains("hackmd.io")
        || lower.contains("gitbook.io")
        || lower.contains("ctftime.org")
        || lower.contains("nvd.nist.gov")
        || lower.contains("attack.mitre.org")
        || lower.contains("synacktiv.com")
        || lower.contains("trailofbits.com")
        || lower.contains("projectdiscovery.io")
        || lower.contains("googleprojectzero.blogspot.com")
        || lower.contains("dev.to")
    {
        1.15
    } else {
        1.0
    }
}

/// Query Google Programmable Search JSON API if `GOOGLE_API_KEY` + `GOOGLE_CSE_ID` are set,
/// otherwise query Google's public CAPTCHA-free Google News RSS search endpoint.
async fn search_google(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<LiveSearchResult>> {
    if let (Ok(api_key), Ok(cse_id)) = (
        std::env::var("GOOGLE_API_KEY"),
        std::env::var("GOOGLE_CSE_ID"),
    ) {
        if !api_key.trim().is_empty() && !cse_id.trim().is_empty() {
            if let Ok(items) =
                search_google_custom_api(client, query, &api_key, &cse_id, limit).await
            {
                if !items.is_empty() {
                    return Ok(items);
                }
            }
        }
    }

    search_google_news_rss(client, query, limit).await
}

#[derive(Debug, Deserialize)]
struct GoogleCseResponse {
    #[serde(default)]
    items: Vec<GoogleCseItem>,
}

#[derive(Debug, Deserialize)]
struct GoogleCseItem {
    title: Option<String>,
    link: Option<String>,
    snippet: Option<String>,
}

async fn search_google_custom_api(
    client: &Client,
    query: &str,
    api_key: &str,
    cse_id: &str,
    limit: usize,
) -> Result<Vec<LiveSearchResult>> {
    let mut url = Url::parse("https://www.googleapis.com/customsearch/v1")?;
    url.query_pairs_mut()
        .append_pair("key", api_key)
        .append_pair("cx", cse_id)
        .append_pair("q", query)
        .append_pair("num", &limit.clamp(1, 10).to_string());

    let text = client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let parsed: GoogleCseResponse = serde_json::from_str(&text)?;
    let out = parsed
        .items
        .into_iter()
        .filter_map(|item| {
            let title = item.title?.trim().to_string();
            let link = item.link?.trim().to_string();
            if title.is_empty() || link.is_empty() {
                return None;
            }
            Some(LiveSearchResult {
                title,
                url: link,
                snippet: collapse_ws(&item.snippet.unwrap_or_default()),
                source: "Google".to_string(),
            })
        })
        .collect();
    Ok(out)
}

async fn search_google_news_rss(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<LiveSearchResult>> {
    let mut url = Url::parse("https://news.google.com/rss/search")?;
    url.query_pairs_mut()
        .append_pair("q", query)
        .append_pair("hl", "en-US")
        .append_pair("gl", "US")
        .append_pair("ceid", "US:en");

    let bytes = client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;

    let feed = feed_rs::parser::parse(bytes.as_ref())?;
    let mut out = Vec::new();
    for entry in feed.entries.into_iter().take(limit) {
        let title = entry
            .title
            .as_ref()
            .map(|t| collapse_ws(&t.content))
            .unwrap_or_default();
        let link = entry
            .links
            .first()
            .map(|l| l.href.clone())
            .unwrap_or_default();
        if title.is_empty() || link.is_empty() {
            continue;
        }
        let pub_date = entry
            .published
            .map(|d| d.format("%b %d, %Y").to_string())
            .unwrap_or_default();
        let snippet = if pub_date.is_empty() {
            "Google real-time result".to_string()
        } else {
            format!("Published {pub_date} — Google real-time result")
        };
        out.push(LiveSearchResult {
            title,
            url: link,
            snippet,
            source: "Google".to_string(),
        });
    }
    Ok(out)
}

fn strip_0xdf_prefix(query: &str) -> Option<&str> {
    let lower = query.to_ascii_lowercase();
    if lower.starts_with("0xdf ") || lower.starts_with("0xdf:") {
        Some(query[5..].trim())
    } else {
        None
    }
}

/// Fetch & cache the 0xdf post/cheatsheet index once per process, then rank entries in memory.
async fn search_0xdf(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<LiveSearchResult>> {
    let entries = ZEROXDF_INDEX
        .get_or_try_init(|| fetch_0xdf_index(client))
        .await?;
    Ok(rank_0xdf_entries(entries, query, limit))
}

async fn fetch_0xdf_index(client: &Client) -> Result<Vec<ZeroXdfEntry>> {
    let html = client
        .get(format!("{ZEROXDF_BASE_URL}/"))
        .header("Accept", "text/html,application/xhtml+xml")
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    Ok(parse_0xdf_homepage(&html))
}

fn parse_0xdf_homepage(html: &str) -> Vec<ZeroXdfEntry> {
    let doc = Html::parse_document(html);
    let Ok(li_sel) = Selector::parse("li.post-list-li") else {
        return Vec::new();
    };
    let Ok(link_sel) = Selector::parse("a.post-link") else {
        return Vec::new();
    };
    let Ok(meta_sel) = Selector::parse("span.post-meta") else {
        return Vec::new();
    };
    let Ok(tag_sel) = Selector::parse("a.post-tag") else {
        return Vec::new();
    };
    let Ok(para_sel) = Selector::parse("div.post-details p") else {
        return Vec::new();
    };

    let mut entries = Vec::new();
    for item in doc.select(&li_sel) {
        let Some(link) = item.select(&link_sel).next() else {
            continue;
        };
        let Some(raw_href) = link.value().attr("href") else {
            continue;
        };
        let title = collapse_ws(&link.text().collect::<Vec<_>>().join(" "));
        if title.is_empty() {
            continue;
        }
        let url = if raw_href.starts_with("http://") || raw_href.starts_with("https://") {
            raw_href.to_string()
        } else {
            format!("{ZEROXDF_BASE_URL}/{}", raw_href.trim_start_matches('/'))
        };
        let date = item
            .select(&meta_sel)
            .next()
            .map(|el| collapse_ws(&el.text().collect::<Vec<_>>().join(" ")))
            .unwrap_or_default();
        let tags: Vec<String> = item
            .select(&tag_sel)
            .map(|el| {
                collapse_ws(&el.text().collect::<Vec<_>>().join(" ")).to_ascii_lowercase()
            })
            .filter(|t| !t.is_empty())
            .collect();
        let summary = item
            .select(&para_sel)
            .map(|el| collapse_ws(&el.text().collect::<Vec<_>>().join(" ")))
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");

        let is_cheatsheet = raw_href.contains("/cheatsheets/");
        entries.push(ZeroXdfEntry {
            title_lower: title.to_ascii_lowercase(),
            summary_lower: summary.to_ascii_lowercase(),
            title,
            url,
            date,
            tags,
            summary,
            is_cheatsheet,
        });
    }

    entries
}

fn rank_0xdf_entries(
    entries: &[ZeroXdfEntry],
    query: &str,
    limit: usize,
) -> Vec<LiveSearchResult> {
    let query_lower = query.trim().to_ascii_lowercase();
    let tokens: Vec<&str> = query_lower
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return Vec::new();
    }

    let mut scored_all: Vec<(u32, usize, &ZeroXdfEntry)> = Vec::new();
    let mut scored_partial: Vec<(u32, usize, &ZeroXdfEntry)> = Vec::new();

    for (idx, entry) in entries.iter().enumerate() {
        let mut score = 0u32;
        let mut matched_tokens = 0usize;

        if entry.title_lower.contains(&query_lower) {
            score += 40;
        }

        for tok in &tokens {
            let mut tok_matched = false;

            if entry.title_lower.contains(tok) {
                score += 14;
                if entry
                    .title_lower
                    .split(|c: char| !c.is_alphanumeric() && c != '-')
                    .any(|w| w == *tok)
                {
                    score += 8;
                }
                tok_matched = true;
            }

            if entry.tags.iter().any(|tag| tag == tok) {
                score += 12;
                tok_matched = true;
            } else if entry.tags.iter().any(|tag| tag.contains(tok)) {
                score += 6;
                tok_matched = true;
            }

            if entry.summary_lower.contains(tok) {
                score += 3;
                tok_matched = true;
            }

            if tok_matched {
                matched_tokens += 1;
            }
        }

        if matched_tokens == 0 {
            continue;
        }

        if entry.is_cheatsheet {
            score += 5;
        }

        if matched_tokens == tokens.len() {
            scored_all.push((score, idx, entry));
        } else {
            scored_partial.push((score, idx, entry));
        }
    }

    let mut chosen = if !scored_all.is_empty() {
        scored_all
    } else {
        scored_partial
    };

    // Higher score first; tie-break by recency (lower homepage index = newer post)
    chosen.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    chosen
        .into_iter()
        .take(limit)
        .map(|(_, _, entry)| {
            let title = if entry.date.is_empty() {
                entry.title.clone()
            } else {
                format!("{} ({})", entry.title, entry.date)
            };
            let snippet = if !entry.summary.is_empty() {
                truncate_chars(&entry.summary, 180)
            } else if !entry.tags.is_empty() {
                format!("Tags: {}", entry.tags.iter().take(10).cloned().collect::<Vec<_>>().join(", "))
            } else {
                "0xdf writeup / cheatsheet".to_string()
            };
            LiveSearchResult {
                title,
                url: entry.url.clone(),
                snippet,
                source: "0xdf".to_string(),
            }
        })
        .collect()
}

fn collapse_ws(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

async fn search_duckduckgo_html(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<LiveSearchResult>> {
    let mut url = Url::parse("https://html.duckduckgo.com/html/")?;
    url.query_pairs_mut().append_pair("q", query);

    let html = client
        .get(url)
        .header("Accept", "text/html,application/xhtml+xml")
        .timeout(Duration::from_secs(3))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;

    Ok(parse_duckduckgo_results(&html, limit))
}

fn parse_duckduckgo_results(html: &str, limit: usize) -> Vec<LiveSearchResult> {
    let doc = Html::parse_document(html);
    let Ok(result_sel) = Selector::parse(".result") else {
        return Vec::new();
    };
    let Ok(link_sel) = Selector::parse("a.result__a") else {
        return Vec::new();
    };
    let Ok(snippet_sel) = Selector::parse(".result__snippet") else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for node in doc.select(&result_sel) {
        if out.len() >= limit {
            break;
        }
        let Some(link) = node.select(&link_sel).next() else {
            continue;
        };
        let title = link
            .text()
            .collect::<Vec<_>>()
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let Some(raw_href) = link.value().attr("href") else {
            continue;
        };
        let Some(resolved_url) = unwrap_ddg_url(raw_href) else {
            continue;
        };

        let snippet = node
            .select(&snippet_sel)
            .next()
            .map(|el| {
                el.text()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();

        if !title.is_empty() {
            out.push(LiveSearchResult {
                title,
                url: resolved_url,
                snippet,
                source: "DuckDuckGo".to_string(),
            });
        }
    }
    out
}

fn unwrap_ddg_url(raw_href: &str) -> Option<String> {
    let full = if raw_href.starts_with("//") {
        format!("https:{raw_href}")
    } else if raw_href.starts_with('/') {
        format!("https://duckduckgo.com{raw_href}")
    } else {
        raw_href.to_string()
    };

    let parsed = Url::parse(&full).ok()?;
    for (k, v) in parsed.query_pairs() {
        if k == "uddg" && (v.starts_with("http://") || v.starts_with("https://")) {
            return Some(v.into_owned());
        }
    }

    if matches!(parsed.scheme(), "http" | "https") {
        Some(parsed.to_string())
    } else {
        None
    }
}

#[derive(Debug, Deserialize)]
struct GitHubRepoSearchResponse {
    #[serde(default)]
    items: Vec<GitHubRepoItem>,
}

#[derive(Debug, Deserialize)]
struct GitHubRepoItem {
    full_name: String,
    html_url: String,
    description: Option<String>,
    stargazers_count: Option<u64>,
}

async fn search_github_repos(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<LiveSearchResult>> {
    let mut url = Url::parse("https://api.github.com/search/repositories")?;
    url.query_pairs_mut()
        .append_pair("q", query)
        .append_pair("sort", "stars")
        .append_pair("per_page", &limit.to_string());

    let resp = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(4))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;

    let parsed: GitHubRepoSearchResponse = serde_json::from_str(&resp)?;
    let results = parsed
        .items
        .into_iter()
        .map(|item| {
            let stars = item.stargazers_count.unwrap_or(0);
            let desc = item
                .description
                .map(|d| truncate_chars(&collapse_ws(&d), 220))
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| "GitHub repository".to_string());
            LiveSearchResult {
                title: format!("{} (★ {})", item.full_name, stars),
                url: item.html_url,
                snippet: desc,
                source: "GitHub".to_string(),
            }
        })
        .collect();
    Ok(results)
}

#[derive(Debug, Deserialize)]
struct FortiSecRawReport {
    #[serde(default)]
    id: String,
    #[serde(default)]
    program: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    link: String,
    #[serde(default)]
    upvotes: u64,
    #[serde(default)]
    bounty: f64,
    #[serde(default)]
    vuln_type: String,
}

#[derive(Debug, Deserialize)]
struct FortiSecEnrichment {
    #[serde(default)]
    s: String,
    #[serde(default)]
    c: Vec<String>,
    #[serde(default)]
    d: String,
    #[serde(default)]
    r: String,
}

fn fortisec_cache_path() -> Option<std::path::PathBuf> {
    AppPaths::resolve()
        .ok()
        .map(|p| p.data_dir.join("cache").join("fortisec-h1.json"))
}

fn load_fortisec_disk_cache() -> Option<Vec<H1ReportEntry>> {
    let path = fortisec_cache_path()?;
    let meta = std::fs::metadata(&path).ok()?;
    let modified = meta.modified().ok()?;
    let age = std::time::SystemTime::now()
        .duration_since(modified)
        .ok()?;
    if age.as_secs() > FORTISEC_CACHE_TTL_SECS {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    let records: Vec<H1ReportRecord> = serde_json::from_slice(&bytes).ok()?;
    if records.is_empty() {
        return None;
    }
    Some(records.into_iter().map(H1ReportEntry::from).collect())
}

fn save_fortisec_disk_cache(records: &[H1ReportRecord]) {
    if let Some(path) = fortisec_cache_path() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_vec(records) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }
}

fn parse_fortisec_datasets(
    reports_json: &str,
    enrichment_json: Option<&str>,
    poc_json: Option<&str>,
) -> Vec<H1ReportRecord> {
    let Ok(raw_reports) = serde_json::from_str::<Vec<FortiSecRawReport>>(reports_json) else {
        return Vec::new();
    };
    let enrichment_map: HashMap<String, FortiSecEnrichment> = enrichment_json
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    let poc_map: HashMap<String, bool> = poc_json
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();

    raw_reports
        .into_iter()
        .filter_map(|r| {
            let title = collapse_ws(&r.title);
            let link = r.link.trim().to_string();
            if title.is_empty() || !(link.starts_with("http://") || link.starts_with("https://")) {
                return None;
            }
            let enrich = enrichment_map.get(&r.id);
            let severity = enrich
                .map(|e| e.s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            let cves = enrich.map(|e| e.c.clone()).unwrap_or_default();
            let disclosed_date = enrich.map(|e| e.d.trim().to_string()).unwrap_or_default();
            let researcher = enrich.map(|e| e.r.trim().to_string()).unwrap_or_default();
            let has_poc = poc_map.get(&r.id).copied().unwrap_or(false);

            Some(H1ReportRecord {
                id: r.id,
                program: collapse_ws(&r.program),
                title,
                link,
                upvotes: r.upvotes,
                bounty: r.bounty,
                vuln_type: collapse_ws(&r.vuln_type),
                severity,
                cves,
                disclosed_date,
                researcher,
                has_poc,
            })
        })
        .collect()
}

async fn load_fortisec_h1_index(client: &Client) -> Result<&'static Vec<H1ReportEntry>> {
    FORTISEC_H1_INDEX
        .get_or_try_init(|| async {
            // 1. Fast local disk cache hit (~15ms for all 15,316 reports)
            if let Ok(Some(cached)) = tokio::task::spawn_blocking(load_fortisec_disk_cache).await {
                return Ok(cached);
            }

            // 2. Parallel Brotli-compressed fetch from reports.fortisec.co.uk
            let (rep_res, enr_res, poc_res) = tokio::join!(
                async {
                    client
                        .get(FORTISEC_H1_REPORTS_URL)
                        .header("Accept", "application/json")
                        .timeout(Duration::from_secs(10))
                        .send()
                        .await?
                        .error_for_status()?
                        .text()
                        .await
                },
                async {
                    client
                        .get(FORTISEC_H1_ENRICHMENT_URL)
                        .header("Accept", "application/json")
                        .timeout(Duration::from_secs(10))
                        .send()
                        .await?
                        .error_for_status()?
                        .text()
                        .await
                },
                async {
                    client
                        .get(FORTISEC_H1_POC_URL)
                        .header("Accept", "application/json")
                        .timeout(Duration::from_secs(10))
                        .send()
                        .await?
                        .error_for_status()?
                        .text()
                        .await
                }
            );

            let reports_text = rep_res?;
            let enrichment_text = enr_res.ok();
            let poc_text = poc_res.ok();

            let records = tokio::task::spawn_blocking(move || {
                let recs = parse_fortisec_datasets(
                    &reports_text,
                    enrichment_text.as_deref(),
                    poc_text.as_deref(),
                );
                if !recs.is_empty() {
                    save_fortisec_disk_cache(&recs);
                }
                recs
            })
            .await
            .unwrap_or_default();

            Ok(records.into_iter().map(H1ReportEntry::from).collect())
        })
        .await
}

/// Search 15,000+ publicly disclosed HackerOne reports curated at `reports.fortisec.co.uk`
/// (cached locally for instant <3ms search, tagged `[h1]`).
async fn search_fortisec_h1(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<LiveSearchResult>> {
    let index = load_fortisec_h1_index(client).await?;
    Ok(rank_fortisec_h1_entries(index, query, limit))
}

fn format_bounty_usd(bounty: f64) -> Option<String> {
    if bounty < 1.0 {
        return None;
    }
    let rounded = bounty.round() as u64;
    let s = rounded.to_string();
    let mut out = String::with_capacity(s.len() + 4);
    out.push('$');
    for (i, ch) in s.chars().enumerate() {
        let rem = s.len() - i;
        if i > 0 && rem.is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    Some(out)
}

fn format_h1_result(entry: &H1ReportEntry) -> LiveSearchResult {
    let r = &entry.rec;
    let display_title = if r.program.is_empty()
        || entry.title_lower.starts_with(&entry.program_lower)
    {
        r.title.clone()
    } else {
        format!("{}: {}", r.program, r.title)
    };

    let mut meta: Vec<String> = Vec::with_capacity(7);
    if !r.severity.is_empty() && r.severity != "none" {
        meta.push(r.severity.to_ascii_uppercase());
    }
    if let Some(b) = format_bounty_usd(r.bounty) {
        meta.push(b);
    }
    if !r.vuln_type.is_empty() && !r.vuln_type.eq_ignore_ascii_case("unknown") {
        meta.push(r.vuln_type.clone());
    }
    if r.has_poc {
        meta.push("PoC".to_string());
    }
    if !r.cves.is_empty() {
        meta.push(r.cves.iter().take(2).cloned().collect::<Vec<_>>().join(", "));
    }
    if r.upvotes > 0 {
        meta.push(format!("{}↑", r.upvotes));
    }
    if !r.researcher.is_empty() {
        meta.push(format!("@{}", r.researcher));
    }
    if !r.disclosed_date.is_empty() {
        meta.push(r.disclosed_date.clone());
    }

    LiveSearchResult {
        title: display_title,
        url: r.link.clone(),
        snippet: meta.join(" · "),
        source: "h1".to_string(),
    }
}

fn rank_fortisec_h1_entries(
    entries: &[H1ReportEntry],
    query: &str,
    limit: usize,
) -> Vec<LiveSearchResult> {
    let trimmed = query.trim();
    let lower = trimmed.to_ascii_lowercase();

    // Parse optional smart filter modifiers (`critical`, `high`, `medium`, `low`, `poc`, `bounty`, `top`)
    let mut filter_severity: Option<&str> = None;
    let mut filter_poc = false;
    let mut sort_by_bounty = false;
    let mut tokens: Vec<String> = Vec::new();

    for raw_tok in lower.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_' && c != '@') {
        let tok = raw_tok.trim_start_matches('@');
        if tok.is_empty() {
            continue;
        }
        match tok {
            "top" | "popular" => {}
            "bounty" | "bounties" => sort_by_bounty = true,
            "poc" | "haspoc" => filter_poc = true,
            "critical" | "high" | "medium" | "low" => filter_severity = Some(tok),
            _ if tok.len() >= 2 => {
                // Expand common short security acronyms to match FortiSec vuln_type labels too
                tokens.push(tok.to_string());
            }
            _ => {}
        }
    }

    // Browse mode: bare `h1`, `h1 top`, `h1 critical`, `h1 poc`, `h1 bounty`
    if tokens.is_empty() {
        let mut filtered: Vec<&H1ReportEntry> = entries
            .iter()
            .filter(|e| {
                if let Some(sev) = filter_severity {
                    if e.rec.severity != sev {
                        return false;
                    }
                }
                !filter_poc || e.rec.has_poc
            })
            .collect();

        if sort_by_bounty {
            filtered.sort_by(|a, b| {
                b.rec
                    .bounty
                    .total_cmp(&a.rec.bounty)
                    .then_with(|| b.rec.upvotes.cmp(&a.rec.upvotes))
            });
        } else {
            filtered.sort_by(|a, b| {
                b.rec
                    .upvotes
                    .cmp(&a.rec.upvotes)
                    .then_with(|| b.rec.bounty.total_cmp(&a.rec.bounty))
            });
        }

        return filtered
            .into_iter()
            .take(limit)
            .map(format_h1_result)
            .collect();
    }

    // Synonym expansion for common short bug-bounty terms so `sqli`, `xss`, `rce`, `idor`, `ssrf`, `ato` hit full vuln types!
    let extra_phrases: Vec<&str> = tokens
        .iter()
        .filter_map(|t| match t.as_str() {
            "sqli" => Some("sql injection"),
            "xss" => Some("cross-site scripting"),
            "csrf" => Some("cross-site request forgery"),
            "ssrf" => Some("server-side request forgery"),
            "idor" | "bola" => Some("insecure direct object reference"),
            "rce" => Some("code injection"),
            "lfi" => Some("path traversal"),
            "xxe" => Some("xml external"),
            "ato" => Some("account takeover"),
            "privesc" => Some("privilege escalation"),
            "smuggling" => Some("request smuggling"),
            "desync" => Some("request smuggling"),
            "ssti" => Some("template injection"),
            "cors" => Some("cross-origin"),
            _ => None,
        })
        .collect();

    let mut scored_all: Vec<(f64, &H1ReportEntry)> = Vec::new();
    let mut scored_partial: Vec<(f64, &H1ReportEntry)> = Vec::new();

    for entry in entries {
        if let Some(sev) = filter_severity {
            if entry.rec.severity != sev {
                continue;
            }
        }
        if filter_poc && !entry.rec.has_poc {
            continue;
        }

        let mut score = 0.0f64;
        let mut matched_tokens = 0usize;

        // Exact phrase bonus
        if tokens.len() >= 2 {
            if entry.title_lower.contains(&lower) {
                score += 28.0;
            }
            if entry.vuln_lower.contains(&lower) {
                score += 24.0;
            }
        }

        for tok in &tokens {
            let mut hit = false;
            if entry.rec.id == *tok {
                score += 100.0;
                hit = true;
            }
            if entry.program_lower == *tok {
                score += 24.0;
                hit = true;
            } else if entry.program_lower.contains(tok) {
                score += 14.0;
                hit = true;
            }
            if entry.vuln_lower.contains(tok) {
                score += 20.0;
                hit = true;
            }
            if entry.title_lower.contains(tok) {
                score += 16.0;
                hit = true;
            }
            if !entry.cves_lower.is_empty() && entry.cves_lower.contains(tok) {
                score += 26.0;
                hit = true;
            }
            if !entry.researcher_lower.is_empty() && entry.researcher_lower == *tok {
                score += 22.0;
                hit = true;
            }
            if hit {
                matched_tokens += 1;
            }
        }

        for phrase in &extra_phrases {
            if entry.vuln_lower.contains(phrase) || entry.title_lower.contains(phrase) {
                score += 18.0;
                if matched_tokens == 0 {
                    matched_tokens = 1;
                }
            }
        }

        if matched_tokens == 0 {
            continue;
        }

        // Quality tie-breakers: upvotes + bounty + severity + PoC
        score += ((entry.rec.upvotes + 1) as f64).ln() * 2.2;
        if entry.rec.bounty >= 1.0 {
            score += (entry.rec.bounty + 1.0).ln() * if sort_by_bounty { 4.5 } else { 0.8 };
        }
        match entry.rec.severity.as_str() {
            "critical" => score += 3.5,
            "high" => score += 2.0,
            "medium" => score += 0.8,
            _ => {}
        }
        if entry.rec.has_poc {
            score += 1.5;
        }

        if matched_tokens == tokens.len() {
            scored_all.push((score, entry));
        } else {
            scored_partial.push((score, entry));
        }
    }

    let mut chosen = if !scored_all.is_empty() {
        scored_all
    } else {
        scored_partial
    };

    chosen.sort_by(|a, b| {
        if sort_by_bounty {
            b.1.rec
                .bounty
                .total_cmp(&a.1.rec.bounty)
                .then_with(|| b.0.total_cmp(&a.0))
        } else {
            b.0.total_cmp(&a.0)
                .then_with(|| b.1.rec.upvotes.cmp(&a.1.rec.upvotes))
        }
    });

    chosen
        .into_iter()
        .take(limit)
        .map(|(_, entry)| format_h1_result(entry))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwraps_duckduckgo_redirect_urls() {
        let raw = "//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fdocs&rut=abc";
        assert_eq!(
            unwrap_ddg_url(raw).as_deref(),
            Some("https://example.com/docs")
        );
    }

    #[test]
    fn parses_and_ranks_0xdf_posts_and_cheatsheets() {
        let html = r#"
        <ul class="post-list">
          <li class="post-list-li">
            <span class="post-meta">Dec 5, 2026</span>
            <h3 class="post-list-h3"><a class="post-link" href="/2026/12/05/htb-bedside.html">HTB: Bedside</a></h3>
            <div class="post-details visible">
              <span class="tag-list"><a href="/tags#hackthebox" class="post-tag">hackthebox</a> <a href="/tags#pytorch" class="post-tag">pytorch</a></span>
              <p>Exploits pdfminer.six deserialization and a PyTorch checkpoint.</p>
            </div>
          </li>
          <li class="post-list-li">
            <span class="post-meta">Nov 24, 2026</span>
            <h3 class="post-list-h3"><a class="post-link" href="/cheatsheets/ldap-enum">LDAP Enumeration Cheatsheet</a></h3>
            <div class="post-details visible">
              <span class="tag-list"><a href="/tags#ldap" class="post-tag">ldap</a> <a href="/tags#kerberoast" class="post-tag">kerberoast</a> <a href="/tags#adcs" class="post-tag">adcs</a></span>
              <p>Active Directory LDAP enumeration checklist with NetExec and bloodyAD.</p>
            </div>
          </li>
        </ul>
        "#;

        let entries = parse_0xdf_homepage(html);
        assert_eq!(entries.len(), 2);

        let ldap_hits = rank_0xdf_entries(&entries, "ldap kerberoast", 5);
        assert_eq!(ldap_hits.len(), 1);
        assert_eq!(ldap_hits[0].source, "0xdf");
        assert!(ldap_hits[0].url.ends_with("/cheatsheets/ldap-enum"));

        let bedside_hits = rank_0xdf_entries(&entries, "pytorch", 5);
        assert_eq!(bedside_hits.len(), 1);
        assert!(bedside_hits[0].title.contains("Bedside"));
    }

    #[test]
    fn parses_wikipedia_search_json() {
        let json = r#"{"query":{"search":[{"title":"Kerberos (protocol)","snippet":"<span class=\"searchmatch\">Kerberos</span> is a computer-network authentication protocol."}]}}"#;
        let hits = parse_wikipedia_json(json);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source, "Wikipedia");
        assert_eq!(hits[0].url, "https://en.wikipedia.org/wiki/Kerberos_(protocol)");
        assert!(hits[0].snippet.contains("Kerberos is a computer-network"));
    }

    #[test]
    fn parses_tavily_search_json() {
        let json = r#"{"query":"kerberoasting","results":[{"title":"Kerberoasting - HackTricks","url":"https://book.hacktricks.wiki/en/windows-hardening/active-directory-methodology/kerberoast.html","content":"Kerberoasting abuses TGS tickets encrypted with service account NTLM hashes.","score":0.95},{"title":"ADCS Thread","url":"https://x.com/researcher/status/12345","content":"New ESC15 technique details.","score":0.88},{"title":"Kerberos Guide","url":"https://example.org/kerberos","content":"General web reference.","score":0.80}]}"#;
        let hits = parse_tavily_json(json, "Tavily", 5);
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].source, "HackTricks");
        assert_eq!(hits[0].title, "Kerberoasting - HackTricks");
        assert!(hits[0].snippet.contains("TGS tickets"));
        assert_eq!(hits[1].source, "X");
        assert_eq!(hits[2].source, "Tavily");
    }

    #[test]
    fn parses_reddit_search_json() {
        let json = r#"{"data":{"children":[{"data":{"title":"Bypassing AMSI in 2026","permalink":"/r/netsec/comments/abc123/bypassing_amsi/","selftext":"Deep dive into CLR patching.","subreddit_name_prefixed":"r/netsec","score":312,"num_comments":45}}]}}"#;
        let hits = parse_reddit_json(json, 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source, "Reddit");
        assert_eq!(
            hits[0].url,
            "https://www.reddit.com/r/netsec/comments/abc123/bypassing_amsi/"
        );
        assert!(hits[0].snippet.contains("r/netsec"));
        assert!(hits[0].snippet.contains("312↑"));
    }

    #[test]
    fn parses_and_ranks_fortisec_h1_reports() {
        let reports = r#"[
            {"program":"PayPal","title":"Bypass enables stored XSS via desync","link":"https://hackerone.com/reports/510152","id":"510152","upvotes":2687,"bounty":20000.0,"vuln_type":"HTTP Request Smuggling"},
            {"program":"Shopify","title":"Account takeover via SSO","link":"https://hackerone.com/reports/791775","id":"791775","upvotes":1922,"bounty":0.0,"vuln_type":"Unknown"}
        ]"#;
        let enrichment = r#"{
            "510152":{"s":"high","c":[],"d":"2019-08-07","r":"albinowax"},
            "791775":{"s":"critical","c":["CVE-2020-0001"],"d":"2020-04-01","r":"ngalog"}
        }"#;
        let poc = r#"{"510152":false,"791775":true}"#;

        let recs = parse_fortisec_datasets(reports, Some(enrichment), Some(poc));
        assert_eq!(recs.len(), 2);
        let entries: Vec<H1ReportEntry> = recs.into_iter().map(H1ReportEntry::from).collect();

        let smuggling_hits = rank_fortisec_h1_entries(&entries, "smuggling paypal", 5);
        assert_eq!(smuggling_hits.len(), 1);
        assert_eq!(smuggling_hits[0].source, "h1");
        assert!(smuggling_hits[0].title.starts_with("PayPal:"));
        assert!(smuggling_hits[0].snippet.contains("HIGH"));
        assert!(smuggling_hits[0].snippet.contains("$20,000"));
        assert!(smuggling_hits[0].snippet.contains("@albinowax"));

        let crit_poc = rank_fortisec_h1_entries(&entries, "critical poc", 5);
        assert_eq!(crit_poc.len(), 1);
        assert_eq!(crit_poc[0].url, "https://hackerone.com/reports/791775");
        assert!(crit_poc[0].snippet.contains("CRITICAL"));
        assert!(crit_poc[0].snippet.contains("PoC"));
        assert!(crit_poc[0].snippet.contains("CVE-2020-0001"));
    }
}
