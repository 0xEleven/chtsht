use crate::core::extractor::extract_code_blocks;
use crate::core::models::Document;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;

/// A single investigative checkpoint derived directly from a real section/heading of the document.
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
                "Correct! Review the takeaway below, then press Enter or Tab/↓ for the next section."
            } else {
                "Correct! All sections completed — great work!"
            };
            self.feedback = Some((true, next_msg.to_string()));
            true
        } else {
            self.feedback = Some((
                false,
                "Not quite right — re-check your findings or press Ctrl+H for a hint.".to_string(),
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

    /// Explicitly reveal the active step's answer (later steps remain hidden).
    pub fn reveal_current(&mut self) {
        self.revealed.insert(self.current);
        self.solved.insert(self.current);
        self.input.clear();
        self.feedback = Some((
            true,
            "Answer revealed for this checkpoint. Study the takeaway and move to the next section."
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

/// A real section extracted directly from the document's Markdown headings (or paragraph chunks).
#[derive(Debug, Clone)]
struct DocSection {
    heading: String,
    body: String,
}

/// Generate a document-native, heading-driven Guided Mode session by scanning the document's
/// ACTUAL headings/sections in order and understanding the concrete content inside each section.
pub fn generate_guided_session(doc: &Document) -> GuidedSession {
    let sections = extract_document_sections(&doc.normalized, &doc.title);
    let mut steps: Vec<GuidedStep> = Vec::new();
    let mut used_answers: HashSet<String> = HashSet::new();

    for section in &sections {
        if steps.len() >= 12 {
            break;
        }
        if is_boilerplate_heading(&section.heading) || section.body.trim().len() < 24 {
            continue;
        }
        if let Some(step) = build_step_for_section(section, &mut used_answers) {
            steps.push(step);
        }
    }

    // Fallback for very short pointer/stub documents
    if steps.is_empty() {
        let title_kw = doc
            .title
            .split(|c: char| !c.is_alphanumeric())
            .find(|w| w.len() >= 4)
            .unwrap_or("analysis")
            .to_string();
        let mask = mask_answer(&title_kw);
        steps.push(GuidedStep {
            phase: truncate_chars(&doc.title, 28),
            prompt: "This entry is a short pointer stub. Open a full writeup (or press `G` directly on a Web Live writeup) for rich section-by-section checkpoints. What main topic is this entry about?".to_string(),
            canonical_answer: title_kw.clone(),
            accepted_answers: vec![title_kw, doc.title.clone()],
            answer_mask: mask.clone(),
            hints: [
                "Check the title of this document or launch Guided Mode (`G`) on a full writeup from Web Live.".to_string(),
                format!("Format: {mask}"),
                format!("Source: {} [{}]", doc.repo, doc.category),
            ],
            explanation: "Guided Mode reads every heading and section of a full writeup to build custom step-by-step questions tailored to that exact challenge.".to_string(),
            reference_cmd: extract_code_blocks(&doc.normalized).first().map(|b| b.raw_code.clone()),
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

/// Build one content-aware checkpoint grounded strictly in `section.heading` and `section.body`.
fn build_step_for_section(
    section: &DocSection,
    used_answers: &mut HashSet<String>,
) -> Option<GuidedStep> {
    let heading = section.heading.trim();
    let body = section.body.as_str();
    let phase = truncate_chars(heading, 28);
    let blocks = extract_code_blocks(body);
    let section_cmd = blocks.first().map(|b| {
        b.raw_code
            .lines()
            .take(5)
            .collect::<Vec<_>>()
            .join("\n")
    });
    let takeaway = summarize_section_prose(body, heading);

    // 1. Open ports / scan results INSIDE this specific section
    let ports = extract_open_ports(body);
    if !ports.is_empty() {
        let port_nums: Vec<String> = ports.iter().map(|(p, _, _)| p.clone()).collect();
        let canonical = port_nums.join(", ");
        if !used_answers.contains(&normalize_token(&canonical)) {
            let mut accepted = vec![canonical.clone(), port_nums.join(" "), port_nums.len().to_string()];
            for (p, svc, _) in &ports {
                if p != "22" {
                    accepted.push(p.clone());
                }
                if !svc.is_empty() {
                    accepted.push(svc.clone());
                }
            }
            let mask = mask_answer(&canonical);
            used_answers.insert(normalize_token(&canonical));
            return Some(GuidedStep {
                phase,
                prompt: format!(
                    "[{heading}] Inspect the target's exposed services. Which open port(s) do you find? ({} open)",
                    port_nums.len()
                ),
                canonical_answer: canonical.clone(),
                accepted_answers: accepted,
                answer_mask: mask.clone(),
                hints: [
                    "Run a full port & service scan (`nmap -p-` then `nmap -sC -sV`) against the target.".to_string(),
                    format!("Expected format: {mask} (port numbers, comma- or space-separated)."),
                    redact_context_snippet(body, &port_nums[0]),
                ],
                explanation: takeaway,
                reference_cmd: section_cmd,
                points: 100,
            });
        }
    }

    // 2. Specific CVE discussed INSIDE this section
    for cve in extract_cves(body) {
        if !used_answers.contains(&normalize_token(&cve)) {
            let short = cve.strip_prefix("CVE-").unwrap_or(&cve).to_string();
            let mask = mask_answer(&cve);
            used_answers.insert(normalize_token(&cve));
            return Some(GuidedStep {
                phase,
                prompt: format!(
                    "[{heading}] Which specific CVE is identified or exploited in this stage?"
                ),
                canonical_answer: cve.clone(),
                accepted_answers: vec![cve.clone(), short],
                answer_mask: mask.clone(),
                hints: [
                    "Check the discovered component/version against known advisories or `searchsploit`.".to_string(),
                    format!("Expected format: {mask}"),
                    redact_context_snippet(body, &cve),
                ],
                explanation: takeaway,
                reference_cmd: section_cmd,
                points: 120,
            });
        }
    }

    // 3. Target hostname / vhost discovered INSIDE this section
    if let Some(host) = extract_target_hostname(body) {
        if !used_answers.contains(&normalize_token(&host)) {
            let mut accepted = vec![host.clone()];
            if let Some(first) = host.split('.').next() {
                if first.len() >= 3 {
                    accepted.push(first.to_string());
                }
            }
            let mask = mask_answer(&host);
            used_answers.insert(normalize_token(&host));
            return Some(GuidedStep {
                phase,
                prompt: format!(
                    "[{heading}] What hostname or virtual host domain is discovered here?"
                ),
                canonical_answer: host.clone(),
                accepted_answers: accepted,
                answer_mask: mask.clone(),
                hints: [
                    "Inspect HTTP redirects (`Location:`), TLS certificates, or vhost fuzzing output.".to_string(),
                    format!("Expected format: {mask}"),
                    redact_context_snippet(body, &host),
                ],
                explanation: takeaway,
                reference_cmd: section_cmd,
                points: 100,
            });
        }
    }

    // 4. Concrete endpoint / URL path discovered INSIDE this section
    if let Some(ep) = extract_interesting_endpoint(body) {
        if !used_answers.contains(&normalize_token(&ep)) {
            let no_slash = ep.trim_start_matches('/').to_string();
            let mut accepted = vec![ep.clone(), no_slash.clone()];
            if let Some(last) = no_slash.rsplit('/').next() {
                if last.len() >= 3 {
                    accepted.push(last.to_string());
                }
            }
            let mask = mask_answer(&ep);
            used_answers.insert(normalize_token(&ep));
            return Some(GuidedStep {
                phase,
                prompt: format!(
                    "[{heading}] Which endpoint, route, or file path is uncovered in this stage?"
                ),
                canonical_answer: ep.clone(),
                accepted_answers: accepted,
                answer_mask: mask.clone(),
                hints: [
                    "Inspect directory/route enumeration, page source, network captures, or file listings.".to_string(),
                    format!("Expected format: {mask}"),
                    redact_context_snippet(body, &ep),
                ],
                explanation: takeaway,
                reference_cmd: section_cmd,
                points: 100,
            });
        }
    }

    // 5. Concrete file / artifact / function / symbol referenced in backticks or filenames in THIS section
    if let Some((artifact, aliases)) = extract_section_artifact(body, used_answers) {
        let mut accepted = vec![artifact.clone()];
        accepted.extend(aliases);
        let mask = mask_answer(&artifact);
        used_answers.insert(normalize_token(&artifact));
        return Some(GuidedStep {
            phase,
            prompt: format!(
                "[{heading}] Which specific file, artifact, parameter, or symbol do you inspect or use here?"
            ),
            canonical_answer: artifact.clone(),
            accepted_answers: accepted,
            answer_mask: mask.clone(),
            hints: [
                format!("Focus carefully on the artifacts, files, or identifiers examined during `{heading}`."),
                format!("Expected format: {mask}"),
                redact_context_snippet(body, &artifact),
            ],
            explanation: takeaway,
            reference_cmd: section_cmd,
            points: 100,
        });
    }

    // 6. Concrete vulnerability / technique / crypto / forensics concept discussed in THIS section
    for (concept, aliases) in extract_section_concepts(body) {
        if !used_answers.contains(&normalize_token(&concept)) {
            let mut accepted = vec![concept.clone()];
            accepted.extend(aliases);
            let mask = mask_answer(&concept);
            used_answers.insert(normalize_token(&concept));
            return Some(GuidedStep {
                phase,
                prompt: format!(
                    "[{heading}] What vulnerability, technique, technology, or algorithm is key to this step?"
                ),
                canonical_answer: concept.clone(),
                accepted_answers: accepted,
                answer_mask: mask.clone(),
                hints: [
                    format!("Think about what core technique or technology is being analyzed in `{heading}`."),
                    format!("Expected format: {mask}"),
                    redact_context_snippet(body, &concept),
                ],
                explanation: takeaway,
                reference_cmd: section_cmd,
                points: 110,
            });
        }
    }

    // 7. Concrete CLI tool / command invoked in THIS section's code blocks
    if let Some(tool) = extract_section_command(&blocks, used_answers) {
        let mask = mask_answer(&tool);
        used_answers.insert(normalize_token(&tool));
        return Some(GuidedStep {
            phase,
            prompt: format!(
                "[{heading}] Which tool or command is executed in this stage?"
            ),
            canonical_answer: tool.clone(),
            accepted_answers: vec![tool.clone()],
            answer_mask: mask.clone(),
            hints: [
                format!("Identify the primary command-line tool used to carry out `{heading}`."),
                format!("Expected format: {mask}"),
                redact_context_snippet(body, &tool),
            ],
            explanation: takeaway,
            reference_cmd: section_cmd,
            points: 100,
        });
    }

    None
}

/// Extract ordered sections from the document's REAL headings (`##`, `###`, `####`).
/// Falls back to clean paragraph/code chunks when a document has no headings.
fn extract_document_sections(md: &str, doc_title: &str) -> Vec<DocSection> {
    let mut raw_sections: Vec<(u8, String, String)> = Vec::new();
    let mut cur_level = 0u8;
    let mut cur_heading = String::new();
    let mut cur_body = String::new();
    let mut in_fence = false;

    for line in md.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
        }
        if !in_fence && trimmed.starts_with('#') {
            let hashes = trimmed.chars().take_while(|&c| c == '#').count();
            if (1..=4).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
                let title = trimmed[hashes..].trim().trim_end_matches('#').trim();
                if !title.is_empty() {
                    if !cur_heading.is_empty() {
                        raw_sections.push((cur_level, cur_heading.clone(), cur_body.clone()));
                    }
                    cur_level = hashes as u8;
                    cur_heading = clean_heading_text(title);
                    cur_body.clear();
                    continue;
                }
            }
        }
        cur_body.push_str(line);
        cur_body.push('\n');
    }
    if !cur_heading.is_empty() {
        raw_sections.push((cur_level, cur_heading, cur_body));
    }

    // Drop the top `# Document Title` wrapper if it has subheadings and barely any intro body
    let has_subheadings = raw_sections.iter().any(|(lvl, _, _)| *lvl >= 2);
    let mut out: Vec<DocSection> = Vec::new();
    let mut last_h2 = String::new();

    for (lvl, heading, body) in raw_sections {
        if lvl == 1 && has_subheadings {
            // Keep intro only if it has substantial content (>180 chars) beyond `> Source:` metadata
            let stripped = strip_metadata_lines(&body);
            if stripped.len() >= 180 {
                out.push(DocSection {
                    heading: "Overview & Initial Info".to_string(),
                    body: stripped,
                });
            }
            continue;
        }
        if lvl == 2 {
            last_h2 = heading.clone();
        }
        let clean_body = strip_metadata_lines(&body);
        if clean_body.len() < 24 {
            continue;
        }
        let label = if lvl >= 3 && !last_h2.is_empty() && !heading.eq_ignore_ascii_case(&last_h2) {
            let short_parent = truncate_chars(&last_h2, 14);
            format!("{short_parent} › {heading}")
        } else {
            heading
        };
        out.push(DocSection {
            heading: label,
            body: clean_body,
        });
    }

    // If document had no usable headings, split into logical chunks by blank-line blocks
    if out.is_empty() {
        let stripped = strip_metadata_lines(md);
        let mut chunk = String::new();
        let mut idx = 1usize;
        for para in stripped.split("\n\n") {
            let p = para.trim();
            if p.is_empty() {
                continue;
            }
            if !chunk.is_empty() {
                chunk.push_str("\n\n");
            }
            chunk.push_str(p);
            if chunk.len() >= 320 {
                out.push(DocSection {
                    heading: format!("{} · Part {idx}", truncate_chars(doc_title, 18)),
                    body: std::mem::take(&mut chunk),
                });
                idx += 1;
            }
        }
        if !chunk.trim().is_empty() {
            out.push(DocSection {
                heading: format!("{} · Part {idx}", truncate_chars(doc_title, 18)),
                body: chunk,
            });
        }
    }

    out
}

fn clean_heading_text(raw: &str) -> String {
    // Strip Markdown links `[Text](url)` and inline backticks from headings
    let mut s = raw.replace('`', "");
    while let (Some(lb), Some(rb)) = (s.find('['), s.find("](")) {
        if rb > lb {
            if let Some(rp) = s[rb + 2..].find(')') {
                let text = s[lb + 1..rb].to_string();
                s.replace_range(lb..rb + 2 + rp + 1, &text);
                continue;
            }
        }
        break;
    }
    s.trim().to_string()
}

fn strip_metadata_lines(body: &str) -> String {
    body.lines()
        .filter(|line| {
            let t = line.trim();
            !t.starts_with("> Source:")
                && !t.starts_with("![")
                && !t.starts_with("<img")
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn is_boilerplate_heading(heading: &str) -> bool {
    let lower = heading.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "table of contents"
            | "contents"
            | "summary"
            | "references"
            | "links"
            | "resources"
            | "credits"
            | "acknowledgements"
            | "top comments"
            | "flag"
    ) || lower.starts_with("table of contents")
        || lower.ends_with("› references")
}

/// Synthesize a crisp 1-2 sentence takeaway directly from the section's own prose (never generic boilerplate).
fn summarize_section_prose(body: &str, heading: &str) -> String {
    let mut prose_lines = Vec::new();
    let mut in_fence = false;
    for line in body.lines() {
        let t = line.trim();
        if t.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || t.is_empty() || t.starts_with('|') || t.starts_with("![") {
            continue;
        }
        let clean = t
            .trim_start_matches(['>', '-', '*', '•', ' '])
            .replace("**", "")
            .replace("__", "");
        if clean.len() >= 25 {
            prose_lines.push(clean);
            if prose_lines.len() >= 3 {
                break;
            }
        }
    }
    let joined = prose_lines.join(" ");
    if joined.len() >= 25 {
        truncate_chars(&joined, 260)
    } else {
        format!("Completed checkpoint `{heading}`. Inspect the unlocked command/output above to reinforce this step.")
    }
}

/// Verify a user's answer with smart normalization, alias support, and unordered port-list matching.
pub fn verify_answer(attempt: &str, accepted: &[String]) -> bool {
    let norm_attempt = normalize_token(attempt);
    if norm_attempt.is_empty() {
        return false;
    }

    for target in accepted {
        let norm_target = normalize_token(target);
        if norm_target.is_empty() {
            continue;
        }
        if norm_attempt == norm_target {
            return true;
        }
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
        .map(|ch| if ch.is_alphanumeric() { '*' } else { ch })
        .collect()
}

fn redact_context_snippet(text: &str, secret: &str) -> String {
    let lower_text = text.to_ascii_lowercase();
    let lower_secret = secret.to_ascii_lowercase();
    if let Some(pos) = lower_text.find(&lower_secret) {
        let start = floor_char_boundary(text, pos.saturating_sub(60));
        let end = ceil_char_boundary(text, (pos + secret.len() + 70).min(text.len()));
        let raw_slice = text[start..end].replace(['\r', '\n'], " ");
        let redacted = case_insensitive_replace(&raw_slice, secret, "[REDACTED]");
        format!("…{}…", redacted.trim())
    } else {
        "Re-examine the output, headers, files, or code in this section carefully.".to_string()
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

/// Extract `(port, service, version)` tuples from nmap-style lines in THIS section.
fn extract_open_ports(body: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in body.lines() {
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

fn extract_target_hostname(body: &str) -> Option<String> {
    let tlds = [".htb", ".thm", ".vl", ".local", ".ctf", ".lab", ".internal"];
    for token in body.split(|c: char| {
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

fn extract_interesting_endpoint(body: &str) -> Option<String> {
    let ignored_prefixes = [
        "/usr/", "/etc/", "/var/", "/bin/", "/sbin/", "/tmp/", "/dev/", "/proc/", "/home/",
        "/root/", "/opt/", "/lib/", "/sys/", "/mnt/", "/run/",
    ];
    for token in body.split(|c: char| {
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

fn extract_cves(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = body.as_bytes();
    let mut i = 0usize;
    while i + 10 < bytes.len() {
        if bytes[i..].len() >= 4 && bytes[i..i + 4].eq_ignore_ascii_case(b"CVE-") {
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
                let cve = body[i..end].to_ascii_uppercase();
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

/// Extract a concrete backticked artifact, filename, or symbol from THIS section.
fn extract_section_artifact(body: &str, used: &HashSet<String>) -> Option<(String, Vec<String>)> {
    let ignored = [
        "true", "false", "null", "none", "http", "https", "get", "post", "head", "root", "user",
        "admin", "sudo", "bash", "sh", "cd", "ls", "cat", "echo", "pwd", "id", "whoami", "file",
    ];

    // 1. Prefer inline backticked identifiers (filenames, functions, parameters, flags)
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
        let raw = after[..end].trim();
        rest = &after[end + 1..];

        // Only single-token artifacts/identifiers (not whole sentences or URLs)
        if raw.len() >= 3
            && raw.len() <= 36
            && !raw.contains(char::is_whitespace)
            && !raw.starts_with("http")
            && raw.chars().any(|c| c.is_ascii_alphabetic())
            && !ignored.contains(&raw.to_ascii_lowercase().as_str())
            && !used.contains(&normalize_token(raw))
        {
            let mut aliases = Vec::new();
            if let Some(stem) = raw.strip_suffix("()") {
                aliases.push(stem.to_string());
            }
            if let Some(fname) = raw.rsplit('/').next() {
                if fname != raw && fname.len() >= 3 {
                    aliases.push(fname.to_string());
                }
            }
            return Some((raw.to_string(), aliases));
        }
    }

    // 2. Fallback: explicit challenge/script filenames with recognized extensions
    let exts = [
        ".py", ".php", ".js", ".ps1", ".vba", ".docm", ".xlsm", ".docx", ".pdf", ".pcap", ".pcapng",
        ".zip", ".tar", ".gz", ".elf", ".exe", ".dll", ".so", ".yml", ".yaml", ".json", ".conf",
        ".cfg", ".sql", ".db", ".txt", ".key", ".pem", ".pub", ".sh", ".rb", ".go", ".rs", ".c",
    ];
    for tok in body.split(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '<' | '>' | ',')
    }) {
        let clean = tok.trim_matches(|c: char| matches!(c, '.' | ':' | ';'));
        let lower = clean.to_ascii_lowercase();
        if clean.len() >= 4
            && clean.len() <= 40
            && !lower.starts_with("http")
            && exts.iter().any(|e| lower.ends_with(e))
            && !used.contains(&normalize_token(clean))
        {
            let mut aliases = Vec::new();
            if let Some(fname) = clean.rsplit('/').next() {
                if fname != clean {
                    aliases.push(fname.to_string());
                }
            }
            return Some((clean.to_string(), aliases));
        }
    }

    None
}

/// Extract concrete vulnerabilities, techniques, crypto algorithms, or technologies in THIS section.
fn extract_section_concepts(body: &str) -> Vec<(String, Vec<String>)> {
    let lower = body.to_ascii_lowercase();
    let catalog: &[(&str, &str, &[&str])] = &[
        ("sql injection", "SQL Injection", &["sqli"]),
        ("sqli", "SQL Injection", &["sqli"]),
        ("server-side template injection", "SSTI", &["template injection"]),
        ("ssti", "SSTI", &["template injection"]),
        ("ssrf", "SSRF", &["server side request forgery"]),
        ("local file inclusion", "LFI", &["lfi", "file inclusion"]),
        ("path traversal", "Path Traversal", &["directory traversal", "lfi"]),
        ("command injection", "Command Injection", &["cmdi", "rce"]),
        ("deserialization", "Deserialization", &["pickle", "ysoserial"]),
        ("xxe", "XXE", &["xml external entity"]),
        ("kerberoast", "Kerberoasting", &["kerberoast", "spn", "tgs"]),
        ("as-rep", "AS-REP Roasting", &["asrep", "asreproast"]),
        ("adcs", "ADCS", &["certipy", "esc1", "esc8"]),
        ("shadow credentials", "Shadow Credentials", &["pywhisker"]),
        ("dcsync", "DCSync", &["secretsdump"]),
        ("pass-the-hash", "Pass-the-Hash", &["pth"]),
        ("ntlm relay", "NTLM Relay", &["ntlmrelayx"]),
        ("idor", "IDOR", &["bola"]),
        ("jwt", "JWT", &["json web token"]),
        ("xss", "XSS", &["cross site scripting"]),
        ("buffer overflow", "Buffer Overflow", &["bof", "rop"]),
        ("format string", "Format String", &["fmtstr"]),
        ("return oriented programming", "ROP", &["rop"]),
        ("ret2libc", "ret2libc", &["libc"]),
        ("vba", "VBA Macro", &["macro", "macros", "ole", "olevba", "oledump"]),
        ("oledump", "oledump", &["ole", "vba", "macro"]),
        ("olevba", "olevba", &["ole", "vba", "macro"]),
        ("powershell", "PowerShell", &["ps1", "pwsh"]),
        ("base64", "Base64", &["b64"]),
        ("xor", "XOR", &["xor cipher"]),
        ("rsa", "RSA", &["rsa encryption"]),
        ("aes", "AES", &["aes-cbc", "aes-ecb"]),
        ("padding oracle", "Padding Oracle", &["cbc"]),
        ("suid", "SUID", &["setuid", "gtfobins"]),
        ("sudo -l", "sudo", &["sudoers", "gtfobins"]),
        ("capabilities", "Linux Capabilities", &["cap_setuid", "getcap"]),
        ("cron", "Cron Job", &["crontab", "pspy"]),
        ("seimpersonate", "SeImpersonatePrivilege", &["potato", "printspoofer"]),
        ("docker", "Docker", &["container"]),
        ("wordpress", "WordPress", &["wp"]),
        ("flask", "Flask", &["jinja2", "werkzeug"]),
        ("jinja2", "Jinja2", &["flask", "ssti"]),
        ("django", "Django", &["python"]),
        ("graphql", "GraphQL", &["introspection"]),
        ("redis", "Redis", &[]),
        ("mysql", "MySQL", &["sql"]),
        ("postgresql", "PostgreSQL", &["postgres"]),
        ("smb", "SMB", &["samba", "smbclient"]),
        ("ldap", "LDAP", &["active directory"]),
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

fn extract_section_command(
    blocks: &[crate::core::models::CodeBlock],
    used: &HashSet<String>,
) -> Option<String> {
    let ignored_cmds = [
        "cd", "ls", "cat", "echo", "mkdir", "rm", "cp", "mv", "export", "chmod", "pwd", "id",
        "whoami", "exit", "clear", "true", "false", "if", "for", "while", "import", "from", "def",
        "return", "print", "let", "const", "var", "function", "class",
    ];
    for block in blocks {
        for line in block.raw_code.lines() {
            let trimmed = line
                .trim()
                .trim_start_matches('$')
                .trim_start_matches('#')
                .trim();
            let first = trimmed.split_whitespace().next().unwrap_or("");
            let bin = first.rsplit('/').next().unwrap_or(first);
            let clean = bin.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_');
            if clean.len() >= 3
                && clean.len() <= 24
                && clean.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && !ignored_cmds.contains(&clean.to_ascii_lowercase().as_str())
                && !used.contains(&normalize_token(clean))
            {
                return Some(clean.to_string());
            }
        }
    }
    None
}

fn contains_word(haystack_lower: &str, needle: &str) -> bool {
    let mut pos = 0usize;
    while let Some(rel) = haystack_lower[pos..].find(needle) {
        let abs = pos + rel;
        let before_ok = abs == 0 || !haystack_lower.as_bytes()[abs - 1].is_ascii_alphanumeric();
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
    fn builds_guided_phases_directly_from_document_headings() {
        let doc = Document {
            id: 1,
            filepath: "/tmp/maldoc-ctf.md".to_string(),
            repo: "ctf-notes".to_string(),
            category: "forensics".to_string(),
            title: "Malicious Document Analysis".to_string(),
            sha256: String::new(),
            updated_at: 0,
            normalized: r#"# Malicious Document Analysis

## Inspecting the Office Container

Unzip the `.docm` archive and examine `vbaProject.bin` with `olevba`.

```bash
olevba invoice.docm
```

## Deobfuscating the PowerShell Stage

The macro spawns PowerShell with a Base64 encoded payload stored inside `payload.ps1`.

```bash
base64 -d encoded.txt > payload.ps1
```

## Extracting the C2 Endpoint

Analyzing the decoded script reveals the callback path `/api/checkin`.
"#
            .to_string(),
        };

        let mut session = generate_guided_session(&doc);
        assert_eq!(session.steps.len(), 3);
        assert!(session.steps[0].phase.contains("Inspecting the Office"));
        assert!(session.steps[1].phase.contains("Deobfuscating"));
        assert!(session.steps[2].phase.contains("Extracting the C2"));

        // Verify answering the real section content works
        assert!(verify_answer("/api/checkin", &session.steps[2].accepted_answers));
        session.current = 2;
        session.input = "/api/checkin".to_string();
        assert!(session.submit_answer());
        assert_eq!(session.solved_count(), 1);
    }
}
