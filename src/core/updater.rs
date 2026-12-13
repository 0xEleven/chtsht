use crate::config::{AppPaths, MergeSummary};
use anyhow::{bail, Context, Result};
use flate2::read::GzDecoder;
use reqwest::Client;
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tar::Archive;

pub const GITHUB_OWNER: &str = "0xEleven";
pub const GITHUB_REPO: &str = "chtsht";
pub const REPO_GIT_URL: &str = "https://github.com/0xEleven/chtsht.git";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Minimum interval between silent background update checks in the TUI (24 hours).
const UPDATE_CHECK_COOLDOWN_SECS: u64 = 24 * 3600;

#[derive(Debug, Clone, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub html_url: String,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UpdateCheckCache {
    checked_at: u64,
    latest_tag: String,
}

#[derive(Debug, Clone)]
pub enum UpdateOutcome {
    AlreadyUpToDate {
        current: String,
        latest: String,
    },
    UpdateAvailable {
        current: String,
        latest: String,
        release_url: String,
    },
    UpdatedBinary {
        from: String,
        to: String,
        exe_path: PathBuf,
        verified_sha256: bool,
        sources_merged: MergeSummary,
    },
    UpdatedFromSource {
        from: String,
        exe_path: PathBuf,
        sources_merged: MergeSummary,
    },
}

/// Return the Rust target triple used for prebuilt GitHub Release archives.
pub fn current_target_triple() -> &'static str {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "x86_64-unknown-linux-gnu"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "aarch64-unknown-linux-gnu"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "x86_64-apple-darwin"
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "aarch64-apple-darwin"
    }
    #[cfg(not(any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64"),
    )))]
    {
        "unsupported"
    }
}

/// Compare two version strings (with or without leading `v`). Returns true if `candidate > current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let cur = Version::parse(current.trim().trim_start_matches('v'));
    let cand = Version::parse(candidate.trim().trim_start_matches('v'));
    match (cur, cand) {
        (Ok(c), Ok(n)) => n > c,
        _ => false,
    }
}

/// Fetch release metadata from GitHub Releases API (latest release or a specific tag).
pub async fn fetch_release(client: &Client, target_version: Option<&str>) -> Result<ReleaseInfo> {
    let url = match target_version {
        Some(raw) => {
            let trimmed = raw.trim();
            let tag = if trimmed.starts_with('v') {
                trimmed.to_string()
            } else {
                format!("v{trimmed}")
            };
            format!("https://api.github.com/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/tags/{tag}")
        }
        None => {
            format!("https://api.github.com/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest")
        }
    };

    let resp = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .with_context(|| format!("Failed to reach GitHub Releases API ({url})"))?;

    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        bail!(
            "No published GitHub Release found at {url}. \
             If you want the latest code from `main`, run `chtsht update --from-source`."
        );
    }
    if !resp.status().is_success() {
        bail!("GitHub Releases API returned HTTP {}", resp.status());
    }

    let body = resp
        .text()
        .await
        .context("Failed to read GitHub Release response body")?;
    let info: ReleaseInfo =
        serde_json::from_str(&body).context("Failed to parse GitHub Release JSON")?;
    Ok(info)
}

/// Non-blocking cached update check for the TUI status bar (at most 1 API call per 24 hours).
/// Returns `Some("vX.Y.Z")` when a newer release exists.
pub async fn check_for_update_cached(client: &Client, paths: &AppPaths) -> Option<String> {
    let now = now_unix_secs();

    if let Ok(raw) = fs::read_to_string(&paths.update_check_file) {
        if let Ok(cache) = serde_json::from_str::<UpdateCheckCache>(&raw) {
            if now.saturating_sub(cache.checked_at) < UPDATE_CHECK_COOLDOWN_SECS {
                return is_newer_version(CURRENT_VERSION, &cache.latest_tag)
                    .then_some(cache.latest_tag);
            }
        }
    }

    let release = fetch_release(client, None).await.ok()?;
    let cache = UpdateCheckCache {
        checked_at: now,
        latest_tag: release.tag_name.clone(),
    };
    if let Ok(json) = serde_json::to_string_pretty(&cache) {
        let _ = fs::write(&paths.update_check_file, json);
    }

    is_newer_version(CURRENT_VERSION, &release.tag_name).then_some(release.tag_name)
}

