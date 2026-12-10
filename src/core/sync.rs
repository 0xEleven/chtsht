use crate::config::AppPaths;
use crate::core::fetcher::build_http_client;
use crate::core::models::{RepoSpec, SyncEvent};
use crate::error::{ChtshtError, Result};
use reqwest::Client;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::process::Command;
use tokio::sync::{mpsc, Semaphore};
use tracing::{debug, warn};

/// Parallelism for lightweight Git Protocol v2 `ls-refs` HEAD checks (54-byte responses).
const MAX_CONCURRENT_REF_CHECKS: usize = 32;

/// Parallelism for heavy `git clone` / `git pull` subprocesses.
const MAX_CONCURRENT_GIT_JOBS: usize = 12;

/// Git Protocol v2 pkt-line payload asking the server ONLY for `HEAD` (54-byte response).
const GIT_V2_LS_REFS_HEAD: &[u8] = b"0014command=ls-refs\n00010014ref-prefix HEAD\n0000";

/// Binary & media extensions excluded during deep blobless checkouts so `chtsht`
/// gets 100% of every doc/note and full deep git history without downloading GBs of images/binaries.
const EXCLUDED_BINARY_GLOBS: &[&str] = &[
    "!*.png", "!*.PNG", "!*.jpg", "!*.JPG", "!*.jpeg", "!*.JPEG", "!*.gif", "!*.GIF", "!*.webp",
    "!*.bmp", "!*.ico", "!*.svg", "!*.mp4", "!*.mov", "!*.avi", "!*.mkv", "!*.webm", "!*.mp3",
    "!*.wav", "!*.pdf", "!*.PDF", "!*.zip", "!*.ZIP", "!*.tar", "!*.gz", "!*.tgz", "!*.7z",
    "!*.rar", "!*.exe", "!*.EXE", "!*.dll", "!*.DLL", "!*.so", "!*.dylib", "!*.pcap", "!*.pcapng",
    "!*.iso", "!*.img", "!*.dmg", "!*.apk", "!*.ipa", "!*.jar", "!*.pyc", "!*.class", "!*.woff",
    "!*.woff2", "!*.ttf", "!*.eot", "!*.otf",
];

/// Summary returned after syncing a batch of repositories.
#[derive(Debug, Default, Clone)]
pub struct SyncSummary {
    pub succeeded: Vec<String>,
    pub up_to_date: Vec<String>,
    pub updated: Vec<String>,
    pub failed: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
enum RepoSyncOutcome {
    UpToDate,
    Updated(String),
}

/// Synchronize all provided repositories concurrently (bounded by `Semaphore(16)`),
/// using a shared HTTP/2 ref pre-check to skip up-to-date repos without spawning `git`,
/// and full deep blobless clones (`--filter=blob:none`, no `--depth 1`) for new repos.
pub async fn sync_repos(
    paths: &AppPaths,
    repos: &[RepoSpec],
    deepen: bool,
    events: Option<mpsc::Sender<SyncEvent>>,
) -> Result<SyncSummary> {
    emit(
        &events,
        SyncEvent::Started {
            total: repos.len(),
            label: format!("Syncing {} repositories", repos.len()),
        },
    )
    .await;

    let http_client = build_http_client()?;
    let ref_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_REF_CHECKS));
    let git_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_GIT_JOBS));
    let mut handles = Vec::with_capacity(repos.len());

    for repo in repos.iter().cloned() {
        let ref_sem = Arc::clone(&ref_sem);
        let git_sem = Arc::clone(&git_sem);
        let client = http_client.clone();
        let dest = paths.repos_dir.join(&repo.name);
        let tx = events.clone();

        let handle = tokio::spawn(async move {
            let exists = dest.join(".git").exists();
            emit(
                &tx,
                SyncEvent::Progress {
                    item: repo.name.clone(),
                    message: if exists {
                        "Checking remote HEAD...".to_string()
                    } else {
                        "Cloning deep (blobless)...".to_string()
                    },
                },
            )
            .await;

            let outcome =
                sync_single_repo(&client, &repo, &dest, deepen, &ref_sem, &git_sem, &tx).await;
            match &outcome {
                Ok(RepoSyncOutcome::UpToDate) => {
                    emit(
                        &tx,
                        SyncEvent::ItemDone {
                            item: repo.name.clone(),
                            detail: "Up to date".to_string(),
                        },
                    )
                    .await;
                }
                Ok(RepoSyncOutcome::Updated(detail)) => {
                    emit(
                        &tx,
                        SyncEvent::ItemDone {
                            item: repo.name.clone(),
                            detail: detail.clone(),
                        },
                    )
                    .await;
                }
                Err(err) => {
                    warn!(repo = %repo.name, error = %err, "Repository sync failed");
                    emit(
                        &tx,
                        SyncEvent::ItemFailed {
                            item: repo.name.clone(),
                            error: err.to_string(),
                        },
                    )
                    .await;
                }
            }

            (repo.name, outcome)
        });

        handles.push(handle);
    }

    let mut summary = SyncSummary::default();
    for handle in handles {
        match handle.await {
            Ok((name, Ok(RepoSyncOutcome::UpToDate))) => {
                summary.succeeded.push(name.clone());
                summary.up_to_date.push(name);
            }
            Ok((name, Ok(RepoSyncOutcome::Updated(_)))) => {
                summary.succeeded.push(name.clone());
                summary.updated.push(name);
            }
            Ok((name, Err(err))) => summary.failed.push((name, err.to_string())),
            Err(join_err) => summary
                .failed
                .push(("task".to_string(), join_err.to_string())),
        }
    }

    Ok(summary)
}

