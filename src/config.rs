use crate::core::models::{FeedsManifest, ReposManifest};
use crate::error::{ChtshtError, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const APP_NAME: &str = "chtsht";

/// Default `repos.toml` seeded on first execution (and used by `chtsht sources merge-defaults`).
pub const DEFAULT_REPOS_TOML: &str = r#"# chtsht repository & local notes manifest
# Add any Git documentation repositories (`[[repos]]`) or local note folders (`[[local]]`)
# below and run `chtsht sync` (or `chtsht sync --reindex-only` for local notes only).
# Supported formats: markdown, frontmatter, gtfobins, wadcoms, cheat, yaml, lolbas, loobins,
#                    loldrivers, hijacklibs, atomic, sigma, nuclei, json, csv, auto

# ==============================================================================
# Techniques, Methodologies & Deep Handbooks
# ==============================================================================

[[repos]]
name = "mitre-attack"
url = "https://github.com/mitre/cti.git"
category = "techniques"
format = "mitre"
sparse_paths = ["enterprise-attack/attack-pattern"]

[[repos]]
name = "trailofbits-testing-handbook"
url = "https://github.com/trailofbits/testing-handbook.git"
category = "techniques"
format = "markdown"

[[repos]]
name = "ir0nstone-cybersec-notes"
url = "https://github.com/ir0nstone/cybersec-notes.git"
category = "techniques"
format = "markdown"

# ==============================================================================
# HackTricks
# ==============================================================================

[[repos]]
name = "hacktricks"
url = "https://github.com/HackTricks-wiki/hacktricks.git"
category = "hacktricks"
format = "markdown"
sparse_paths = ["src"]

[[repos]]
name = "hacktricks-cloud"
url = "https://github.com/HackTricks-wiki/hacktricks-cloud.git"
category = "cloud"
format = "markdown"
sparse_paths = ["src"]

# ==============================================================================
# Pentest, Payloads, Active Directory & Red Team
# ==============================================================================

[[repos]]
name = "arsenal-ng"
url = "https://github.com/halilkirazkaya/arsenal-ng.git"
category = "commands"
format = "arsenal"
sparse_paths = ["internal/loader/cheat-files"]

[[repos]]
name = "payloads-all-the-things"
url = "https://github.com/swisskyrepo/PayloadsAllTheThings.git"
category = "web"
format = "markdown"

[[repos]]
name = "internal-all-the-things"
url = "https://github.com/swisskyrepo/InternalAllTheThings.git"
category = "ad"
format = "markdown"
sparse_paths = ["docs"]

[[repos]]
name = "the-hacker-recipes"
url = "https://github.com/The-Hacker-Recipes/The-Hacker-Recipes.git"
category = "pentest"
format = "markdown"
sparse_paths = ["docs/src"]

[[repos]]
name = "pentest-book"
url = "https://github.com/six2dez/pentest-book.git"
category = "pentest"
format = "markdown"

[[repos]]
name = "oscp-cheatsheet"
url = "https://github.com/0xsyr0/OSCP.git"
category = "pentest"
format = "markdown"

[[repos]]
name = "ired-team"
url = "https://github.com/mantvydasb/RedTeaming-Tactics-and-Techniques.git"
category = "redteam"
format = "markdown"

[[repos]]
name = "ad-exploitation-cheatsheet"
url = "https://github.com/S1ckB0y1337/Active-Directory-Exploitation-Cheat-Sheet.git"
category = "ad"
format = "markdown"

[[repos]]
name = "wadcoms"
url = "https://github.com/WADComs/WADComs.github.io.git"
category = "ad"
format = "wadcoms"
sparse_paths = ["_wadcoms"]

[[repos]]
name = "atomic-red-team"
url = "https://github.com/redcanaryco/atomic-red-team.git"
category = "redteam"
format = "markdown"
sparse_paths = ["atomics"]

# ==============================================================================
# Living off the Land & Privilege Escalation
# ==============================================================================

[[repos]]
name = "gtfobins"
url = "https://github.com/GTFOBins/GTFOBins.github.io.git"
category = "privesc"
format = "gtfobins"
sparse_paths = ["_gtfobins"]

[[repos]]
name = "lolbas"
url = "https://github.com/LOLBAS-Project/LOLBAS.git"
category = "privesc"
format = "lolbas"
sparse_paths = ["yml"]

[[repos]]
name = "loobins"
url = "https://github.com/infosecB/LOOBins.git"
category = "privesc"
format = "loobins"

[[repos]]
name = "loldrivers"
url = "https://github.com/magicsword-io/LOLDrivers.git"
category = "privesc"
format = "loldrivers"
sparse_paths = ["yaml"]

[[repos]]
name = "hijacklibs"
url = "https://github.com/wietze/HijackLibs.git"
category = "privesc"
format = "hijacklibs"
sparse_paths = ["yml"]

[[repos]]
name = "privilege-escalation"
url = "https://github.com/Ignitetechnologies/Privilege-Escalation.git"
category = "privesc"
format = "markdown"

# ==============================================================================
# CTF, CTFsearch, Pwn, Reversing, Cryptography & Learning Platforms
# ==============================================================================

[[repos]]
name = "ctfsearch"
url = "https://github.com/KevinL10/ctfsearch-data.git"
category = "ctf-writeups"
format = "ctfsearch"

[[repos]]
name = "cryptohack-book"
url = "https://github.com/cryptohack/CryptoBook.git"
category = "crypto"
format = "markdown"

[[repos]]
name = "pwncollege-intro"
url = "https://github.com/pwncollege/intro-to-cybersecurity-dojo.git"
category = "learning"
format = "markdown"

[[repos]]
name = "pwncollege-software-exploitation"
url = "https://github.com/pwncollege/software-exploitation-dojo.git"
category = "pwn"
format = "markdown"

[[repos]]
name = "pwncollege-system-security"
url = "https://github.com/pwncollege/system-security-dojo.git"
category = "learning"
format = "markdown"

[[repos]]
name = "pwncollege-linux-luminarium"
url = "https://github.com/pwncollege/linux-luminarium.git"
category = "learning"
format = "markdown"

[[repos]]
name = "ctf-wiki-en"
url = "https://github.com/ctf-wiki/ctf-wiki.git"
category = "ctf"
format = "markdown"
sparse_paths = ["docs/en/docs"]

[[repos]]
name = "nightmare-pwn"
url = "https://github.com/guyinatuxedo/nightmare.git"
category = "pwn"
format = "markdown"

[[repos]]
name = "how2heap"
url = "https://github.com/shellphish/how2heap.git"
category = "pwn"
format = "markdown"

[[repos]]
name = "crypton"
url = "https://github.com/ashutosh1206/Crypton.git"
category = "crypto"
format = "markdown"

[[repos]]
name = "dvd848-ctfs"
url = "https://github.com/Dvd848/CTFs.git"
category = "ctf"
format = "markdown"

[[repos]]
name = "awesome-ctf"
url = "https://github.com/apsdehal/awesome-ctf.git"
category = "ctf"
format = "markdown"

[[repos]]
name = "hardware-all-the-things"
url = "https://github.com/swisskyrepo/HardwareAllTheThings.git"
category = "hardware"
format = "markdown"

[[repos]]
name = "exploit-notes"
url = "https://github.com/hdks-bug/exploitnotes.git"
category = "pentest"
format = "markdown"

[[repos]]
name = "htb-cyber-apocalypse-2024"
url = "https://github.com/hackthebox/cyber-apocalypse-2024.git"
category = "ctf-writeups"
format = "markdown"

[[repos]]
name = "htb-cyber-apocalypse-2025"
url = "https://github.com/hackthebox/cyber-apocalypse-2025.git"
category = "ctf-writeups"
format = "markdown"

[[repos]]
name = "htb-uni-ctf-2023"
url = "https://github.com/hackthebox/uni-ctf-2023.git"
category = "ctf-writeups"
format = "markdown"

[[repos]]
name = "htb-business-ctf-2024"
url = "https://github.com/hackthebox/business-ctf-2024.git"
category = "ctf-writeups"
format = "markdown"

[[repos]]
name = "goad-ad-labs"
url = "https://github.com/Orange-Cyberdefense/GOAD.git"
category = "ad"
format = "markdown"
sparse_paths = ["docs"]

[[repos]]
name = "xapax-security"
url = "https://github.com/xapax/security.git"
category = "pentest"
format = "markdown"

[[repos]]
name = "ignite-mindmaps"
url = "https://github.com/Ignitetechnologies/Mindmap.git"
category = "pentest"
format = "markdown"

# ==============================================================================
# Forensics, DFIR, Malware Analysis & OSINT
# ==============================================================================

[[repos]]
name = "awesome-forensics"
url = "https://github.com/cugu/awesome-forensics.git"
category = "forensics"
format = "markdown"

[[repos]]
name = "awesome-malware-analysis"
url = "https://github.com/rshipp/awesome-malware-analysis.git"
category = "forensics"
format = "markdown"

[[repos]]
name = "awesome-incident-response"
url = "https://github.com/meirwah/awesome-incident-response.git"
category = "forensics"
format = "markdown"

[[repos]]
name = "awesome-osint"
url = "https://github.com/jivoi/awesome-osint.git"
category = "osint"
format = "markdown"

[[repos]]
name = "awesome-web-security"
url = "https://github.com/qazbnm456/awesome-web-security.git"
category = "web"
format = "markdown"

# ==============================================================================
# Web, API & Mobile Security (OWASP)
# ==============================================================================

[[repos]]
name = "owasp-cheatsheets"
url = "https://github.com/OWASP/CheatSheetSeries.git"
category = "web"
format = "markdown"
sparse_paths = ["cheatsheets"]

[[repos]]
name = "owasp-wstg"
url = "https://github.com/OWASP/wstg.git"
category = "web"
format = "markdown"
sparse_paths = ["document"]

[[repos]]
name = "owasp-api-security"
url = "https://github.com/OWASP/API-Security.git"
category = "web"
format = "markdown"
sparse_paths = ["editions/2023/en"]

[[repos]]
name = "owasp-mastg"
url = "https://github.com/OWASP/owasp-mastg.git"
category = "mobile"
format = "markdown"
sparse_paths = ["techniques", "tests", "best-practices"]

# ==============================================================================
# CLI, Developer & Sysadmin Documentation
# ==============================================================================

[[repos]]
name = "devhints"
url = "https://github.com/rstacruz/cheatsheets.git"
category = "docs"
format = "markdown"

[[repos]]
name = "pure-bash-bible"
url = "https://github.com/dylanaraps/pure-bash-bible.git"
category = "docs"
format = "markdown"

[[repos]]
name = "tldr-pages"
url = "https://github.com/tldr-pages/tldr.git"
category = "cli"
format = "markdown"
sparse_paths = ["pages/common", "pages/linux"]

[[repos]]
name = "cheat-sheets"
url = "https://github.com/cheat/cheatsheets.git"
category = "cli"
format = "cheat"

[[repos]]
name = "book-of-secret-knowledge"
url = "https://github.com/trimstray/the-book-of-secret-knowledge.git"
category = "cli"
format = "markdown"

# ==============================================================================
# Local Notes Folders (uncomment & point to your Obsidian vault / CTF notes)
# ==============================================================================

# [[local]]
# name = "my-ctf-notes"
# path = "~/Documents/ctf-notes"
# category = "ctf"
# format = "markdown"
"#;

/// Default `feeds.toml` seeded on first execution (and used by `chtsht sources merge-defaults`).
pub const DEFAULT_FEEDS_TOML: &str = r#"# chtsht sitemap & RSS/Atom feed manifest
# Run `chtsht crawl` to fetch and index articles locally for offline search.
# kind = "sitemap" | "rss"

[[sources]]
name = "ctftime-writeups"
kind = "rss"
url = "https://ctftime.org/writeups/rss/"
category = "ctf-writeups"
max_pages = 40

[[sources]]
name = "0xdf-cheatsheets"
kind = "sitemap"
url = "https://0xdf.gitlab.io/sitemap.xml"
category = "pentest"
include_prefix = "https://0xdf.gitlab.io/cheatsheets/"
max_pages = 50

[[sources]]
name = "0xdf-htb-writeups"
kind = "rss"
url = "https://0xdf.gitlab.io/feed.xml"
category = "ctf"
max_pages = 30

[[sources]]
name = "portswigger-academy"
kind = "sitemap"
url = "https://portswigger.net/sitemap.xml"
category = "techniques"
include_prefix = "https://portswigger.net/web-security/"
max_pages = 80

[[sources]]
name = "portswigger-research"
kind = "rss"
url = "https://portswigger.net/research/rss"
category = "web"
max_pages = 25

[[sources]]
name = "projectdiscovery-blog"
kind = "rss"
url = "https://blog.projectdiscovery.io/rss/"
category = "web"
max_pages = 20

[[sources]]
name = "trail-of-bits"
kind = "rss"
url = "https://blog.trailofbits.com/feed/"
category = "redteam"
max_pages = 20

[[sources]]
name = "synacktiv-publications"
kind = "rss"
url = "https://www.synacktiv.com/en/rss.xml"
category = "redteam"
max_pages = 20

[[sources]]
name = "infosec-writeups"
kind = "rss"
url = "https://medium.com/feed/bugbountywriteup"
category = "web"
max_pages = 20

[[sources]]
name = "the-dfir-report"
kind = "rss"
url = "https://thedfirreport.com/feed/"
category = "forensics"
max_pages = 20

[[sources]]
name = "specterops-blog"
kind = "rss"
url = "https://posts.specterops.io/feed"
category = "ad"
max_pages = 20

[[sources]]
name = "project-zero"
kind = "rss"
url = "https://googleprojectzero.blogspot.com/feeds/posts/default"
category = "pwn"
max_pages = 20

[[sources]]
name = "rust-blog"
kind = "rss"
url = "https://blog.rust-lang.org/feed.xml"
category = "blogs"
max_pages = 15
"#;

/// Default `vars.toml` runtime placeholder substitutions.
const DEFAULT_VARS_TOML: &str = r#"# Runtime variables substituted when extracting code blocks (`y` in TUI).
# Placeholders like <HOST>, $HOST, {{HOST}}, or TARGET_IP are replaced automatically.

[vars]
HOST = "127.0.0.1"
PORT = "8080"
USER = "admin"
DOMAIN = "example.local"
LHOST = "10.0.0.1"
LPORT = "4444"
WORDLIST = "/usr/share/wordlists/common.txt"
"#;

/// Wrapper for `vars.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RuntimeVars {
    #[serde(default)]
    pub vars: BTreeMap<String, String>,
}