/// Check for updates or perform an in-place binary upgrade without re-cloning the repository.
pub async fn run_self_update(
    client: &Client,
    paths: &AppPaths,
    check_only: bool,
    force: bool,
    target_version: Option<&str>,
    from_source: bool,
) -> Result<UpdateOutcome> {
    if from_source {
        return update_from_source(paths, target_version);
    }

    let release = fetch_release(client, target_version).await?;
    let latest_tag = release.tag_name.clone();
    let is_newer = is_newer_version(CURRENT_VERSION, &latest_tag);

    // Refresh local update cache timestamp
    let cache = UpdateCheckCache {
        checked_at: now_unix_secs(),
        latest_tag: latest_tag.clone(),
    };
    if let Ok(json) = serde_json::to_string_pretty(&cache) {
        let _ = fs::write(&paths.update_check_file, json);
    }

    if !force && !is_newer {
        return Ok(UpdateOutcome::AlreadyUpToDate {
            current: format!("v{CURRENT_VERSION}"),
            latest: latest_tag,
        });
    }

    if check_only {
        return Ok(UpdateOutcome::UpdateAvailable {
            current: format!("v{CURRENT_VERSION}"),
            latest: latest_tag,
            release_url: release.html_url,
        });
    }

    let target = current_target_triple();
    let expected_names = [
        format!("chtsht-{latest_tag}-{target}.tar.gz"),
        format!("chtsht-{target}.tar.gz"),
    ];
    let Some(asset) = release
        .assets
        .iter()
        .find(|a| expected_names.contains(&a.name))
    else {
        bail!(
            "Release {latest_tag} does not include a prebuilt binary for `{target}`.\n\
             You can update directly from source without cloning via:\n  \
             chtsht update --from-source"
        );
    };

    eprintln!("Downloading {}...", asset.name);
    let archive_bytes = client
        .get(&asset.browser_download_url)
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .with_context(|| format!("Failed to download {}", asset.browser_download_url))?
        .error_for_status()
        .context("Download returned error status")?
        .bytes()
        .await
        .context("Failed reading release archive bytes")?;

    // Verify SHA-256 against SHA256SUMS.txt if present in the release
    let mut verified_sha256 = false;
    if let Some(sums_asset) = release.assets.iter().find(|a| a.name == "SHA256SUMS.txt") {
        let sums_txt = client
            .get(&sums_asset.browser_download_url)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .context("Failed to download SHA256SUMS.txt")?
            .error_for_status()
            .context("SHA256SUMS.txt download returned error status")?
            .text()
            .await
            .context("Failed to read SHA256SUMS.txt")?;

        verify_checksum(&archive_bytes, &asset.name, &sums_txt)?;
        verified_sha256 = true;
        eprintln!("SHA-256 checksum verified.");
    }

    let binary_bytes = extract_binary_from_tar_gz(&archive_bytes, "chtsht")?;
    let exe_path = std::env::current_exe().context("Unable to determine current executable path")?;
    install_binary_atomically(&exe_path, &binary_bytes)?;

    let sources_merged = paths.merge_default_sources().unwrap_or_default();

    Ok(UpdateOutcome::UpdatedBinary {
        from: format!("v{CURRENT_VERSION}"),
        to: latest_tag,
        exe_path,
        verified_sha256,
        sources_merged,
    })
}

/// Update via `cargo install --git ... --force` (no manual repo clone needed) and sync into current_exe.
fn update_from_source(paths: &AppPaths, target_version: Option<&str>) -> Result<UpdateOutcome> {
    let mut cmd = Command::new("cargo");
    cmd.args(["install", "--git", REPO_GIT_URL, "--locked", "--force"]);
    if let Some(ver) = target_version {
        let tag = if ver.starts_with('v') {
            ver.to_string()
        } else {
            format!("v{ver}")
        };
        cmd.args(["--tag", &tag]);
    }

    eprintln!("Building latest chtsht from {REPO_GIT_URL} via cargo...");
    let status = cmd
        .status()
        .context("Failed to invoke `cargo` (ensure Rust toolchain is installed, or omit `--from-source` for prebuilt releases)")?;
    if !status.success() {
        bail!("`cargo install` failed with exit status {status}");
    }

    let current_exe =
        std::env::current_exe().context("Unable to determine current executable path")?;
    let cargo_bin = dirs::home_dir()
        .map(|h| h.join(".cargo/bin/chtsht"))
        .filter(|p| p.exists());

    // If user originally installed to e.g. ~/.local/bin/chtsht instead of ~/.cargo/bin/chtsht,
    // atomically sync the freshly compiled binary there too so PATH picks up the update.
    if let Some(built_bin) = cargo_bin {
        let same_path = fs::canonicalize(&built_bin).ok() == fs::canonicalize(&current_exe).ok();
        if !same_path {
            let bytes = fs::read(&built_bin)
                .with_context(|| format!("Failed to read {}", built_bin.display()))?;
            install_binary_atomically(&current_exe, &bytes)?;
        }
    }

    let sources_merged = paths.merge_default_sources().unwrap_or_default();

    Ok(UpdateOutcome::UpdatedFromSource {
        from: format!("v{CURRENT_VERSION}"),
        exe_path: current_exe,
        sources_merged,
    })
}