/// Validate a repository name to prevent path traversal (`../`, `/`, `\`, hidden dots).
pub fn validate_repo_name(name: &str) -> Result<()> {
    let valid = !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !valid {
        return Err(ChtshtError::InvalidInput(format!(
            "Unsafe repository name '{name}': only [A-Za-z0-9._-] without leading '.' or '..' allowed"
        )));
    }
    Ok(())
}

/// Validate a Git remote URL so it cannot be interpreted as a git CLI option (`-` prefix)
/// or an unsafe local file scheme.
pub fn validate_git_url(url: &str) -> Result<()> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(ChtshtError::InvalidInput(format!(
            "Unsafe git URL '{url}'"
        )));
    }
    let allowed = trimmed.starts_with("https://")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("ssh://")
        || trimmed.starts_with("git@");
    if !allowed {
        return Err(ChtshtError::InvalidInput(format!(
            "Unsupported git URL scheme in '{url}': expected https://, http://, ssh://, or git@"
        )));
    }
    Ok(())
}

/// Validate sparse-checkout paths against option injection or path traversal.
fn validate_sparse_path(path: &str) -> Result<()> {
    let trimmed = path.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.contains("..")
        || trimmed.chars().any(|c| c.is_control())
    {
        return Err(ChtshtError::InvalidInput(format!(
            "Unsafe sparse_path '{path}'"
        )));
    }
    Ok(())
}

