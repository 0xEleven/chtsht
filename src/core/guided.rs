use crate::core::extractor::extract_code_blocks;
use crate::core::models::Document;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;

/// A single HTB-style investigative checkpoint generated from a writeup or technique guide.
#[derive(Debug, Clone)]
pub struct GuidedStep {
    pub phase: String,
    pub prompt: String,
    pub canonical_answer: String,
    pub accepted_answers: Vec<String>,
    pub answer_mask: String,
    pub hints: [String; 3],
    pub explanation: String,
    pub reference_cmd: Option<String>,
    pub points: u32,
}

/// Interactive Guided Mode state for a single document/challenge.
#[derive(Debug, Clone)]
pub struct GuidedSession {
    pub doc_key: String,
    pub title: String,
    pub source_repo: String,
    pub steps: Vec<GuidedStep>,
    pub current: usize,
    pub solved: HashSet<usize>,
    pub revealed: HashSet<usize>,
    pub hints_used: HashMap<usize, u8>,
    pub input: String,
    pub feedback: Option<(bool, String)>,
}

impl GuidedSession {
    pub fn solved_count(&self) -> usize {
        self.solved.len()
    }

    pub fn score(&self) -> u32 {
        self.steps
            .iter()
            .enumerate()
            .filter(|(idx, _)| self.solved.contains(idx) && !self.revealed.contains(idx))
            .map(|(idx, step)| {
                let penalty = u32::from(self.hints_used.get(&idx).copied().unwrap_or(0)) * 20;
                step.points.saturating_sub(penalty).max(20)
            })
            .sum()
    }

    pub fn max_score(&self) -> u32 {
        self.steps.iter().map(|s| s.points).sum()
    }

    /// Check the user's current answer against the active step.
    pub fn submit_answer(&mut self) -> bool {
        let idx = self.current;
        let Some(step) = self.steps.get(idx) else {
            return false;
        };
        let attempt = self.input.trim();
        if attempt.is_empty() {
            self.feedback = Some((
                false,
                "Type your finding first, or press Ctrl+H for a progressive hint.".to_string(),
            ));
            return false;
        }

        if verify_answer(attempt, &step.accepted_answers) {
            self.solved.insert(idx);
            self.input.clear();
            let next_msg = if idx + 1 < self.steps.len() {
                "Correct! Review the takeaway below, then press Tab/↓ for the next checkpoint."
            } else {
                "Correct! All checkpoints completed — great work!"
            };
            self.feedback = Some((true, next_msg.to_string()));
            true
        } else {
            self.feedback = Some((
                false,
                "Not quite right — re-check your output or press Ctrl+H for a hint.".to_string(),
            ));
            false
        }
    }

    /// Unlock the next progressive hint tier (1 -> 2 -> 3) for the active step.
    pub fn request_hint(&mut self) -> u8 {
        let entry = self.hints_used.entry(self.current).or_insert(0);
        if *entry < 3 {
            *entry += 1;
        }
        *entry
    }

