use crate::config::AppPaths;
use crate::core::models::{Document, IndexStats, LocalSourceSpec, RepoSpec};
use crate::core::normalizer::{is_supported_file, normalize_file};
use crate::error::Result;
use ignore::WalkBuilder;
use rayon::prelude::*;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{debug, warn};

const SCHEMA_SQL: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;

CREATE TABLE IF NOT EXISTS documents (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    filepath    TEXT NOT NULL UNIQUE,
    repo        TEXT NOT NULL,
    category    TEXT NOT NULL,
    title       TEXT NOT NULL,
    sha256      TEXT NOT NULL,
    normalized  TEXT NOT NULL,
    updated_at  INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_documents_repo ON documents(repo);
CREATE INDEX IF NOT EXISTS idx_documents_category ON documents(category);

CREATE VIRTUAL TABLE IF NOT EXISTS documents_fts USING fts5(
    title,
    repo,
    category,
    normalized,
    content='documents',
    content_rowid='id',
    tokenize='porter unicode61'
);

CREATE TRIGGER IF NOT EXISTS documents_ai AFTER INSERT ON documents BEGIN
    INSERT INTO documents_fts(rowid, title, repo, category, normalized)
    VALUES (new.id, new.title, new.repo, new.category, new.normalized);
END;

CREATE TRIGGER IF NOT EXISTS documents_ad AFTER DELETE ON documents BEGIN
    INSERT INTO documents_fts(documents_fts, rowid, title, repo, category, normalized)
    VALUES ('delete', old.id, old.title, old.repo, old.category, old.normalized);
END;

CREATE TRIGGER IF NOT EXISTS documents_au AFTER UPDATE ON documents BEGIN
    INSERT INTO documents_fts(documents_fts, rowid, title, repo, category, normalized)
    VALUES ('delete', old.id, old.title, old.repo, old.category, old.normalized);
    INSERT INTO documents_fts(rowid, title, repo, category, normalized)
    VALUES (new.id, new.title, new.repo, new.category, new.normalized);
END;

CREATE TABLE IF NOT EXISTS bundle_hashes (
    filepath TEXT PRIMARY KEY,
    sha256   TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS bookmarks (
    doc_id     INTEGER PRIMARY KEY REFERENCES documents(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL
);
"#;

/// Open or create the SQLite WAL + FTS5 index database.
pub fn open_db(db_path: &Path) -> Result<Connection> {
    if let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(db_path)?;
    conn.execute_batch(SCHEMA_SQL)?;
    Ok(conn)
}

#[derive(Debug, Clone)]
struct CandidateFile {
    path: PathBuf,
    filepath_key: String,
    repo: String,
    category: String,
    format: String,
}

#[derive(Debug)]
enum ProcessOutcome {
    Skipped,
    Indexed {
        filepath: String,
        repo: String,
        category: String,
        title: String,
        sha256: String,
        normalized: String,
    },
    Error(String),
}

/// Incrementally index all local repositories, configured local note folders, and crawled
/// Markdown notes using parallel SHA-256 diffing (Rayon) and a single transactional SQLite write.
pub fn reindex_all(
    paths: &AppPaths,
    repos: &[RepoSpec],
    local_sources: &[LocalSourceSpec],
) -> Result<IndexStats> {
    let mut conn = open_db(&paths.db_path)?;
    let existing = load_existing_hashes(&conn)?;

    let mut candidates = Vec::new();
    let repo_map: HashMap<&str, &RepoSpec> = repos.iter().map(|r| (r.name.as_str(), r)).collect();

    // 1. Collect files from synced Git repositories
    if paths.repos_dir.exists() {
        for entry in fs::read_dir(&paths.repos_dir)? {
            let entry = entry?;
            let repo_path = entry.path();
            if !repo_path.is_dir() {
                continue;
            }
            let Some(repo_name) = repo_path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let (category, format) = repo_map
                .get(repo_name)
                .map(|r| (r.category.clone(), r.format.clone()))
                .unwrap_or_else(|| ("general".to_string(), "auto".to_string()));

            collect_files_in_dir(
                &repo_path,
                repo_name,
                &category,
                &format,
                &mut candidates,
            );
        }
    }

    // 2. Collect files from crawled feeds & saved fetched notes
    if paths.crawled_dir.exists() {
        for entry in fs::read_dir(&paths.crawled_dir)? {
            let entry = entry?;
            let source_path = entry.path();
            if !source_path.is_dir() {
                continue;
            }
            let Some(source_name) = source_path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            collect_files_in_dir(
                &source_path,
                source_name,
                source_name,
                "markdown",
                &mut candidates,
            );
        }
    }

    // 3. Collect files from configured [[local]] notes directories
    for local in local_sources {
        let resolved = expand_tilde(&local.path);
        if !resolved.exists() || !resolved.is_dir() {
            debug!(name = %local.name, path = %resolved.display(), "Skipping missing local notes directory");
            continue;
        }
        collect_files_in_dir(
            &resolved,
            &local.name,
            &local.category,
            &local.format,
            &mut candidates,
        );
    }

    // Separate multi-document JSON bundles (e.g. ctfsearch-data/writeups.json, ~94 MB)
    // from normal single-document files so they stream directly into SQLite without hitting
    // the 4 MiB single-file cap or re-parsing on unchanged runs.
    let mut bundle_candidates = Vec::new();
    let mut file_candidates = Vec::with_capacity(candidates.len());
    for cand in candidates {
        let is_ctfsearch_json = cand.format.eq_ignore_ascii_case("ctfsearch")
            && cand
                .path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
        if is_ctfsearch_json {
            bundle_candidates.push(cand);
        } else {
            file_candidates.push(cand);
        }
    }

    let mut seen_paths: HashSet<String> =
        file_candidates.iter().map(|c| c.filepath_key.clone()).collect();
    let mut stats = IndexStats {
        scanned: file_candidates.len(),
        ..IndexStats::default()
    };

    // Parallel read + SHA-256 + deterministic normalization for regular files
    let outcomes: Vec<ProcessOutcome> = file_candidates
        .par_iter()
        .map(|cand| {
            let bytes = match fs::read(&cand.path) {
                Ok(b) => b,
                Err(err) => {
                    return ProcessOutcome::Error(format!(
                        "{}: {}",
                        cand.path.display(),
                        err
                    ))
                }
            };

            // Skip binary or unusually large files (> 4 MiB)
            if bytes.len() > 4 * 1024 * 1024 || bytes.contains(&0) {
                return ProcessOutcome::Skipped;
            }

            let digest = sha256_hex(&bytes);
            if existing.get(&cand.filepath_key).map(String::as_str) == Some(digest.as_str()) {
                return ProcessOutcome::Skipped;
            }

            let raw = String::from_utf8_lossy(&bytes);
            match normalize_file(&cand.path, &raw, &cand.format) {
                Ok(doc) => ProcessOutcome::Indexed {
                    filepath: cand.filepath_key.clone(),
                    repo: cand.repo.clone(),
                    category: doc.category_override.unwrap_or_else(|| cand.category.clone()),
                    title: doc.title,
                    sha256: digest,
                    normalized: doc.markdown,
                },
                Err(err) => ProcessOutcome::Error(format!("{}: {}", cand.path.display(), err)),
            }
        })
        .collect();

    // Process multi-document JSON bundles (e.g. ctfsearch-data/writeups.json)
    let existing_bundles = load_bundle_hashes(&conn)?;
    let mut bundle_upserts: Vec<(String, String, Vec<BundleRecord>)> = Vec::new();
    for bc in &bundle_candidates {
        let digest = match sha256_file_streaming(&bc.path) {
            Ok(d) => d,
            Err(err) => {
                warn!(path = %bc.path.display(), error = %err, "Failed to hash bundle file");
                stats.errors += 1;
                continue;
            }
        };

        let prefix = format!("{}#", bc.filepath_key);
        if existing_bundles.get(&bc.filepath_key).map(String::as_str) == Some(digest.as_str()) {
            // Unchanged 94MB bundle: preserve all existing expanded rows in O(N) without re-parsing!
            let mut preserved = 0usize;
            for old_key in existing.keys() {
                if old_key.starts_with(&prefix) {
                    seen_paths.insert(old_key.clone());
                    preserved += 1;
                }
            }
            stats.scanned += preserved;
            stats.skipped += preserved;
            continue;
        }

        match parse_ctfsearch_bundle(&bc.path, &bc.filepath_key, &bc.repo, &bc.category) {
            Ok(records) => {
                stats.scanned += records.len();
                for rec in &records {
                    seen_paths.insert(rec.filepath.clone());
                }
                bundle_upserts.push((bc.filepath_key.clone(), digest, records));
            }
            Err(err) => {
                warn!(path = %bc.path.display(), error = %err, "Failed to parse ctfsearch bundle");
                stats.errors += 1;
            }
        }
    }

    let now = unix_timestamp();
    let tx = conn.transaction()?;

    {
        let mut upsert_stmt = tx.prepare_cached(
            r#"
            INSERT INTO documents (filepath, repo, category, title, sha256, normalized, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            ON CONFLICT(filepath) DO UPDATE SET
                repo = excluded.repo,
                category = excluded.category,
                title = excluded.title,
                sha256 = excluded.sha256,
                normalized = excluded.normalized,
                updated_at = excluded.updated_at
            "#,
        )?;

        for outcome in outcomes {
            match outcome {
                ProcessOutcome::Skipped => stats.skipped += 1,
                ProcessOutcome::Indexed {
                    filepath,
                    repo,
                    category,
                    title,
                    sha256,
                    normalized,
                } => {
                    upsert_stmt.execute(params![
                        filepath, repo, category, title, sha256, normalized, now
                    ])?;
                    stats.indexed += 1;
                }
                ProcessOutcome::Error(msg) => {
                    warn!(error = %msg, "Skipped file during indexing");
                    stats.errors += 1;
                }
            }
        }

        let mut bundle_stmt = tx.prepare_cached(
            r#"
            INSERT INTO bundle_hashes (filepath, sha256)
            VALUES (?1, ?2)
            ON CONFLICT(filepath) DO UPDATE SET sha256 = excluded.sha256
            "#,
        )?;

        for (bundle_key, bundle_sha, records) in bundle_upserts {
            for rec in records {
                upsert_stmt.execute(params![
                    rec.filepath,
                    rec.repo,
                    rec.category,
                    rec.title,
                    rec.sha256,
                    rec.normalized,
                    now
                ])?;
                stats.indexed += 1;
            }
            bundle_stmt.execute(params![bundle_key, bundle_sha])?;
        }
    }

    // Delete stale entries whose files no longer exist on disk
    {
        let mut delete_stmt = tx.prepare_cached("DELETE FROM documents WHERE filepath = ?1")?;
        for old_path in existing.keys() {
            if !seen_paths.contains(old_path) {
                delete_stmt.execute(params![old_path])?;
                stats.deleted += 1;
            }
        }
    }

    tx.commit()?;
    debug!(?stats, "Completed incremental FTS5 reindex");
    Ok(stats)
}

/// Immediately index or update a single saved Markdown document in SQLite.
pub fn upsert_single_document(
    db_path: &Path,
    filepath: &Path,
    repo: &str,
    category: &str,
    title: &str,
    normalized: &str,
) -> Result<i64> {
    let conn = open_db(db_path)?;
    let filepath_str = filepath.to_string_lossy().to_string();
    let digest = sha256_hex(normalized.as_bytes());
    let now = unix_timestamp();

    conn.execute(
        r#"
        INSERT INTO documents (filepath, repo, category, title, sha256, normalized, updated_at)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
        ON CONFLICT(filepath) DO UPDATE SET
            repo = excluded.repo,
            category = excluded.category,
            title = excluded.title,
            sha256 = excluded.sha256,
            normalized = excluded.normalized,
            updated_at = excluded.updated_at
        "#,
        params![filepath_str, repo, category, title, digest, normalized, now],
    )?;

    let id: i64 = conn.query_row(
        "SELECT id FROM documents WHERE filepath = ?1",
        params![filepath_str],
        |row| row.get(0),
    )?;
    Ok(id)
}

/// Fetch a full document record by primary key ID.
pub fn get_document_by_id(conn: &Connection, id: i64) -> Result<Option<Document>> {
    let doc = conn
        .query_row(
            r#"
            SELECT id, filepath, repo, category, title, sha256, normalized, updated_at
            FROM documents
            WHERE id = ?1
            "#,
            params![id],
            |row| {
                Ok(Document {
                    id: row.get(0)?,
                    filepath: row.get(1)?,
                    repo: row.get(2)?,
                    category: row.get(3)?,
                    title: row.get(4)?,
                    sha256: row.get(5)?,
                    normalized: row.get(6)?,
                    updated_at: row.get(7)?,
                })
            },
        )
        .optional()?;
    Ok(doc)
}

/// Look up an indexed document by exact filepath or repo-relative suffix (for clickable Markdown links).
pub fn find_document_by_path(
    conn: &Connection,
    repo: &str,
    exact_candidates: &[String],
    suffix_candidates: &[String],
) -> Result<Option<Document>> {
    for path in exact_candidates {
        let doc = conn
            .query_row(
                r#"
                SELECT id, filepath, repo, category, title, sha256, normalized, updated_at
                FROM documents
                WHERE filepath = ?1
                LIMIT 1
                "#,
                params![path],
                |row| {
                    Ok(Document {
                        id: row.get(0)?,
                        filepath: row.get(1)?,
                        repo: row.get(2)?,
                        category: row.get(3)?,
                        title: row.get(4)?,
                        sha256: row.get(5)?,
                        normalized: row.get(6)?,
                        updated_at: row.get(7)?,
                    })
                },
            )
            .optional()?;
        if doc.is_some() {
            return Ok(doc);
        }
    }

    for suffix in suffix_candidates {
        let like_pat = format!("%/{suffix}");
        let doc = conn
            .query_row(
                r#"
                SELECT id, filepath, repo, category, title, sha256, normalized, updated_at
                FROM documents
                WHERE repo = ?1 AND lower(filepath) LIKE lower(?2)
                ORDER BY length(filepath) ASC
                LIMIT 1
                "#,
                params![repo, like_pat],
                |row| {
                    Ok(Document {
                        id: row.get(0)?,
                        filepath: row.get(1)?,
                        repo: row.get(2)?,
                        category: row.get(3)?,
                        title: row.get(4)?,
                        sha256: row.get(5)?,
                        normalized: row.get(6)?,
                        updated_at: row.get(7)?,
                    })
                },
            )
            .optional()?;
        if doc.is_some() {
            return Ok(doc);
        }
    }

    Ok(None)
}

/// Return distinct categories with document counts.
pub fn list_categories(conn: &Connection) -> Result<Vec<(String, usize)>> {
    let mut stmt = conn.prepare(
        "SELECT category, COUNT(*) FROM documents GROUP BY category ORDER BY COUNT(*) DESC, category ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        let cat: String = row.get(0)?;
        let count: i64 = row.get(1)?;
        Ok((cat, count.max(0) as usize))
    })?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Return total count of indexed documents.
pub fn count_documents(conn: &Connection) -> Result<usize> {
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM documents", [], |r| r.get(0))?;
    Ok(count.max(0) as usize)
}

/// Toggle a document bookmark and return `true` if now bookmarked, `false` if removed.
pub fn toggle_bookmark(conn: &Connection, doc_id: i64) -> Result<bool> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT doc_id FROM bookmarks WHERE doc_id = ?1",
            params![doc_id],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_some() {
        conn.execute("DELETE FROM bookmarks WHERE doc_id = ?1", params![doc_id])?;
        Ok(false)
    } else {
        conn.execute(
            "INSERT OR IGNORE INTO bookmarks (doc_id, created_at) VALUES (?1, ?2)",
            params![doc_id, unix_timestamp()],
        )?;
        Ok(true)
    }
}

/// List all bookmarked documents ordered by most recently bookmarked.
pub fn list_bookmarks(conn: &Connection) -> Result<Vec<crate::core::models::SearchHit>> {
    let mut stmt = conn.prepare(
        r#"
        SELECT d.id, d.filepath, d.repo, d.category, d.title, substr(d.normalized, 1, 140), length(d.normalized)
        FROM bookmarks b
        JOIN documents d ON d.id = b.doc_id
        ORDER BY b.created_at DESC
        "#,
    )?;
    let rows = stmt.query_map([], |row| {
        let raw_snip: String = row.get(5)?;
        Ok(crate::core::models::SearchHit {
            id: row.get(0)?,
            filepath: row.get(1)?,
            repo: row.get(2)?,
            category: row.get(3)?,
            title: row.get(4)?,
            snippet: raw_snip.replace(['\r', '\n'], " "),
            score: 0.0,
            doc_len: row.get::<_, i64>(6).unwrap_or(0).max(0) as usize,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

/// Optimize the FTS5 inverted index and reclaim unused SQLite pages via `VACUUM`.
pub fn optimize_database(db_path: &Path) -> Result<()> {
    let conn = open_db(db_path)?;
    conn.execute_batch(
        "INSERT INTO documents_fts(documents_fts) VALUES('optimize'); VACUUM;",
    )?;
    Ok(())
}

fn collect_files_in_dir(
    root: &Path,
    repo: &str,
    category: &str,
    format: &str,
    out: &mut Vec<CandidateFile>,
) {
    let walker = WalkBuilder::new(root)
        .hidden(true)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .filter_entry(|entry| {
            let name = entry.file_name().to_str().unwrap_or("");
            !matches!(name, ".git" | "node_modules" | "target" | ".github")
        })
        .build();

    for entry in walker.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if !is_supported_file(path, format) {
            continue;
        }
        out.push(CandidateFile {
            path: path.to_path_buf(),
            filepath_key: path.to_string_lossy().to_string(),
            repo: repo.to_string(),
            category: category.to_string(),
            format: format.to_string(),
        });
    }
}

fn load_existing_hashes(conn: &Connection) -> Result<HashMap<String, String>> {
    let mut stmt = conn.prepare("SELECT filepath, sha256 FROM documents")?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;

    let mut map = HashMap::new();
    for row in rows {
        let (path, hash) = row?;
        map.insert(path, hash);
    }
    Ok(map)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn sha256_file_streaming(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn load_bundle_hashes(conn: &Connection) -> Result<HashMap<String, String>> {
    let mut stmt = conn.prepare("SELECT filepath, sha256 FROM bundle_hashes")?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut map = HashMap::new();
    for row in rows {
        let (k, v) = row?;
        map.insert(k, v);
    }
    Ok(map)
}

#[derive(Debug, Deserialize)]
struct CtfSearchWriteup {
    #[serde(default)]
    event: String,
    #[serde(default)]
    task: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    categories: Vec<String>,
    #[serde(default)]
    summary: String,
}

struct BundleRecord {
    filepath: String,
    repo: String,
    category: String,
    title: String,
    sha256: String,
    normalized: String,
}

fn parse_ctfsearch_bundle(
    path: &Path,
    filepath_key: &str,
    repo: &str,
    default_category: &str,
) -> Result<Vec<BundleRecord>> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let entries: Vec<CtfSearchWriteup> = serde_json::from_reader(reader)?;

    let mut records = Vec::with_capacity(entries.len());
    for (idx, item) in entries.into_iter().enumerate() {
        let content_trimmed = item.content.trim();
        let summary_trimmed = item.summary.trim();

        // Skip link-only stubs with no actual writeup details or summary
        if summary_trimmed.is_empty() && content_trimmed.len() < 180 {
            continue;
        }

        let task = item.task.trim();
        let event = item.event.trim();
        let title = match (task.is_empty(), event.is_empty()) {
            (false, false) => format!("{task} — {event}"),
            (false, true) => task.to_string(),
            (true, false) => event.to_string(),
            (true, true) => format!("CTF Writeup #{}", idx + 1),
        };

        let year = extract_ctf_year(event).or_else(|| extract_ctf_year(&item.url));
        let types_md = if item.categories.is_empty() {
            "`ctf`".to_string()
        } else {
            item.categories
                .iter()
                .map(|c| format!("`{}`", c.trim().to_ascii_lowercase()))
                .collect::<Vec<_>>()
                .join(" ")
        };

        let mut md = format!("# {title}\n\n");
        let mut meta_parts = Vec::new();
        if !event.is_empty() {
            meta_parts.push(format!("**Event:** {event}"));
        }
        if let Some(y) = year {
            meta_parts.push(format!("**Year:** {y}"));
        }
        meta_parts.push(format!("**Type:** {types_md}"));
        md.push_str(&meta_parts.join(" │ "));
        md.push_str("\n\n");

        if !item.url.trim().is_empty() {
            md.push_str(&format!(
                "**Reference:** [Read original CTF writeup]({})\n\n",
                item.url.trim()
            ));
        }
        if !summary_trimmed.is_empty() {
            md.push_str("## Summary\n\n");
            md.push_str(summary_trimmed);
            md.push_str("\n\n");
        }
        if !content_trimmed.is_empty() {
            md.push_str("## Writeup\n\n");
            // Cap ultra-long hex dumps/logs per writeup at 24 KiB to keep FTS5 crisp and fast
            if content_trimmed.len() > 24 * 1024 {
                let cut: String = content_trimmed.chars().take(20_000).collect();
                md.push_str(&cut);
                md.push_str("\n\n*(Truncated — click Reference above for full writeup)*\n");
            } else {
                md.push_str(content_trimmed);
                md.push('\n');
            }
        }

        let sha = sha256_hex(md.as_bytes());
        records.push(BundleRecord {
            filepath: format!("{filepath_key}#{idx}"),
            repo: repo.to_string(),
            category: default_category.to_string(),
            title,
            sha256: sha,
            normalized: md,
        });
    }

    Ok(records)
}

fn extract_ctf_year(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    if bytes.len() < 4 {
        return None;
    }
    for i in 0..=bytes.len() - 4 {
        let slice = &bytes[i..i + 4];
        if slice[0] == b'2'
            && slice[1] == b'0'
            && slice[2].is_ascii_digit()
            && slice[3].is_ascii_digit()
        {
            let before_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
            let after_ok = i + 4 == bytes.len() || !bytes[i + 4].is_ascii_digit();
            if before_ok && after_ok {
                if let Ok(s) = std::str::from_utf8(slice) {
                    if ("2013"..="2029").contains(&s) {
                        return Some(s);
                    }
                }
            }
        }
    }
    None
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    } else if raw == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
    }
    PathBuf::from(raw)
}

fn unix_timestamp() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::search::search_documents;
    use tempfile::TempDir;

    #[test]
    fn indexes_diffs_and_searches_documents() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_bases(tmp.path().join("cfg"), tmp.path().join("data"));
        paths.ensure_initialized().expect("init");

        let repo_dir = paths.repos_dir.join("demo-docs");
        fs::create_dir_all(&repo_dir).expect("mkdir");
        fs::write(
            repo_dir.join("tar.md"),
            "# Tar Archive\n\nCompress files:\n```bash\ntar -czf out.tar.gz ./src\n```\n",
        )
        .expect("write");

        let specs = vec![RepoSpec {
            name: "demo-docs".to_string(),
            url: "https://example.com/demo.git".to_string(),
            category: "cli".to_string(),
            format: "markdown".to_string(),
            sparse_paths: None,
        }];

        let local_dir = tmp.path().join("my-ctf-notes");
        fs::create_dir_all(&local_dir).expect("mkdir local");
        fs::write(
            local_dir.join("kerberoast.md"),
            "# Kerberoasting Notes\n\n```bash\nimpacket-GetUserSPNs domain/user:pass -request\n```\n",
        )
        .expect("write local");

        let local_specs = vec![LocalSourceSpec {
            name: "my-ctf".to_string(),
            path: local_dir.to_string_lossy().to_string(),
            category: "ctf".to_string(),
            format: "markdown".to_string(),
        }];

        let stats1 = reindex_all(&paths, &specs, &local_specs).expect("first index");
        assert_eq!(stats1.indexed, 2);
        assert_eq!(stats1.skipped, 0);

        // Second run with unchanged files must skip via SHA-256 diff
        let stats2 = reindex_all(&paths, &specs, &local_specs).expect("second index");
        assert_eq!(stats2.indexed, 0);
        assert_eq!(stats2.skipped, 2);

        let conn = open_db(&paths.db_path).expect("open db");
        let hits = search_documents(&conn, "tar compress", None, 10).expect("search");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Tar Archive");

        let ctf_hits = search_documents(&conn, "kerberoast", Some("ctf"), 10).expect("search ctf");
        assert_eq!(ctf_hits.len(), 1);
        assert_eq!(ctf_hits[0].repo, "my-ctf");

        let doc = get_document_by_id(&conn, hits[0].id)
            .expect("get doc")
            .expect("some doc");
        assert!(doc.normalized.contains("tar -czf out.tar.gz"));
    }

    #[test]
    fn indexes_and_caches_ctfsearch_json_bundle() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_bases(tmp.path().join("cfg"), tmp.path().join("data"));
        paths.ensure_initialized().expect("init");

        let repo_dir = paths.repos_dir.join("ctfsearch");
        fs::create_dir_all(&repo_dir).expect("mkdir");
        fs::write(
            repo_dir.join("writeups.json"),
            r#"[
              {"url":"https://ctftime.org/writeup/1","content":"short","event":"Skip 2020","task":"stub","categories":[],"summary":""},
              {"url":"https://ctftime.org/writeup/2","content":"Detailed heap tcache poisoning exploit steps here.","event":"DEFCON 2024","task":"heap-note","categories":["pwn"],"summary":"Exploits glibc tcache poisoning for arbitrary write."}
            ]"#,
        )
        .expect("write json");

        let specs = vec![RepoSpec {
            name: "ctfsearch".to_string(),
            url: "https://github.com/KevinL10/ctfsearch-data.git".to_string(),
            category: "ctf-writeups".to_string(),
            format: "ctfsearch".to_string(),
            sparse_paths: None,
        }];

        let stats1 = reindex_all(&paths, &specs, &[]).expect("first bundle index");
        assert_eq!(stats1.indexed, 1); // skipped stub, indexed real writeup

        // Second run must skip parsing the bundle completely via bundle_hashes
        let stats2 = reindex_all(&paths, &specs, &[]).expect("second bundle index");
        assert_eq!(stats2.indexed, 0);
        assert_eq!(stats2.skipped, 1);

        let conn = open_db(&paths.db_path).expect("open db");
        let hits = search_documents(&conn, "year:2024 type:pwn tcache", None, 10).expect("search");
        assert_eq!(hits.len(), 1);
        assert!(hits[0].title.contains("heap-note"));

        // Verify bookmark toggle + list
        let added = toggle_bookmark(&conn, hits[0].id).expect("bookmark add");
        assert!(added);
        assert_eq!(list_bookmarks(&conn).expect("list bookmarks").len(), 1);
        let removed = toggle_bookmark(&conn, hits[0].id).expect("bookmark rm");
        assert!(!removed);
        assert!(list_bookmarks(&conn).expect("list empty").is_empty());
    }
}