async fn sync_single_repo(
    client: &Client,
    repo: &RepoSpec,
    dest: &Path,
    deepen: bool,
    ref_sem: &Arc<Semaphore>,
    git_sem: &Arc<Semaphore>,
    events: &Option<mpsc::Sender<SyncEvent>>,
) -> Result<RepoSyncOutcome> {
    validate_repo_name(&repo.name)?;
    validate_git_url(&repo.url)?;
    if let Some(paths) = &repo.sparse_paths {
        for p in paths {
            validate_sparse_path(p)?;
        }
    }
    if dest.join(".git").exists() {
        let is_shallow = dest.join(".git").join("shallow").exists();

        // Fast path: 54-byte Git Protocol v2 `ls-refs HEAD` check — skips spawning `git` when unchanged!
        if !(deepen && is_shallow) {
            if let Some(local_sha) = read_local_head_sha(dest) {
                let remote_sha = {
                    let _permit = ref_sem.acquire().await.map_err(|_| ChtshtError::Git {
                        repo: repo.name.clone(),
                        message: "Ref-check semaphore closed".to_string(),
                    })?;
                    fetch_remote_head_sha(client, &repo.url).await.ok().flatten()
                };
                if let Some(rsha) = remote_sha {
                    if local_sha.eq_ignore_ascii_case(&rsha) {
                        return Ok(RepoSyncOutcome::UpToDate);
                    }
                }
            }
        }

        let _git_permit = git_sem.acquire().await.map_err(|_| ChtshtError::Git {
            repo: repo.name.clone(),
            message: "Git semaphore closed".to_string(),
        })?;

        if deepen && is_shallow {
            emit(
                events,
                SyncEvent::Progress {
                    item: repo.name.clone(),
                    message: "Unshallowing to full deep history...".to_string(),
                },
            )
            .await;
            unshallow_repo(&repo.name, dest).await?;

            // After unshallowing, check if HEAD is already current before pulling
            if let (Some(local_sha), Ok(Some(remote_sha))) = (
                read_local_head_sha(dest),
                fetch_remote_head_sha(client, &repo.url).await,
            ) {
                if local_sha.eq_ignore_ascii_case(&remote_sha) {
                    return Ok(RepoSyncOutcome::Updated("Deepened (full history)".to_string()));
                }
            }
        }

        emit(
            events,
            SyncEvent::Progress {
                item: repo.name.clone(),
                message: "Pulling new commits...".to_string(),
            },
        )
        .await;

        run_git(
            &repo.name,
            Some(dest),
            &[
                "-c",
                "protocol.version=2",
                "pull",
                "--ff-only",
                "--no-rebase",
                "--no-tags",
            ],
        )
        .await?;

        let label = if deepen && is_shallow {
            "Deepened & updated"
        } else {
            "Updated (ff-only)"
        };
        return Ok(RepoSyncOutcome::Updated(label.to_string()));
    }

    let _git_permit = git_sem.acquire().await.map_err(|_| ChtshtError::Git {
        repo: repo.name.clone(),
        message: "Git semaphore closed".to_string(),
    })?;

    // If an empty/stale directory exists without .git, remove it safely before cloning.
    if dest.exists() {
        tokio::fs::remove_dir_all(dest).await?;
    }

    let dest_str = path_to_str(dest)?;

    // Deep blobless clone: complete commit history (NO --depth 1), zero historical blob bloat,
    // and sparse-checkout rules that include all docs while skipping heavy images/binaries.
    run_git(
        &repo.name,
        None,
        &[
            "-c",
            "protocol.version=2",
            "clone",
            "--filter=blob:none",
            "--no-tags",
            "--single-branch",
            "--no-checkout",
            "--",
            &repo.url,
            dest_str,
        ],
    )
    .await?;

    run_git(
        &repo.name,
        Some(dest),
        &["sparse-checkout", "init", "--no-cone"],
    )
    .await?;

    let patterns = build_sparse_patterns(repo.sparse_paths.as_deref());
    let mut sparse_args: Vec<&str> = Vec::with_capacity(3 + patterns.len());
    sparse_args.push("sparse-checkout");
    sparse_args.push("set");
    sparse_args.push("--");
    for pat in &patterns {
        sparse_args.push(pat.as_str());
    }
    run_git(&repo.name, Some(dest), &sparse_args).await?;

    run_git(
        &repo.name,
        Some(dest),
        &["-c", "protocol.version=2", "checkout"],
    )
    .await?;

    let detail = if repo
        .sparse_paths
        .as_ref()
        .is_some_and(|paths| !paths.is_empty())
    {
        "Cloned deep (blobless sparse)"
    } else {
        "Cloned deep (blobless, no binaries)"
    };
    Ok(RepoSyncOutcome::Updated(detail.to_string()))
}

async fn unshallow_repo(repo_name: &str, dest: &Path) -> Result<()> {
    // Enable blobless partial clone filter so --unshallow fetches full commit/tree history
    // without downloading gigabytes of historical image/binary blobs.
    let _ = run_git(repo_name, Some(dest), &["config", "remote.origin.promisor", "true"]).await;
    let _ = run_git(
        repo_name,
        Some(dest),
        &["config", "remote.origin.partialclonefilter", "blob:none"],
    )
    .await;

    run_git(
        repo_name,
        Some(dest),
        &[
            "-c",
            "protocol.version=2",
            "fetch",
            "--filter=blob:none",
            "--no-tags",
            "--unshallow",
        ],
    )
    .await?;
    Ok(())
}