    /// Explicitly reveal the active step's answer (only if stuck; later steps stay hidden).
    pub fn reveal_current(&mut self) {
        self.revealed.insert(self.current);
        self.solved.insert(self.current);
        self.input.clear();
        self.feedback = Some((
            true,
            "Answer revealed for this checkpoint. Study the takeaway and move to the next step."
                .to_string(),
        ));
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GuidedProgressEntry {
    pub solved: Vec<usize>,
    pub revealed: Vec<usize>,
    pub hints_used: HashMap<usize, u8>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct GuidedProgressStore {
    #[serde(default)]
    sessions: HashMap<String, GuidedProgressEntry>,
}

/// Load saved Guided Mode progress for `session.doc_key` if present on disk.
pub fn apply_saved_progress(path: &Path, session: &mut GuidedSession) {
    let Ok(raw) = fs::read_to_string(path) else {
        return;
    };
    let Ok(store) = serde_json::from_str::<GuidedProgressStore>(&raw) else {
        return;
    };
    let Some(entry) = store.sessions.get(&session.doc_key) else {
        return;
    };
    for &idx in &entry.solved {
        if idx < session.steps.len() {
            session.solved.insert(idx);
        }
    }
    for &idx in &entry.revealed {
        if idx < session.steps.len() {
            session.revealed.insert(idx);
        }
    }
    for (&idx, &tier) in &entry.hints_used {
        if idx < session.steps.len() {
            session.hints_used.insert(idx, tier.min(3));
        }
    }
    // Start user on the first unsolved checkpoint
    if let Some(first_unsolved) = (0..session.steps.len()).find(|i| !session.solved.contains(i)) {
        session.current = first_unsolved;
    }
}

/// Persist Guided Mode progress for `session` to `~/.local/share/chtsht/guided_progress.json`.
pub fn save_guided_progress(path: &Path, session: &GuidedSession) {
    let mut store = fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<GuidedProgressStore>(&s).ok())
        .unwrap_or_default();

    let mut solved: Vec<usize> = session.solved.iter().copied().collect();
    solved.sort_unstable();
    let mut revealed: Vec<usize> = session.revealed.iter().copied().collect();
    revealed.sort_unstable();

    store.sessions.insert(
        session.doc_key.clone(),
        GuidedProgressEntry {
            solved,
            revealed,
            hints_used: session.hints_used.clone(),
        },
    );

    if let Ok(json) = serde_json::to_string_pretty(&store) {
        let _ = fs::write(path, json);
    }
}

/// Generate a progressive, HTB-style Guided Mode session directly from any writeup or guide.
pub fn generate_guided_session(doc: &Document) -> GuidedSession {
    let md = &doc.normalized;
    let code_blocks = extract_code_blocks(md);
    let sections = split_markdown_sections(md);

    let mut steps: Vec<GuidedStep> = Vec::new();
    let mut used_answers: HashSet<String> = HashSet::new();

    // -------------------------------------------------------------------------
    // Phase 1: Reconnaissance (Ports, Services, Hostnames / VHosts)
    // -------------------------------------------------------------------------
    let ports = extract_open_ports(md);
    if !ports.is_empty() {
        let port_nums: Vec<String> = ports.iter().map(|(p, _, _)| p.clone()).collect();
        let canonical = port_nums.join(", ");
        let mut accepted = vec![canonical.clone(), port_nums.join(" "), port_nums.len().to_string()];
        // Also accept the primary non-SSH port or sorted port list
        for p in &port_nums {
            if p != "22" {
                accepted.push(p.clone());
            }
        }
        let nmap_cmd = find_matching_command(&code_blocks, &["nmap", "rustscan", "masscan"]);
        let mask = mask_answer(&canonical);
        steps.push(GuidedStep {
            phase: "Phase 1 · Recon".to_string(),
            prompt: format!(
                "Run an initial port scan against the target. What open TCP/UDP port(s) do you discover? (Found {} open port{})",
                port_nums.len(),
                if port_nums.len() == 1 { "" } else { "s" }
            ),
            canonical_answer: canonical.clone(),
            accepted_answers: accepted,
            answer_mask: mask.clone(),
            hints: [
                "Start with a fast full-port TCP scan (`nmap -p- --min-rate 1000 <HOST>`) before running version scripts.".to_string(),
                format!("Expected format: {mask} (comma- or space-separated port numbers)."),
                format!("Total open ports in scan output: {}. Look closely at standard web/remote ports.", port_nums.len()),
            ],
            explanation: format!(
                "Enumerating all open ports first ({canonical}) maps the entire external attack surface before diving into any single service."
            ),
            reference_cmd: nmap_cmd,
            points: 100,
        });
        for p in &port_nums {
            used_answers.insert(normalize_token(p));
        }

        // Ask about the most interesting non-SSH service discovered on a port
        if let Some((port, svc, ver)) = ports
            .iter()
            .find(|(p, s, _)| p != "22" && !s.is_empty())
            .or_else(|| ports.first())
        {
            let mut accepted = vec![svc.clone()];
            if !ver.is_empty() {
                accepted.push(format!("{svc} {ver}"));
                if let Some(first_word) = ver.split_whitespace().next() {
                    if first_word.len() >= 3 {
                        accepted.push(first_word.to_string());
                    }
                }
            }
            if svc.contains("http") {
                accepted.push("http".to_string());
                accepted.push("web".to_string());
            }
            if svc == "microsoft-ds" || svc == "netbios-ssn" {
                accepted.push("smb".to_string());
            }
            let mask = mask_answer(svc);
            steps.push(GuidedStep {
                phase: "Phase 1 · Recon".to_string(),
                prompt: format!(
                    "Run service/version enumeration (`-sC -sV`) on port {port}. What service is listening on port {port}?"
                ),
                canonical_answer: if ver.is_empty() {
                    svc.clone()
                } else {
                    format!("{svc} ({ver})")
                },
                accepted_answers: accepted,
                answer_mask: mask.clone(),
                hints: [
                    format!("Probe port {port} specifically with `nmap -sC -sV -p {port} <HOST>` and inspect the banner."),
                    format!("Service name format: {mask}"),
                    format!("Check the protocol/banner returned on port {port} — does it serve web, files, auth, or a database?"),
                ],
                explanation: format!(
                    "Identifying the exact service on port {port} ({svc}) determines which enumeration methodology and wordlist to run next."
                ),
                reference_cmd: find_matching_command(&code_blocks, &["-sV", "-sC", "nmap"]),
                points: 100,
            });
            used_answers.insert(normalize_token(svc));
        }
    }

    // Hostname / Virtual Host discovery
    if let Some(vhost) = extract_target_hostname(md) {
        let mask = mask_answer(&vhost);
        let mut accepted = vec![vhost.clone()];
        if let Some(base) = vhost.split('.').next() {
            if base.len() >= 3 {
                accepted.push(base.to_string());
            }
        }
        steps.push(GuidedStep {
            phase: "Phase 1 · Recon".to_string(),
            prompt: "Inspect HTTP redirects, TLS certificates, or vhost fuzzing results. What hostname / domain should be added to `/etc/hosts`?".to_string(),
            canonical_answer: vhost.clone(),
            accepted_answers: accepted,
            answer_mask: mask.clone(),
            hints: [
                "Check `curl -i http://<HOST>` for a `Location:` redirect header, or fuzz `Host: FUZZ.<domain>` with `ffuf`.".to_string(),
                format!("Hostname format: {mask}"),
                format!("Ends with `.{}` — map it to `<HOST>` in `/etc/hosts` to reach the real virtual host.", vhost.rsplit('.').next().unwrap_or("htb")),
            ],
            explanation: format!(
                "Name-based virtual hosting routes requests by the `Host` header. Adding `{vhost}` to `/etc/hosts` unlocks hidden web apps or subdomains."
            ),
            reference_cmd: find_matching_command(&code_blocks, &["/etc/hosts", "ffuf", "gobuster", "curl"]),
            points: 100,
        });
        used_answers.insert(normalize_token(&vhost));
    }

    // -------------------------------------------------------------------------
    // Phase 2: Enumeration & Tech Stack / Artifact Discovery
    // -------------------------------------------------------------------------
    let techs = extract_technologies(md);
    if !techs.is_empty() {
        let primary = techs[0].clone();
        let accepted = techs.clone();
        let mask = mask_answer(&primary);
        steps.push(GuidedStep {
            phase: "Phase 2 · Enumeration".to_string(),
            prompt: "Fingerprint the application, stack, or challenge artifact. What key technology, framework, or platform is running?".to_string(),
            canonical_answer: techs.iter().take(3).cloned().collect::<Vec<_>>().join(" / "),
            accepted_answers: accepted,
            answer_mask: mask.clone(),
            hints: [
                "Inspect HTTP headers (`Server`, `X-Powered-By`), page source, cookies, or run `whatweb` / `wappalyzer` / `file`.".to_string(),
                format!("Primary stack format: {mask}"),
                redact_context_snippet(md, &primary),
            ],
            explanation: format!(
                "Knowing the exact technology stack ({}) narrows your search to version-specific CVEs, default configs, and framework pitfalls.",
                techs.iter().take(3).cloned().collect::<Vec<_>>().join(", ")
            ),
            reference_cmd: find_matching_command(&code_blocks, &["whatweb", "curl", "ffuf", "gobuster", "feroxbuster", "nikto", "file"]),
            points: 100,
        });
        for t in &techs {
            used_answers.insert(normalize_token(t));
        }
    }

    // Interesting endpoint / path / artifact file
    if let Some(endpoint) = extract_interesting_endpoint(md) {
        let clean_no_slash = endpoint.trim_start_matches('/').to_string();
        let mut accepted = vec![endpoint.clone(), clean_no_slash.clone()];
        if let Some(last_seg) = clean_no_slash.rsplit('/').next() {
            if last_seg.len() >= 3 {
                accepted.push(last_seg.to_string());
            }
        }
        let mask = mask_answer(&endpoint);
        steps.push(GuidedStep {
            phase: "Phase 2 · Enumeration".to_string(),
            prompt: "Fuzz directories, inspect source/comments, or enumerate shares. What interesting endpoint or file path reveals the next clue?".to_string(),
            canonical_answer: endpoint.clone(),
            accepted_answers: accepted,
            answer_mask: mask.clone(),
            hints: [
                "Use directory/file fuzzing (`ffuf`, `feroxbuster`, `gobuster`) and inspect HTML/JS source, `robots.txt`, or SMB/FTP shares.".to_string(),
                format!("Path format: {mask}"),
                redact_context_snippet(md, &endpoint),
            ],
            explanation: format!(
                "Discovering `{endpoint}` exposes functionality or sensitive data that isn't linked from the landing page."
            ),
            reference_cmd: find_matching_command(&code_blocks, &["ffuf", "gobuster", "feroxbuster", "dirsearch", "curl", "smbclient"]),
            points: 100,
        });
        used_answers.insert(normalize_token(&endpoint));
    }

    // -------------------------------------------------------------------------
    // Phase 3: Vulnerability & Foothold (CVE + Attack Technique)
    // -------------------------------------------------------------------------
    let cves = extract_cves(md);
    if let Some(cve) = cves.first() {
        let short = cve.strip_prefix("CVE-").unwrap_or(cve).to_string();
        let mask = mask_answer(cve);
        steps.push(GuidedStep {
            phase: "Phase 3 · Foothold".to_string(),
            prompt: "Cross-reference the discovered software version against known advisories. Which CVE affects this target?".to_string(),
            canonical_answer: cve.clone(),
            accepted_answers: vec![cve.clone(), short],
            answer_mask: mask.clone(),
            hints: [
                "Search the exact software name + version using `searchsploit`, NVD, or `chtsht` live search.".to_string(),
                format!("Identifier format: {mask}"),
                redact_context_snippet(md, cve),
            ],
            explanation: format!(
                "{cve} is the specific vulnerability leveraged here. Always verify the exact affected version range and understand the root cause before running a PoC."
            ),
            reference_cmd: find_matching_command(&code_blocks, &["python", "curl", "exploit", "poc", "msf"]),
            points: 120,
        });
        used_answers.insert(normalize_token(cve));
    }

    let vulns = extract_vulnerabilities(md);
    if let Some((vuln_name, aliases)) = vulns.first() {
        if !used_answers.contains(&normalize_token(vuln_name)) {
            let mut accepted = vec![vuln_name.clone()];
            accepted.extend(aliases.iter().cloned());
            let mask = mask_answer(vuln_name);
            steps.push(GuidedStep {
                phase: "Phase 3 · Foothold".to_string(),
                prompt: "Analyze how user input or authentication is handled. What vulnerability class or exploitation technique grants the breakthrough?".to_string(),
                canonical_answer: vuln_name.clone(),
                accepted_answers: accepted,
                answer_mask: mask.clone(),
                hints: [
                    "Test every trust boundary: inputs, file uploads, redirects, auth tokens, serialization, or Kerberos/AD delegations.".to_string(),
                    format!("Technique format: {mask}"),
                    redact_context_snippet(md, vuln_name),
                ],
                explanation: format!(
                    "Recognizing `{vuln_name}` from symptoms (error messages, behavior diffs, or misconfigurations) is the core skill that transfers across every lab and real engagement."
                ),
                reference_cmd: find_matching_command(&code_blocks, &["sqlmap", "curl", "python", "impacket", "certipy", "nc", "bash"]),
                points: 120,
            });
            used_answers.insert(normalize_token(vuln_name));
        }
    }

    // -------------------------------------------------------------------------
    // Phase 4: Privilege Escalation / Post-Exploitation
    // -------------------------------------------------------------------------
    if let Some((privesc_name, aliases, privesc_ctx, privesc_cmd)) =
        extract_privesc_vector(&sections, &code_blocks)
    {
        if !used_answers.contains(&normalize_token(&privesc_name)) {
            let mut accepted = vec![privesc_name.clone()];
            accepted.extend(aliases);
            let mask = mask_answer(&privesc_name);
            steps.push(GuidedStep {
                phase: "Phase 4 · PrivEsc".to_string(),
                prompt: "Once you have initial access, enumerate local permissions, processes, and binaries (`id`, `sudo -l`, SUID, AD ACLs). What vector enables Privilege Escalation?".to_string(),
                canonical_answer: privesc_name.clone(),
                accepted_answers: accepted,
                answer_mask: mask.clone(),
                hints: [
                    "Check `sudo -l`, SUID binaries, cron jobs, running internal services (`ss -tulpn`), capabilities, or Windows `whoami /priv` / BloodHound.".to_string(),
                    format!("Vector format: {mask}"),
                    redact_context_snippet(&privesc_ctx, &privesc_name),
                ],
                explanation: format!(
                    "Privilege escalation via `{privesc_name}` demonstrates why systematic post-exploitation enumeration beats guessing."
                ),
                reference_cmd: privesc_cmd,
                points: 120,
            });
            used_answers.insert(normalize_token(&privesc_name));
        }
    }

    // -------------------------------------------------------------------------
    // Phase 5: Tooling & Section-by-Section Active Recall (ensures rich coverage on EVERY doc!)
    // -------------------------------------------------------------------------
    let tools = extract_key_tools(md, &code_blocks);
    if !tools.is_empty() && steps.len() < 7 {
        let unused_tools: Vec<String> = tools
            .into_iter()
            .filter(|t| !used_answers.contains(&normalize_token(t)))
            .collect();
        if !unused_tools.is_empty() {
            let primary = unused_tools[0].clone();
            let mask = mask_answer(&primary);
            steps.push(GuidedStep {
                phase: "Phase 5 · Tooling".to_string(),
                prompt: "Which key CLI tool or utility is used to automate analysis, cracking, or exploitation in this challenge?".to_string(),
                canonical_answer: unused_tools.iter().take(3).cloned().collect::<Vec<_>>().join(" / "),
                accepted_answers: unused_tools.clone(),
                answer_mask: mask.clone(),
                hints: [
                    "Think about the standard Linux/pentest/CTF utility suited for this phase (scanning, cracking, reversing, forensics, or AD).".to_string(),
                    format!("Tool format: {mask}"),
                    redact_context_snippet(md, &primary),
                ],
                explanation: format!(
                    "Knowing when to reach for `{primary}` (and how to read its output) speeds up every future challenge."
                ),
                reference_cmd: find_matching_command(&code_blocks, &[primary.as_str()]),
                points: 100,
            });
            for t in &unused_tools {
                used_answers.insert(normalize_token(t));
            }
        }
    }

    // Add section-derived active recall checkpoints until we have a rich 5-8 step walkthrough
    for (heading, body) in &sections {
        if steps.len() >= 8 {
            break;
        }
        let h_lower = heading.to_ascii_lowercase();
        if h_lower.contains("table of contents")
            || h_lower.contains("summary")
            || h_lower.contains("reference")
            || h_lower.contains("top comments")
            || body.trim().len() < 40
        {
            continue;
        }
        if let Some((answer, aliases, cmd)) = extract_section_checkpoint(body, &used_answers) {
            let mask = mask_answer(&answer);
            let mut accepted = vec![answer.clone()];
            accepted.extend(aliases);
            steps.push(GuidedStep {
                phase: format!("Checkpoint · {}", truncate_chars(heading, 24)),
                prompt: format!(
                    "In the `{heading}` stage, what key command, artifact, or concept unlocks the next step?"
                ),
                canonical_answer: answer.clone(),
                accepted_answers: accepted,
                answer_mask: mask.clone(),
                hints: [
                    format!("Focus on what you need to inspect or execute during `{heading}`."),
                    format!("Expected term format: {mask}"),
                    redact_context_snippet(body, &answer),
                ],
                explanation: format!(
                    "In `{heading}`, `{answer}` is the pivotal piece that connects observation to action."
                ),
                reference_cmd: cmd,
                points: 100,
            });
            used_answers.insert(normalize_token(&answer));
        }
    }

    // Safety guarantee: even on a very short stub doc, always provide at least 2 useful methodology steps
    if steps.is_empty() {
        let title_kw = doc
            .title
            .split(|c: char| !c.is_alphanumeric())
            .find(|w| w.len() >= 4)
            .unwrap_or("recon")
            .to_string();
        let mask = mask_answer(&title_kw);
        steps.push(GuidedStep {
            phase: "Phase 1 · Recon".to_string(),
            prompt: "This document is a short stub or external pointer. What core topic/keyword are you investigating? (Tip: open the full writeup via click/`o` or Web Live to unlock deep questions!)".to_string(),
            canonical_answer: title_kw.clone(),
            accepted_answers: vec![title_kw.clone(), doc.title.clone()],
            answer_mask: mask.clone(),
            hints: [
                "Look at the challenge title and fetch the full writeup first for rich step-by-step checkpoints.".to_string(),
                format!("Format: {mask}"),
                format!("Related repo/category: {} [{}]", doc.repo, doc.category),
            ],
            explanation: "For full multi-phase Guided Mode questions (ports, tech stack, CVEs, exploitation, and privesc), launch Guided Mode (`G`) on a full writeup from 0xdf, HackTricks, PayloadsAllTheThings, or any fetched Web Live writeup.".to_string(),
            reference_cmd: code_blocks.first().map(|b| b.raw_code.clone()),
            points: 100,
        });
    }

    GuidedSession {
        doc_key: if !doc.filepath.is_empty() {
            doc.filepath.clone()
        } else {
            doc.title.clone()
        },
        title: doc.title.clone(),
        source_repo: doc.repo.clone(),
        steps,
        current: 0,
        solved: HashSet::new(),
        revealed: HashSet::new(),
        hints_used: HashMap::new(),
        input: String::new(),
        feedback: None,
    }
}

/// Verify a user's answer with smart normalization, alias support, and unordered port-list matching.
pub fn verify_answer(attempt: &str, accepted: &[String]) -> bool {
    let norm_attempt = normalize_token(attempt);
    if norm_attempt.is_empty() {
        return false;
    }

    // Exact or substring-clean match against accepted answers
    for target in accepted {
        let norm_target = normalize_token(target);
        if norm_target.is_empty() {
            continue;
        }
        if norm_attempt == norm_target {
            return true;
        }
        // Accept unordered comma/space-separated port sets (e.g. "80, 22" == "22, 80")
        let attempt_parts: BTreeSet<&str> = attempt
            .split(|c: char| c == ',' || c.is_whitespace() || c == '/')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let target_parts: BTreeSet<&str> = target
            .split(|c: char| c == ',' || c.is_whitespace() || c == '/')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if attempt_parts.len() >= 2 && attempt_parts == target_parts {
            return true;
        }
    }

    false
}

fn normalize_token(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '.' | '/' | '-' | '_'))
        .flat_map(char::to_lowercase)
        .collect::<String>()
        .trim_matches(|c| matches!(c, '/' | '.' | '-' | '_'))
        .to_string()
}