/// Optional local-only API keys stored in `~/.config/chtsht/secrets.toml` (chmod 600, never committed).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppSecrets {
    #[serde(default)]
    pub tavily_api_key: Option<String>,
    #[serde(default)]
    pub google_api_key: Option<String>,
    #[serde(default)]
    pub google_cse_id: Option<String>,
}

/// Resolved XDG filesystem paths for `chtsht`.
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub repos_dir: PathBuf,
    pub crawled_dir: PathBuf,
    pub images_cache_dir: PathBuf,
    pub repos_toml: PathBuf,
    pub feeds_toml: PathBuf,
    pub vars_toml: PathBuf,
    pub secrets_toml: PathBuf,
    pub theme_file: PathBuf,
    pub last_sync_file: PathBuf,
    pub update_check_file: PathBuf,
    pub db_path: PathBuf,
}

impl AppPaths {
    /// Resolve XDG paths (`~/.config/chtsht` and `~/.local/share/chtsht`).
    pub fn resolve() -> Result<Self> {
        let config_base = dirs::config_dir()
            .or_else(|| dirs::home_dir().map(|h| h.join(".config")))
            .ok_or_else(|| ChtshtError::Config {
                path: PathBuf::from("~/.config"),
                message: "Unable to determine user config directory".to_string(),
            })?;

        let data_base = dirs::data_local_dir()
            .or_else(|| dirs::home_dir().map(|h| h.join(".local/share")))
            .ok_or_else(|| ChtshtError::Config {
                path: PathBuf::from("~/.local/share"),
                message: "Unable to determine user data directory".to_string(),
            })?;

        Ok(Self::from_bases(
            config_base.join(APP_NAME),
            data_base.join(APP_NAME),
        ))
    }