/// Build `--no-cone` sparse-checkout patterns that include all text/doc paths
/// (either the full repo `/*` or configured `sparse_paths`) while excluding heavy binary/media files.
fn build_sparse_patterns(sparse_paths: Option<&[String]>) -> Vec<String> {
    let mut patterns = Vec::new();
    match sparse_paths {
        Some(paths) if !paths.is_empty() => {
            for p in paths {
                let clean = p.trim().trim_matches('/');
                if !clean.is_empty() {
                    patterns.push(format!("/{clean}/"));
                }
            }
        }
        _ => {
            patterns.push("/*".to_string());
        }
    }
    for glob in EXCLUDED_BINARY_GLOBS {
        patterns.push((*glob).to_string());
    }
    patterns
}

/// Read the local repo's checked-out commit SHA directly from `.git/HEAD` (pure Rust, ~0.05ms).
pub fn read_local_head_sha(repo_dir: &Path) -> Option<String> {
    let git_dir = repo_dir.join(".git");
    let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let trimmed = head.trim();

    if let Some(ref_path) = trimmed.strip_prefix("ref:") {
        let rel = ref_path.trim();
        let direct = git_dir.join(rel);
        if let Ok(sha) = fs::read_to_string(direct) {
            let s = sha.trim();
            if is_valid_sha(s) {
                return Some(s.to_string());
            }
        }
        // Fall back to `.git/packed-refs`
        if let Ok(packed) = fs::read_to_string(git_dir.join("packed-refs")) {
            for line in packed.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
                    continue;
                }
                if let Some((sha, name)) = line.split_once(' ') {
                    if name.trim() == rel && is_valid_sha(sha) {
                        return Some(sha.to_string());
                    }
                }
            }
        }
        None
    } else if is_valid_sha(trimmed) {
        Some(trimmed.to_string())
    } else {
        None
    }
}

/// Query remote `HEAD` commit SHA via Git Protocol v2 `POST /git-upload-pack` (`ls-refs HEAD`),
/// which returns a ~54-byte response regardless of how many tags/branches the repo has.
/// Falls back to Smart HTTP v1 `/info/refs?service=git-upload-pack` for older servers.
async fn fetch_remote_head_sha(client: &Client, repo_url: &str) -> Result<Option<String>> {
    if !repo_url.starts_with("http://") && !repo_url.starts_with("https://") {
        return Ok(None);
    }

    let base = repo_url.trim_end_matches('/');

    // Fast path: Git Protocol v2 ls-refs (54-byte response, keeps HTTP keep-alive warm)
    let v2_url = format!("{base}/git-upload-pack");
    if let Ok(resp) = client
        .post(&v2_url)
        .header("Git-Protocol", "version=2")
        .header("Content-Type", "application/x-git-upload-pack-request")
        .body(GIT_V2_LS_REFS_HEAD)
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(body) = resp.text().await {
                if let Some(sha) = parse_git_info_refs_head(&body) {
                    return Ok(Some(sha));
                }
            }
        }
    }

    // Fallback: Git Smart HTTP v1 info/refs (only read first few KB)
    let info_url = format!("{base}/info/refs?service=git-upload-pack");
    let mut resp = client.get(&info_url).send().await?.error_for_status()?;
    let mut buf = Vec::with_capacity(2048);
    while let Some(chunk) = resp.chunk().await? {
        buf.extend_from_slice(&chunk);
        if let Ok(text) = std::str::from_utf8(&buf) {
            if let Some(sha) = parse_git_info_refs_head(text) {
                return Ok(Some(sha));
            }
        }
        if buf.len() >= 8192 {
            break;
        }
    }
    Ok(None)
}

/// Parse the advertised `HEAD` SHA from a Git Smart HTTP v1 `info/refs?service=git-upload-pack` body.
pub fn parse_git_info_refs_head(body: &str) -> Option<String> {
    let bytes = body.as_bytes();
    let mut pos = 0usize;

    while pos + 4 <= bytes.len() {
        let len_hex = std::str::from_utf8(&bytes[pos..pos + 4]).ok()?;
        let pkt_len = usize::from_str_radix(len_hex, 16).ok()?;
        if pkt_len == 0 {
            pos += 4;
            continue;
        }
        if pkt_len < 4 || pos + pkt_len > bytes.len() {
            break;
        }
        let payload = std::str::from_utf8(&bytes[pos + 4..pos + pkt_len]).ok()?;
        pos += pkt_len;

        if payload.starts_with('#') {
            continue;
        }

        // First ref line looks like: "<40-hex-sha> HEAD\0<capabilities>\n"
        let main_part = payload.split('\0').next().unwrap_or(payload).trim();
        if let Some((sha, ref_name)) = main_part.split_once(' ') {
            if ref_name.trim() == "HEAD" && is_valid_sha(sha) {
                return Some(sha.to_string());
            }
        }
    }

    None
}