fn mask_answer(answer: &str) -> String {
    answer
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() {
                '*'
            } else {
                ch
            }
        })
        .collect()
}

fn redact_context_snippet(text: &str, secret: &str) -> String {
    let lower_text = text.to_ascii_lowercase();
    let lower_secret = secret.to_ascii_lowercase();
    if let Some(pos) = lower_text.find(&lower_secret) {
        let start = floor_char_boundary(text, pos.saturating_sub(55));
        let end = ceil_char_boundary(text, (pos + secret.len() + 65).min(text.len()));
        let raw_slice = text[start..end].replace(['\r', '\n'], " ");
        let redacted = case_insensitive_replace(&raw_slice, secret, "[REDACTED]");
        format!("Context clue: …{}…", redacted.trim())
    } else {
        "Inspect the output carefully and check version banners, endpoints, or error messages."
            .to_string()
    }
}

fn case_insensitive_replace(haystack: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return haystack.to_string();
    }
    let lower_h = haystack.to_ascii_lowercase();
    let lower_n = needle.to_ascii_lowercase();
    if lower_h.len() != haystack.len() {
        return haystack.to_string();
    }
    let mut out = String::with_capacity(haystack.len());
    let mut pos = 0usize;
    while let Some(rel) = lower_h[pos..].find(&lower_n) {
        let abs = pos + rel;
        out.push_str(&haystack[pos..abs]);
        out.push_str(replacement);
        pos = abs + needle.len();
    }
    out.push_str(&haystack[pos..]);
    out
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn ceil_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