    /// Construct paths from explicit base directories (useful for tests).
    pub fn from_bases(config_dir: PathBuf, data_dir: PathBuf) -> Self {
        let repos_dir = data_dir.join("repos");
        let crawled_dir = data_dir.join("crawled");
        let images_cache_dir = data_dir.join("images");
        let repos_toml = config_dir.join("repos.toml");
        let feeds_toml = config_dir.join("feeds.toml");
        let vars_toml = config_dir.join("vars.toml");
        let secrets_toml = config_dir.join("secrets.toml");
        let theme_file = config_dir.join("theme");
        let last_sync_file = data_dir.join("last_sync");
        let update_check_file = data_dir.join("update_check.json");
        let db_path = data_dir.join("index.db");

        Self {
            config_dir,
            data_dir,
            repos_dir,
            crawled_dir,
            images_cache_dir,
            repos_toml,
            feeds_toml,
            vars_toml,
            secrets_toml,
            theme_file,
            last_sync_file,
            update_check_file,
            db_path,
        }
    }

    /// Create required directories and seed default config manifests if missing.
    pub fn ensure_initialized(&self) -> Result<()> {
        fs::create_dir_all(&self.config_dir)?;
        fs::create_dir_all(&self.data_dir)?;
        fs::create_dir_all(&self.repos_dir)?;
        fs::create_dir_all(&self.crawled_dir)?;
        fs::create_dir_all(&self.images_cache_dir)?;

        seed_if_missing(&self.repos_toml, DEFAULT_REPOS_TOML)?;
        seed_if_missing(&self.feeds_toml, DEFAULT_FEEDS_TOML)?;
        seed_if_missing(&self.vars_toml, DEFAULT_VARS_TOML)?;

        Ok(())
    }