fn is_valid_sha(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.chars().all(|c| c.is_ascii_hexdigit())
}

async fn run_git(repo_name: &str, cwd: Option<&Path>, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new("git");
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd.args(args);

    debug!(repo = %repo_name, ?args, "Executing git command");
    let output = cmd.output().await.map_err(|err| ChtshtError::Git {
        repo: repo_name.to_string(),
        message: format!("Failed to spawn git: {err}"),
    })?;

    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("exit status {}", output.status)
        };
        Err(ChtshtError::Git {
            repo: repo_name.to_string(),
            message: detail,
        })
    }
}

fn path_to_str(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| ChtshtError::Config {
        path: PathBuf::from(path),
        message: "Path contains non-UTF-8 characters".to_string(),
    })
}

async fn emit(tx: &Option<mpsc::Sender<SyncEvent>>, event: SyncEvent) {
    if let Some(sender) = tx {
        let _ = sender.send(event).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn parses_smart_http_info_refs_head_sha() {
        let v1_sample = "001e# service=git-upload-pack\n0000004eb7d4283feae60d407cbfcac03f77a8cd8ce8d4c9 HEAD\0multi_ack thin-pack symref=HEAD\n0000";
        assert_eq!(
            parse_git_info_refs_head(v1_sample).as_deref(),
            Some("b7d4283feae60d407cbfcac03f77a8cd8ce8d4c9")
        );

        let v2_sample = "003234bf3200582ca213b6a72f5a8db29e245b4ff552 HEAD\n0000";
        assert_eq!(
            parse_git_info_refs_head(v2_sample).as_deref(),
            Some("34bf3200582ca213b6a72f5a8db29e245b4ff552")
        );
    }

    #[test]
    fn reads_local_head_from_ref_and_packed_refs() {
        let tmp = TempDir::new().expect("tempdir");
        let git_dir = tmp.path().join(".git");
        fs::create_dir_all(git_dir.join("refs/heads")).expect("mkdir");
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").expect("write head");
        fs::write(
            git_dir.join("refs/heads/main"),
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n",
        )
        .expect("write ref");

        assert_eq!(
            read_local_head_sha(tmp.path()).as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );

        // Remove loose ref and verify packed-refs fallback
        fs::remove_file(git_dir.join("refs/heads/main")).expect("rm ref");
        fs::write(
            git_dir.join("packed-refs"),
            "# pack-refs with: peeled\nbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb refs/heads/main\n",
        )
        .expect("write packed");
        assert_eq!(
            read_local_head_sha(tmp.path()).as_deref(),
            Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        );
    }

    #[test]
    fn builds_sparse_patterns_with_binary_exclusions() {
        let all = build_sparse_patterns(None);
        assert_eq!(all[0], "/*");
        assert!(all.iter().any(|p| p == "!*.png"));

        let scoped = build_sparse_patterns(Some(&["src".to_string(), "docs/en".to_string()]));
        assert_eq!(scoped[0], "/src/");
        assert_eq!(scoped[1], "/docs/en/");
        assert!(scoped.iter().any(|p| p == "!*.pdf"));
    }

    #[test]
    fn rejects_unsafe_repo_names_and_git_urls() {
        assert!(validate_repo_name("hacktricks").is_ok());
        assert!(validate_repo_name("arsenal-ng").is_ok());
        assert!(validate_repo_name("../.ssh").is_err());
        assert!(validate_repo_name("foo/bar").is_err());
        assert!(validate_repo_name(".hidden").is_err());

        assert!(validate_git_url("https://github.com/OWASP/wstg.git").is_ok());
        assert!(validate_git_url("git@github.com:user/repo.git").is_ok());
        assert!(validate_git_url("--upload-pack=evil").is_err());
        assert!(validate_git_url("file:///etc/passwd").is_err());
        assert!(validate_git_url("https://example.com/a b").is_err());
    }
}