fn truncate_chars(s: &str, max_len: usize) -> String {
    let mut out: String = s.chars().take(max_len).collect();
    if s.chars().count() > max_len {
        out.push('…');
    }
    out
}

fn split_markdown_sections(md: &str) -> Vec<(String, String)> {
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut cur_heading = String::new();
    let mut cur_body = String::new();
    let mut in_fence = false;

    for line in md.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
        }
        if !in_fence && (trimmed.starts_with("## ") || trimmed.starts_with("### ")) {
            if !cur_heading.is_empty() {
                sections.push((cur_heading.clone(), cur_body.clone()));
            }
            cur_heading = trimmed.trim_start_matches('#').trim().to_string();
            cur_body.clear();
        } else {
            cur_body.push_str(line);
            cur_body.push('\n');
        }
    }
    if !cur_heading.is_empty() {
        sections.push((cur_heading, cur_body));
    }
    sections
}

/// Extract `(port, service, version)` tuples from nmap-style lines like `80/tcp open http nginx 1.18`.
fn extract_open_ports(md: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in md.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 3 {
            continue;
        }
        let Some((port_str, proto)) = parts[0].split_once('/') else {
            continue;
        };
        if !(proto.eq_ignore_ascii_case("tcp") || proto.eq_ignore_ascii_case("udp")) {
            continue;
        }
        if !port_str.chars().all(|c| c.is_ascii_digit()) || port_str.is_empty() || port_str.len() > 5
        {
            continue;
        }
        if !parts[1].eq_ignore_ascii_case("open") {
            continue;
        }
        if !seen.insert(port_str.to_string()) {
            continue;
        }
        let service = parts[2].trim_end_matches('?').to_string();
        let version = if parts.len() > 3 {
            parts[3..].join(" ").chars().take(40).collect()
        } else {
            String::new()
        };
        out.push((port_str.to_string(), service, version));
        if out.len() >= 8 {
            break;
        }
    }
    out
}