    pub fn load_repos(&self) -> Result<ReposManifest> {
        let content = fs::read_to_string(&self.repos_toml)?;
        let manifest: ReposManifest = toml::from_str(&content)?;
        Ok(manifest)
    }

    pub fn load_feeds(&self) -> Result<FeedsManifest> {
        let content = fs::read_to_string(&self.feeds_toml)?;
        let manifest: FeedsManifest = toml::from_str(&content)?;
        Ok(manifest)
    }

    pub fn load_vars(&self) -> Result<RuntimeVars> {
        let content = fs::read_to_string(&self.vars_toml)?;
        let vars: RuntimeVars = toml::from_str(&content)?;
        Ok(vars)
    }

    pub fn save_vars(&self, vars: &RuntimeVars) -> Result<()> {
        let content = toml::to_string_pretty(vars)?;
        fs::write(&self.vars_toml, content)?;
        Ok(())
    }

    /// Load optional API keys from `~/.config/chtsht/secrets.toml` (returns defaults if absent).
    pub fn load_secrets(&self) -> AppSecrets {
        fs::read_to_string(&self.secrets_toml)
            .ok()
            .and_then(|s| toml::from_str::<AppSecrets>(&s).ok())
            .unwrap_or_default()
    }

    /// Save API keys to `~/.config/chtsht/secrets.toml` with restrictive `0600` permissions on Unix.
    #[allow(dead_code)]
    pub fn save_secrets(&self, secrets: &AppSecrets) -> Result<()> {
        let content = toml::to_string_pretty(secrets)?;
        fs::write(&self.secrets_toml, content)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.secrets_toml, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    /// Resolve Tavily API key (`TAVILY_API_KEY` env var takes precedence over `secrets.toml`).
    pub fn resolve_tavily_api_key(&self) -> Option<(String, &'static str)> {
        if let Ok(env_key) = std::env::var("TAVILY_API_KEY") {
            let trimmed = env_key.trim();
            if !trimmed.is_empty() {
                return Some((trimmed.to_string(), "env"));
            }
        }
        self.load_secrets()
            .tavily_api_key
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
            .map(|k| (k, "secrets.toml"))
    }

    pub fn load_theme_id(&self) -> String {
        fs::read_to_string(&self.theme_file)
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "tokyo-night".to_string())
    }