/// Verify `data` matches the expected hex SHA-256 digest for `filename` in a `sha256sum` manifest.
pub fn verify_checksum(data: &[u8], filename: &str, manifest: &str) -> Result<()> {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let actual = hex::encode(hasher.finalize());

    let expected = manifest.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if name == filename || Path::new(name).file_name().and_then(|s| s.to_str()) == Some(filename)
        {
            Some(hash.to_ascii_lowercase())
        } else {
            None
        }
    });

    match expected {
        Some(exp) if exp == actual => Ok(()),
        Some(exp) => bail!(
            "SHA-256 checksum mismatch for {filename}!\n  expected: {exp}\n  actual:   {actual}"
        ),
        None => bail!("SHA256SUMS.txt does not contain an entry for {filename}"),
    }
}

/// Extract a named binary from a `.tar.gz` archive in memory.
pub fn extract_binary_from_tar_gz(archive_bytes: &[u8], binary_name: &str) -> Result<Vec<u8>> {
    let gz = GzDecoder::new(archive_bytes);
    let mut archive = Archive::new(gz);
    for entry_res in archive
        .entries()
        .context("Failed to read entries from release .tar.gz archive")?
    {
        let mut entry = entry_res.context("Corrupt entry in release archive")?;
        let path = entry.path().context("Invalid path inside release archive")?;
        let file_name = path.file_name().and_then(|s| s.to_str());
        if file_name == Some(binary_name) {
            let mut buf = Vec::new();
            entry
                .read_to_end(&mut buf)
                .context("Failed to extract binary from archive")?;
            if buf.is_empty() {
                bail!("Extracted binary `{binary_name}` is empty");
            }
            return Ok(buf);
        }
    }
    bail!("Binary `{binary_name}` not found inside release archive")
}

/// Atomically replace `target_exe` by writing to a sibling temp file and renaming over it.
pub fn install_binary_atomically(target_exe: &Path, binary_bytes: &[u8]) -> Result<()> {
    let parent = target_exe
        .parent()
        .context("Target executable has no parent directory")?;
    let file_name = target_exe
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("chtsht");
    let tmp_path = parent.join(format!(".{file_name}.chtsht-update.tmp"));

    fs::write(&tmp_path, binary_bytes).with_context(|| {
        format!(
            "Failed to write temporary binary to {} (check directory permissions)",
            tmp_path.display()
        )
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o755);
        if let Err(err) = fs::set_permissions(&tmp_path, perms) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err).context("Failed to chmod +x updated binary");
        }
    }

    if let Err(err) = fs::rename(&tmp_path, target_exe) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err).with_context(|| {
            format!(
                "Failed to replace {} atomically (try running with elevated permissions if installed system-wide)",
                target_exe.display()
            )
        });
    }

    Ok(())
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;
    use tempfile::TempDir;

    #[test]
    fn compares_semver_versions_accurately() {
        assert!(is_newer_version("1.0.0", "v1.1.0"));
        assert!(is_newer_version("v1.0.0", "1.0.1"));
        assert!(is_newer_version("1.1.0", "v2.0.0"));
        assert!(!is_newer_version("1.1.0", "v1.1.0"));
        assert!(!is_newer_version("1.2.0", "v1.1.9"));
        assert!(!is_newer_version("1.1.0", "not-a-version"));
    }

    #[test]
    fn verifies_sha256_manifest_and_rejects_tampering() {
        let payload = b"chtsht-release-binary-payload";
        let mut hasher = Sha256::new();
        hasher.update(payload);
        let digest = hex::encode(hasher.finalize());
        let manifest = format!(
            "0000000000000000000000000000000000000000000000000000000000000000  other.tar.gz\n\
             {digest}  chtsht-v1.1.0-x86_64-unknown-linux-gnu.tar.gz\n"
        );

        verify_checksum(
            payload,
            "chtsht-v1.1.0-x86_64-unknown-linux-gnu.tar.gz",
            &manifest,
        )
        .expect("checksum should pass");

        assert!(verify_checksum(
            b"tampered",
            "chtsht-v1.1.0-x86_64-unknown-linux-gnu.tar.gz",
            &manifest,
        )
        .is_err());
    }

    #[test]
    fn extracts_binary_and_replaces_atomically() {
        let expected_bin = b"#!/bin/sh\necho chtsht-v1.1.0\n";
        let mut tar_buf = Vec::new();
        {
            let gz = GzEncoder::new(&mut tar_buf, Compression::default());
            let mut builder = tar::Builder::new(gz);
            let mut header = tar::Header::new_gnu();
            header.set_size(expected_bin.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, "chtsht-v1.1.0/chtsht", &expected_bin[..])
                .expect("append tar entry");
            let mut gz = builder.into_inner().expect("finish tar");
            gz.flush().expect("flush gz");
        }

        let extracted = extract_binary_from_tar_gz(&tar_buf, "chtsht").expect("extract");
        assert_eq!(extracted, expected_bin);

        let tmp = TempDir::new().expect("tempdir");
        let exe = tmp.path().join("chtsht");
        fs::write(&exe, b"old-binary").expect("write old");
        install_binary_atomically(&exe, &extracted).expect("atomic replace");
        assert_eq!(fs::read(&exe).expect("read new"), expected_bin);
    }
}