/// Extract lab/target hostnames like `editorial.htb`, `dc01.corp.local`, `target.thm`.
fn extract_target_hostname(md: &str) -> Option<String> {
    let tlds = [".htb", ".thm", ".vl", ".local", ".ctf", ".lab", ".internal"];
    for token in md.split(|c: char| {
        c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | ',' | ';')
    }) {
        let clean = token
            .trim_start_matches("http://")
            .trim_start_matches("https://")
            .split(['/', ':', '?'])
            .next()
            .unwrap_or("")
            .trim_matches('.');
        let lower = clean.to_ascii_lowercase();
        if lower.len() >= 5
            && lower.len() <= 64
            && !lower.contains("fuzz")
            && !lower.starts_with("example.")
            && tlds.iter().any(|tld| lower.ends_with(tld))
            && lower
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        {
            return Some(clean.to_string());
        }
    }
    None
}

fn extract_technologies(md: &str) -> Vec<String> {
    let lower = md.to_ascii_lowercase();
    let catalog: &[(&str, &str)] = &[
        ("wordpress", "WordPress"),
        ("joomla", "Joomla"),
        ("drupal", "Drupal"),
        ("flask", "Flask"),
        ("jinja2", "Jinja2"),
        ("django", "Django"),
        ("fastapi", "FastAPI"),
        ("werkzeug", "Werkzeug"),
        ("express", "Express"),
        ("node.js", "Node.js"),
        ("next.js", "Next.js"),
        ("laravel", "Laravel"),
        ("symfony", "Symfony"),
        ("spring boot", "Spring Boot"),
        ("tomcat", "Apache Tomcat"),
        ("jenkins", "Jenkins"),
        ("gitlab", "GitLab"),
        ("gitea", "Gitea"),
        ("grafana", "Grafana"),
        ("minio", "MinIO"),
        ("cacti", "Cacti"),
        ("zabbix", "Zabbix"),
        ("splunk", "Splunk"),
        ("moodle", "Moodle"),
        ("nextcloud", "Nextcloud"),
        ("owncloud", "OwnCloud"),
        ("graphql", "GraphQL"),
        ("active directory", "Active Directory"),
        ("kerberos", "Kerberos"),
        ("postgresql", "PostgreSQL"),
        ("mongodb", "MongoDB"),
        ("mysql", "MySQL"),
        ("redis", "Redis"),
        ("sqlite", "SQLite"),
        ("nginx", "Nginx"),
        ("apache", "Apache"),
        ("pytorch", "PyTorch"),
        ("docker", "Docker"),
        ("kubernetes", "Kubernetes"),
        ("vba", "VBA Macros"),
        ("php", "PHP"),
    ];
    let mut found = Vec::new();
    for &(needle, label) in catalog {
        if contains_word(&lower, needle) {
            found.push(label.to_string());
            if found.len() >= 5 {
                break;
            }
        }
    }
    found
}