    pub fn save_theme_id(&self, theme_id: &str) -> Result<()> {
        fs::write(&self.theme_file, format!("{theme_id}\n"))?;
        Ok(())
    }

    /// Returns `true` if automatic startup sync should run (last sync older than `cooldown_secs`).
    pub fn should_auto_sync(&self, cooldown_secs: u64) -> bool {
        let Ok(raw) = fs::read_to_string(&self.last_sync_file) else {
            return true;
        };
        let Ok(last) = raw.trim().parse::<u64>() else {
            return true;
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        now.saturating_sub(last) >= cooldown_secs
    }

    /// Persist current unix timestamp as last successful background sync time.
    pub fn record_sync_now(&self) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = fs::write(&self.last_sync_file, format!("{now}\n"));
    }

    pub fn save_repos(&self, manifest: &ReposManifest) -> Result<()> {
        let content = toml::to_string_pretty(manifest)?;
        fs::write(&self.repos_toml, content)?;
        Ok(())
    }

    pub fn save_feeds(&self, manifest: &FeedsManifest) -> Result<()> {
        let content = toml::to_string_pretty(manifest)?;
        fs::write(&self.feeds_toml, content)?;
        Ok(())
    }

    /// Non-destructively merge curated built-in repositories, local folders, and feeds
    /// into existing `repos.toml` and `feeds.toml` without overwriting custom user entries.
    pub fn merge_default_sources(&self) -> Result<MergeSummary> {
        let default_repos: ReposManifest = toml::from_str(DEFAULT_REPOS_TOML)?;
        let default_feeds: FeedsManifest = toml::from_str(DEFAULT_FEEDS_TOML)?;

        let mut repos_manifest = self.load_repos()?;
        let mut feeds_manifest = self.load_feeds()?;

        let mut summary = MergeSummary::default();

        for repo in default_repos.repos {
            if !repos_manifest
                .repos
                .iter()
                .any(|existing| existing.name.eq_ignore_ascii_case(&repo.name))
            {
                repos_manifest.repos.push(repo);
                summary.repos_added += 1;
            }
        }

        for local in default_repos.local {
            if !repos_manifest
                .local
                .iter()
                .any(|existing| existing.name.eq_ignore_ascii_case(&local.name))
            {
                repos_manifest.local.push(local);
                summary.local_added += 1;
            }
        }

        for feed in default_feeds.sources {
            if !feeds_manifest
                .sources
                .iter()
                .any(|existing| existing.name.eq_ignore_ascii_case(&feed.name))
            {
                feeds_manifest.sources.push(feed);
                summary.feeds_added += 1;
            }
        }

        if summary.repos_added > 0 || summary.local_added > 0 {
            self.save_repos(&repos_manifest)?;
        }
        if summary.feeds_added > 0 {
            self.save_feeds(&feeds_manifest)?;
        }

        Ok(summary)
    }
}

/// Counts of new entries merged into user config files by `merge_default_sources`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MergeSummary {
    pub repos_added: usize,
    pub local_added: usize,
    pub feeds_added: usize,
}

fn seed_if_missing(path: &Path, default_content: &str) -> Result<()> {
    if !path.exists() {
        fs::write(path, default_content)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn initializes_and_parses_default_configs() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_bases(tmp.path().join("cfg"), tmp.path().join("data"));
        paths.ensure_initialized().expect("init");

        let repos = paths.load_repos().expect("load repos");
        assert!(repos.repos.len() >= 35);
        assert!(repos.repos.iter().any(|r| r.name == "hacktricks"));
        assert!(repos.repos.iter().any(|r| r.name == "gtfobins"));
        assert!(repos.repos.iter().any(|r| r.name == "ctf-wiki-en"));
        assert!(repos.repos.iter().any(|r| r.name == "mitre-attack"));
        assert!(repos.repos.iter().any(|r| r.name == "ctfsearch"));

        let feeds = paths.load_feeds().expect("load feeds");
        assert!(feeds.sources.len() >= 6);
        assert!(feeds.sources.iter().any(|f| f.name == "0xdf-htb-writeups"));

        let mut vars = paths.load_vars().expect("load vars");
        assert!(vars.vars.contains_key("HOST"));
        vars.vars
            .insert("TARGET".to_string(), "10.10.10.10".to_string());
        paths.save_vars(&vars).expect("save vars");

        let reloaded = paths.load_vars().expect("reload vars");
        assert_eq!(
            reloaded.vars.get("TARGET").map(String::as_str),
            Some("10.10.10.10")
        );
    }

    #[test]
    fn merges_defaults_without_clobbering_custom_entries() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::from_bases(tmp.path().join("cfg"), tmp.path().join("data"));
        fs::create_dir_all(&paths.config_dir).expect("mkdir cfg");
        fs::create_dir_all(&paths.data_dir).expect("mkdir data");

        fs::write(
            &paths.repos_toml,
            r#"
[[repos]]
name = "custom-notes"
url = "https://example.com/custom.git"
category = "custom"
format = "markdown"
"#,
        )
        .expect("write repos");
        fs::write(
            &paths.feeds_toml,
            r#"
[[sources]]
name = "custom-feed"
kind = "rss"
url = "https://example.com/rss.xml"
category = "custom"
"#,
        )
        .expect("write feeds");

        let summary = paths.merge_default_sources().expect("merge");
        assert!(summary.repos_added >= 35);
        assert!(summary.feeds_added >= 6);

        let repos = paths.load_repos().expect("load merged repos");
        assert!(repos.repos.iter().any(|r| r.name == "custom-notes"));
        assert!(repos.repos.iter().any(|r| r.name == "hacktricks"));

        // Second merge should be a no-op
        let second = paths.merge_default_sources().expect("second merge");
        assert_eq!(second, MergeSummary::default());
    }
}