fn extract_interesting_endpoint(md: &str) -> Option<String> {
    let ignored_prefixes = [
        "/usr/", "/etc/", "/var/", "/bin/", "/sbin/", "/tmp/", "/dev/", "/proc/", "/home/",
        "/root/", "/opt/", "/lib/", "/sys/", "/mnt/", "/run/",
    ];
    for token in md.split(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '<' | '>' | ',')
    }) {
        let candidate = token
            .strip_prefix("http://")
            .or_else(|| token.strip_prefix("https://"))
            .and_then(|rest| rest.find('/').map(|i| &rest[i..]))
            .unwrap_or(token);
        if !candidate.starts_with('/') || candidate.len() < 4 || candidate.len() > 48 {
            continue;
        }
        let clean = candidate.split(['?', '#']).next().unwrap_or(candidate);
        if clean.len() < 4 || clean == "/etc/hosts" {
            continue;
        }
        let lower = clean.to_ascii_lowercase();
        if ignored_prefixes.iter().any(|p| lower.starts_with(p)) {
            continue;
        }
        if lower.ends_with(".png")
            || lower.ends_with(".jpg")
            || lower.ends_with(".jpeg")
            || lower.ends_with(".gif")
            || lower.ends_with(".svg")
            || lower.ends_with(".css")
            || lower.ends_with(".ico")
        {
            continue;
        }
        if clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.'))
        {
            return Some(clean.to_string());
        }
    }
    None
}

fn extract_cves(md: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = md.as_bytes();
    let mut i = 0usize;
    while i + 10 < bytes.len() {
        if bytes[i..].len() >= 4
            && bytes[i..i + 4].eq_ignore_ascii_case(b"CVE-")
        {
            let mut end = i + 4;
            let mut dashes = 0usize;
            while end < bytes.len() {
                let b = bytes[end];
                if b.is_ascii_digit() {
                    end += 1;
                } else if b == b'-' && dashes == 0 {
                    dashes += 1;
                    end += 1;
                } else {
                    break;
                }
            }
            if dashes == 1 && end - i >= 13 {
                let cve = md[i..end].to_ascii_uppercase();
                if !out.contains(&cve) {
                    out.push(cve);
                }
            }
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

fn extract_vulnerabilities(md: &str) -> Vec<(String, Vec<String>)> {
    let lower = md.to_ascii_lowercase();
    let catalog: &[(&str, &str, &[&str])] = &[
        ("sql injection", "SQL Injection", &["sqli", "sql"]),
        ("sqli", "SQL Injection", &["sqli", "sql"]),
        ("server-side template injection", "SSTI", &["template injection", "server side template injection"]),
        ("ssti", "SSTI", &["template injection", "server side template injection"]),
        ("ssrf", "SSRF", &["server side request forgery", "server-side request forgery"]),
        ("local file inclusion", "LFI", &["local file inclusion", "file inclusion", "path traversal"]),
        ("path traversal", "Path Traversal", &["directory traversal", "lfi"]),
        ("command injection", "Command Injection", &["cmdi", "os command injection", "rce"]),
        ("deserialization", "Insecure Deserialization", &["deserialization", "pickle", "ysoserial"]),
        ("xxe", "XXE", &["xml external entity"]),
        ("kerberoast", "Kerberoasting", &["kerberoast", "spn", "tgs"]),
        ("as-rep", "AS-REP Roasting", &["asrep", "asreproast"]),
        ("adcs", "ADCS Abuse", &["adcs", "certipy", "esc1", "esc8"]),
        ("shadow credentials", "Shadow Credentials", &["pywhisker", "certipy"]),
        ("dcsync", "DCSync", &["secretsdump", "mimikatz"]),
        ("pass-the-hash", "Pass-the-Hash", &["pth", "pass the hash"]),
        ("ntlm relay", "NTLM Relay", &["ntlmrelayx", "responder"]),
        ("idor", "IDOR", &["bola", "insecure direct object reference"]),
        ("jwt", "JWT Abuse", &["json web token", "jwt"]),
        ("xss", "XSS", &["cross site scripting", "cross-site scripting"]),
        ("buffer overflow", "Buffer Overflow", &["bof", "rop", "stack overflow"]),
        ("format string", "Format String", &["printf", "fmtstr"]),
        ("zip slip", "Zip Slip", &["path traversal"]),
        ("file upload", "Unrestricted File Upload", &["file upload", "webshell"]),
        ("macro", "Malicious Macro", &["vba", "oledump", "olevba", "maldoc"]),
        ("prototype pollution", "Prototype Pollution", &["__proto__"]),
        ("race condition", "Race Condition", &["toctou"]),
    ];

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for &(needle, label, aliases) in catalog {
        if contains_word(&lower, needle) && seen.insert(label) {
            out.push((
                label.to_string(),
                aliases.iter().map(|s| (*s).to_string()).collect(),
            ));
        }
    }
    out
}

fn extract_privesc_vector(
    sections: &[(String, String)],
    code_blocks: &[crate::core::models::CodeBlock],
) -> Option<(String, Vec<String>, String, Option<String>)> {
    let privesc_body: String = sections
        .iter()
        .filter(|(h, _)| {
            let hl = h.to_ascii_lowercase();
            hl.contains("root")
                || hl.contains("privesc")
                || hl.contains("priv")
                || hl.contains("escalat")
                || hl.contains("system")
                || hl.contains("domain admin")
                || hl.contains("post")
        })
        .map(|(_, b)| b.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    if privesc_body.trim().is_empty() {
        return None;
    }

    let lower = privesc_body.to_ascii_lowercase();
    let vectors: &[(&str, &str, &[&str])] = &[
        ("sudo -l", "sudo misconfiguration", &["sudo", "gtfobins", "sudoers"]),
        ("suid", "SUID binary", &["suid", "setuid", "gtfobins"]),
        ("capabilities", "Linux capabilities", &["cap_setuid", "getcap", "capabilities"]),
        ("cron", "Cron job abuse", &["cron", "crontab", "pspy"]),
        ("seimpersonate", "SeImpersonatePrivilege", &["potato", "godpotato", "printspoofer", "juicypotato"]),
        ("dcsync", "DCSync", &["secretsdump", "dcsync"]),
        ("adcs", "ADCS / Certificate abuse", &["adcs", "certipy", "esc1", "esc4", "esc8"]),
        ("rbcd", "RBCD", &["resource-based constrained delegation", "rbcd"]),
        ("gmsa", "gMSA password read", &["gmsa", "gmsadumper"]),
        ("docker", "Docker group breakout", &["docker", "container escape"]),
        ("lxd", "LXD/LXC container escape", &["lxd", "lxc"]),
        ("kernel", "Kernel exploit", &["kernel", "dirtypipe", "dirtycow"]),
        ("path hijack", "PATH hijacking", &["path", "hijack"]),
        ("wildcard", "Wildcard injection", &["wildcard", "tar"]),
        ("writedacl", "WriteDACL / ACL abuse", &["writedacl", "genericall", "acl", "bloodhound"]),
    ];

    for &(needle, label, aliases) in vectors {
        if lower.contains(needle) {
            let cmd = find_matching_command(code_blocks, &[needle, "sudo", "certipy", "secretsdump", "find /"]);
            return Some((
                label.to_string(),
                aliases.iter().map(|s| (*s).to_string()).collect(),
                privesc_body,
                cmd,
            ));
        }
    }
    None
}

fn extract_key_tools(md: &str, code_blocks: &[crate::core::models::CodeBlock]) -> Vec<String> {
    let mut combined = md.to_ascii_lowercase();
    for b in code_blocks {
        combined.push('\n');
        combined.push_str(&b.raw_code.to_ascii_lowercase());
    }
    let tools = [
        "ffuf", "gobuster", "feroxbuster", "sqlmap", "netexec", "crackmapexec", "impacket",
        "bloodhound", "certipy", "evil-winrm", "smbclient", "hashcat", "john", "hydra",
        "chisel", "ligolo", "linpeas", "winpeas", "pspy", "gdb", "ghidra", "radare2",
        "pwntools", "tshark", "wireshark", "volatility", "oledump", "olevba", "exiftool",
        "steghide", "binwalk", "zsteg", "wpscan", "nikto", "nuclei", "nmap",
    ];
    let mut found = Vec::new();
    for &t in &tools {
        if contains_word(&combined, t) {
            found.push(t.to_string());
        }
    }
    found
}

fn extract_section_checkpoint(
    body: &str,
    used: &HashSet<String>,
) -> Option<(String, Vec<String>, Option<String>)> {
    let blocks = extract_code_blocks(body);
    // Prefer the first distinctive command binary in this section's code blocks
    let ignored_cmds = [
        "cd", "ls", "cat", "echo", "mkdir", "rm", "cp", "mv", "export", "chmod", "pwd", "id",
        "whoami", "exit", "clear", "true", "false", "if", "for", "while", "import", "from", "def",
    ];
    for block in &blocks {
        for line in block.raw_code.lines() {
            let trimmed = line.trim().trim_start_matches('$').trim_start_matches('#').trim();
            let first = trimmed.split_whitespace().next().unwrap_or("");
            let bin = first.rsplit('/').next().unwrap_or(first);
            let clean = bin.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_');
            if clean.len() >= 3
                && clean.len() <= 24
                && clean.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && !ignored_cmds.contains(&clean.to_ascii_lowercase().as_str())
                && !used.contains(&normalize_token(clean))
            {
                return Some((clean.to_string(), Vec::new(), Some(block.raw_code.clone())));
            }
        }
    }

    // Fallback: inline code token (`...`) inside the section
    let mut rest = body;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        if let Some(stripped) = after.strip_prefix('`') {
            rest = stripped;
            continue;
        }
        let Some(end) = after.find('`') else {
            break;
        };
        let token = after[..end].trim();
        rest = &after[end + 1..];
        if token.len() >= 4
            && token.len() <= 32
            && !token.contains('\n')
            && !token.starts_with("http")
            && !ignored_cmds.contains(&token.to_ascii_lowercase().as_str())
            && !used.contains(&normalize_token(token))
        {
            return Some((token.to_string(), Vec::new(), blocks.first().map(|b| b.raw_code.clone())));
        }
    }

    None
}

fn find_matching_command(
    blocks: &[crate::core::models::CodeBlock],
    keywords: &[&str],
) -> Option<String> {
    for kw in keywords {
        let kw_lower = kw.to_ascii_lowercase();
        for b in blocks {
            if b.raw_code.to_ascii_lowercase().contains(&kw_lower) {
                let first_lines: String = b
                    .raw_code
                    .lines()
                    .take(4)
                    .collect::<Vec<_>>()
                    .join("\n");
                return Some(first_lines);
            }
        }
    }
    None
}

fn contains_word(haystack_lower: &str, needle: &str) -> bool {
    let mut pos = 0usize;
    while let Some(rel) = haystack_lower[pos..].find(needle) {
        let abs = pos + rel;
        let before_ok = abs == 0
            || !haystack_lower.as_bytes()[abs - 1].is_ascii_alphanumeric();
        let after_idx = abs + needle.len();
        let after_ok = after_idx >= haystack_lower.len()
            || !haystack_lower.as_bytes()[after_idx].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        pos = abs + needle.len();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_multiphase_guided_session_from_htb_writeup() {
        let doc = Document {
            id: 1,
            filepath: "/tmp/htb-sample.md".to_string(),
            repo: "0xdf-htb-writeups".to_string(),
            category: "ctf-writeups".to_string(),
            title: "HTB: Editorial".to_string(),
            sha256: String::new(),
            updated_at: 0,
            normalized: r#"# HTB: Editorial

## Recon

```bash
nmap -sC -sV 10.10.11.20
22/tcp open ssh OpenSSH 8.9p1
80/tcp open http nginx 1.18.0
```

Visiting port 80 redirects to `http://editorial.htb`, powered by Flask and Jinja2.

## Enumeration

Fuzzing reveals `/upload-cover` which is vulnerable to SSRF (CVE-2024-12345).

```bash
ffuf -u http://editorial.htb/FUZZ -w wordlist.txt
```

## Privilege Escalation

Checking `sudo -l` reveals a Python script runnable as root.

```bash
sudo -l
```
"#
            .to_string(),
        };

        let mut session = generate_guided_session(&doc);
        assert!(session.steps.len() >= 5);
        assert!(session.steps[0].phase.contains("Recon"));
        assert!(verify_answer("80, 22", &session.steps[0].accepted_answers));
        assert!(verify_answer("22, 80", &session.steps[0].accepted_answers));

        session.input = "22, 80".to_string();
        assert!(session.submit_answer());
        assert_eq!(session.solved_count(), 1);
        assert_eq!(session.score(), 100);
    }
}
