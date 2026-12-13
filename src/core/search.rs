use crate::core::models::SearchHit;
use crate::error::Result;
use rusqlite::{params, Connection};
use std::collections::HashMap;

/// Reciprocal Rank Fusion constant (Cormack, Clarke & Buettcher 2009).
pub const RRF_K: f64 = 60.0;

/// Compute the Optimal String Alignment (Damerau-Levenshtein) edit distance between two strings,
/// supporting insertions, deletions, substitutions, and adjacent transpositions (`prvesc` -> `privesc`).
pub fn damerau_levenshtein(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let m = a_chars.len();
    let n = b_chars.len();
    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }

    let mut d = vec![vec![0usize; n + 1]; m + 1];
    for (i, row) in d.iter_mut().enumerate().take(m + 1) {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate().take(n + 1) {
        *cell = j;
    }

    for i in 1..=m {
        for j in 1..=n {
            let cost = usize::from(a_chars[i - 1] != b_chars[j - 1]);
            let mut best = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1
                && j > 1
                && a_chars[i - 1] == b_chars[j - 2]
                && a_chars[i - 2] == b_chars[j - 1]
            {
                best = best.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = best;
        }
    }
    d[m][n]
}

/// Fuse multiple ranked lists of item keys using Reciprocal Rank Fusion:
/// `RRF(d) = sum_r (weight_r / (k + rank_r(d)))`.
pub fn rrf_scores<K: Eq + std::hash::Hash + Clone>(
    ranked_lists: &[(&[K], f64)],
) -> HashMap<K, f64> {
    let mut scores: HashMap<K, f64> = HashMap::new();
    for (list, weight) in ranked_lists {
        for (rank_idx, key) in list.iter().enumerate() {
            let contrib = weight / (RRF_K + (rank_idx as f64) + 1.0);
            *scores.entry(key.clone()).or_insert(0.0) += contrib;
        }
    }
    scores
}

/// Expand common offensive-security / CTF abbreviations & domain concepts into OR-grouped FTS5
/// clauses so searching by technique (e.g. `malicious document`, `sqli`, `privesc`, `adcs`, `stego`)
/// surfaces rich, relevant guides even when authors use alternate terminology.
fn expand_security_alias(token: &str) -> Option<&'static str> {
    match token.to_ascii_lowercase().as_str() {
        "sqli" => Some("(\"sql injection\" OR \"sqli\")"),
        "xss" => Some("(\"cross site scripting\" OR \"xss\")"),
        "privesc" | "pe" => Some("(\"privilege escalation\" OR \"privesc\")"),
        "lfi" => Some("(\"local file inclusion\" OR \"file inclusion\" OR \"lfi\")"),
        "rfi" => Some("(\"remote file inclusion\" OR \"file inclusion\" OR \"rfi\")"),
        "rce" => Some("(\"remote code execution\" OR \"command injection\" OR \"rce\")"),
        "ssrf" => Some("(\"server side request forgery\" OR \"ssrf\")"),
        "ssti" => Some("(\"server side template injection\" OR \"template injection\" OR \"ssti\")"),
        "xxe" => Some("(\"xml external entity\" OR \"xxe\")"),
        "csrf" => Some("(\"cross site request forgery\" OR \"csrf\")"),
        "idor" | "bola" => Some("(\"idor\" OR \"bola\" OR \"insecure direct object\")"),
        "revshell" | "revshells" => Some("(\"reverse shell\" OR \"reverse shells\" OR \"revshell\")"),
        "adcs" => Some("(\"adcs\" OR \"ad cs\" OR \"certificate services\" OR \"certipy\")"),
        "bof" => Some("(\"buffer overflow\" OR \"bof\")"),
        "rop" => Some("(\"return oriented programming\" OR \"rop\")"),
        "jwt" => Some("(\"json web token\" OR \"jwt\")"),
        "cmdi" => Some("(\"command injection\" OR \"cmdi\")"),
        "deser" => Some("(\"deserialization\" OR \"insecure deserialization\")"),
        "maldoc" | "maldocs" => Some("(\"malicious document\" OR \"office\" OR \"macro\" OR \"oledump\" OR \"olevba\" OR \"maldoc\")"),
        "stego" => Some("(\"steganography\" OR \"stego\" OR \"steghide\" OR \"zsteg\" OR \"exiftool\")"),
        "forensics" => Some("(\"forensics\" OR \"volatility\" OR \"pcap\" OR \"wireshark\" OR \"memory\" OR \"autopsy\")"),
        "reversing" | "rev" => Some("(\"reverse engineering\" OR \"reversing\" OR \"ghidra\" OR \"radare2\" OR \"disassembly\")"),
        "pwn" => Some("(\"binary exploitation\" OR \"pwn\" OR \"buffer overflow\" OR \"rop\" OR \"heap\")"),
        "crypto" => Some("(\"cryptography\" OR \"crypto\" OR \"rsa\" OR \"aes\" OR \"cipher\")"),
        "pivot" | "pivoting" => Some("(\"pivoting\" OR \"tunneling\" OR \"chisel\" OR \"ligolo\" OR \"sshuttle\" OR \"proxychains\")"),
        "k8s" => Some("(\"kubernetes\" OR \"k8s\" OR \"kubectl\")"),
        "ad" => Some("(\"active directory\" OR \"kerberos\" OR \"ldap\" OR \"bloodhound\")"),
        "smb" => Some("(\"smb\" OR \"samba\" OR \"smbclient\" OR \"netexec\" OR \"crackmapexec\")"),
        "kerberoast" | "kerberoasting" => Some("(\"kerberoast\" OR \"kerberoasting\" OR \"spn\" OR \"getuserspns\")"),
        "asrep" | "asreproast" => Some("(\"asrep\" OR \"as-rep\" OR \"asreproast\" OR \"getnpusers\")"),
        "macro" | "macros" => Some("(\"macro\" OR \"macros\" OR \"vba\" OR \"olevba\" OR \"oledump\")"),
        _ => None,
    }
}

/// Expand well-known multi-word security phrases into richer concept groups.
fn expand_phrase_concepts(raw_lower: &str) -> Option<&'static str> {
    if raw_lower.contains("malicious document") || raw_lower.contains("document analysis") {
        return Some(
            "(\"malicious document\" OR \"office file analysis\" OR \"pdf file analysis\" OR \"vba macro\" OR \"oledump\" OR \"olevba\" OR \"oletools\" OR \"template injection\" OR \"macro\")",
        );
    }
    if raw_lower.contains("active directory") {
        return Some(
            "(\"active directory\" OR \"kerberoasting\" OR \"bloodhound\" OR \"adcs\" OR \"ldap\" OR \"ntlm\")",
        );
    }
    if raw_lower.contains("memory forensics") {
        return Some("(\"memory forensics\" OR \"volatility\" OR \"memdump\" OR \"lsass\")");
    }
    if raw_lower.contains("network forensics") || raw_lower.contains("pcap analysis") {
        return Some("(\"pcap\" OR \"wireshark\" OR \"tshark\" OR \"network forensics\")");
    }
    if raw_lower.contains("container escape") || raw_lower.contains("docker escape") {
        return Some("(\"docker escape\" OR \"container escape\" OR \"docker breakout\" OR \"privileged container\")");
    }
    None
}

fn is_stopword(token: &str) -> bool {
    matches!(
        token,
        "a" | "an" | "the" | "of" | "in" | "on" | "at" | "to" | "for" | "with" | "by" | "from"
            | "and" | "or" | "is" | "are" | "was" | "how" | "what" | "why" | "when" | "where"
            | "into" | "via" | "using"
    )
}

/// Parsed query with optional inline `cat:` / `repo:` qualifiers, strict/relaxed FTS5 expressions,
/// and exact phrase metadata for Google-style precision + deep recall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedQuery {
    pub fts_expr: Option<String>,
    pub relaxed_fts_expr: Option<String>,
    pub exact_phrase: Option<String>,
    pub content_terms: Vec<String>,
    pub category: Option<String>,
    pub repo: Option<String>,
}

/// Sanitize raw user input into a safe FTS5 MATCH expression with prefix matching.
///
/// Supports inline filters (`cat:web`, `repo:hacktricks`), expands common pentest
/// abbreviations, and safely quotes all search terms so arbitrary punctuation never
/// triggers FTS5 syntax errors.
pub fn parse_and_sanitize_query(raw: &str) -> ParsedQuery {
    let mut category = None;
    let mut repo = None;
    let mut tokens = Vec::new();
    let mut plain_words = Vec::new();
    let mut content_terms = Vec::new();

    for part in raw.split_whitespace() {
        if let Some(val) = part
            .strip_prefix("cat:")
            .or_else(|| part.strip_prefix("category:"))
        {
            if !val.is_empty() {
                category = Some(val.to_string());
            }
            continue;
        }
        if let Some(val) = part.strip_prefix("repo:") {
            if !val.is_empty() {
                repo = Some(val.to_string());
            }
            continue;
        }
        // ctfsearch-style inline filters: `year:2024`, `type:pwn`, `event:defcon`
        if let Some(val) = part.strip_prefix("year:") {
            let clean: String = val.chars().filter(|c| c.is_ascii_digit()).collect();
            if !clean.is_empty() {
                tokens.push(format!("\"{clean}\""));
                content_terms.push(clean);
            }
            continue;
        }
        if let Some(val) = part.strip_prefix("type:") {
            let clean: String = val
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if !clean.is_empty() {
                tokens.push(format!("\"{clean}\"*"));
                content_terms.push(clean.to_ascii_lowercase());
            }
            continue;
        }

        // Strip characters that break FTS5 syntax while retaining alphanumerics and underscores
        let cleaned: String = part
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
            .collect();

        let trimmed = cleaned.trim_matches('-');
        if trimmed.is_empty() {
            continue;
        }

        let lower = trimmed.to_ascii_lowercase();
        plain_words.push(lower.clone());
        if !is_stopword(&lower) {
            content_terms.push(lower);
        }

        if let Some(expanded) = expand_security_alias(trimmed) {
            tokens.push(expanded.to_string());
        } else {
            let escaped = trimmed.replace('"', "\"\"");
            tokens.push(format!("\"{escaped}\"*"));
        }
    }

    let fts_expr = if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" AND "))
    };

    // Build relaxed OR + concept-expansion query for Google-style deep recall when strict AND is sparse
    let joined_plain = plain_words.join(" ");
    let mut relaxed_clauses: Vec<String> = Vec::new();
    if let Some(concept) = expand_phrase_concepts(&joined_plain) {
        relaxed_clauses.push(concept.to_string());
    }
    for term in &content_terms {
        if term.len() < 2 {
            continue;
        }
        if let Some(expanded) = expand_security_alias(term) {
            relaxed_clauses.push(expanded.to_string());
        } else {
            let escaped = term.replace('"', "\"\"");
            relaxed_clauses.push(format!("\"{escaped}\"*"));
        }
    }
    let relaxed_fts_expr = if relaxed_clauses.len() >= 2 || expand_phrase_concepts(&joined_plain).is_some()
    {
        Some(relaxed_clauses.join(" OR "))
    } else {
        None
    };

    let exact_phrase = if plain_words.len() >= 2 {
        Some(joined_plain)
    } else {
        None
    };

    ParsedQuery {
        fts_expr,
        relaxed_fts_expr,
        exact_phrase,
        content_terms,
        category,
        repo,
    }
}

/// Execute a depth-aware BM25-ranked FTS5 search (or browse comprehensive docs when query is empty).
///
/// Standard FTS5 BM25 heavily favors tiny 400-byte stubs over 15KB+ comprehensive guides;
/// we combine BM25 with content-depth and flagship-guide weighting so full, detailed
/// references (HackTricks, PayloadsAllTheThings, OWASP, InternalAllTheThings, ired-team,
/// The-Hacker-Recipes, arsenal-ng, 0xdf) surface at the top instead of one-liner stubs.
pub fn search_documents(
    conn: &Connection,
    raw_query: &str,
    category_filter: Option<&str>,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let parsed = parse_and_sanitize_query(raw_query);
    let effective_cat = category_filter
        .map(ToString::to_string)
        .or(parsed.category);
    let effective_repo = parsed.repo;
    let limit_i64 = limit.clamp(1, 500) as i64;

    if let Some(fts_expr) = parsed.fts_expr {
        let phrase_like = parsed
            .exact_phrase
            .as_deref()
            .map(|p| format!("%{p}%"));
        let raw_title_like = {
            let trimmed = raw_query.trim().to_ascii_lowercase();
            if trimmed.len() >= 3 && !trimmed.contains(':') {
                Some(format!("%{trimmed}%"))
            } else {
                None
            }
        };

        let mut hits = run_fts_query(
            conn,
            &fts_expr,
            effective_cat.as_deref(),
            effective_repo.as_deref(),
            phrase_like.as_deref(),
            raw_title_like.as_deref(),
            limit_i64,
        )?;

        // Stage 2 (Google-style deep recall): if strict AND returned fewer than 20 hits AND we have
        // a relaxed OR / concept-expanded expression, run it and fuse via RRF so searching
        // "malicious document analysis" surfaces Office/PDF/VBA/oledump guides too!
        if hits.len() < 20 {
            if let Some(relaxed_expr) = parsed.relaxed_fts_expr.as_deref() {
                let relaxed_hits = run_fts_query(
                    conn,
                    relaxed_expr,
                    effective_cat.as_deref(),
                    effective_repo.as_deref(),
                    phrase_like.as_deref(),
                    raw_title_like.as_deref(),
                    limit_i64.min(120),
                )?;
                if !relaxed_hits.is_empty() {
                    hits = fuse_search_hits_rrf(hits, relaxed_hits, limit);
                }
            }
        }

        // Stage 3: Typo-tolerant & substring title fallback when recall is still low
        if hits.len() < 10 {
            let fuzzy_hits = fuzzy_title_search(
                conn,
                raw_query,
                effective_cat.as_deref(),
                effective_repo.as_deref(),
                limit.min(40),
            )?;
            if !fuzzy_hits.is_empty() {
                hits = fuse_search_hits_rrf(hits, fuzzy_hits, limit);
            }
        }

        Ok(hits)
    } else {
        let sql = r#"
            SELECT
                id,
                filepath,
                repo,
                category,
                title,
                substr(normalized, 1, 160) AS snip,
                0.0 AS rank,
                length(normalized) AS doc_len
            FROM documents
            WHERE (?1 IS NULL OR lower(category) = lower(?1))
              AND (?2 IS NULL OR lower(repo) = lower(?2))
            ORDER BY length(normalized) DESC, title ASC
            LIMIT ?3
        "#;

        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(params![effective_cat, effective_repo, limit_i64], |row| {
            let raw_snip: String = row.get(5)?;
            let clean_snip = raw_snip.replace(['\r', '\n'], " ");
            Ok(SearchHit {
                id: row.get(0)?,
                filepath: row.get(1)?,
                repo: row.get(2)?,
                category: row.get(3)?,
                title: row.get(4)?,
                snippet: clean_snip,
                score: row.get(6)?,
                doc_len: row.get::<_, i64>(7).unwrap_or(0).max(0) as usize,
            })
        })?;

        let mut hits = Vec::new();
        for row in rows {
            hits.push(row?);
        }

        // Typo-tolerant fallback: if BM25F returned fewer than 6 hits, run Damerau-Levenshtein
        // fuzzy matching over document titles and fuse both rankings with Reciprocal Rank Fusion (RRF).
        if hits.len() < 6 {
            let fuzzy_hits = fuzzy_title_search(
                conn,
                raw_query,
                effective_cat.as_deref(),
                effective_repo.as_deref(),
                limit.min(30),
            )?;
            if !fuzzy_hits.is_empty() {
                hits = fuse_search_hits_rrf(hits, fuzzy_hits, limit);
            }
        }

        Ok(hits)
    }
}

/// Execute a single FTS5 query with exact-phrase title/body boosting and depth-aware BM25F.
fn run_fts_query(
    conn: &Connection,
    fts_expr: &str,
    effective_cat: Option<&str>,
    effective_repo: Option<&str>,
    phrase_like: Option<&str>,
    raw_title_like: Option<&str>,
    limit_i64: i64,
) -> Result<Vec<SearchHit>> {
    let sql = r#"
        SELECT
            d.id,
            d.filepath,
            d.repo,
            d.category,
            d.title,
            snippet(documents_fts, 3, '[', ']', '…', 24) AS snip,
            (
                bm25(documents_fts, 12.0, 2.5, 1.5, 1.5)
                -- Exact phrase / title match boost (Google-style precision):
                - CASE
                    WHEN ?5 IS NOT NULL AND lower(d.title) LIKE ?5 THEN 18.0
                    WHEN ?4 IS NOT NULL AND lower(d.title) LIKE ?4 THEN 16.0
                    WHEN ?4 IS NOT NULL AND lower(d.normalized) LIKE ?4 THEN 7.5
                    ELSE 0.0
                  END
                -- Depth bonus (reward rich deep guides without burying legitimate CTF writeup titles)
                - CASE
                    WHEN length(d.normalized) >= 12000 THEN 4.0
                    WHEN length(d.normalized) >= 4000  THEN 2.8
                    WHEN length(d.normalized) >= 1500  THEN 1.2
                    WHEN length(d.normalized) < 700 AND d.repo != 'ctfsearch'
                         AND (?5 IS NULL OR lower(d.title) NOT LIKE ?5) THEN -2.5
                    ELSE 0.0
                  END
                -- Flagship deep-guide source boost
                - CASE d.repo
                    WHEN 'hacktricks'                   THEN 2.5
                    WHEN 'payloads-all-the-things'      THEN 2.5
                    WHEN 'mitre-attack'                 THEN 2.3
                    WHEN 'internal-all-the-things'      THEN 2.2
                    WHEN 'the-hacker-recipes'           THEN 2.2
                    WHEN 'trailofbits-testing-handbook' THEN 2.0
                    WHEN 'ir0nstone-cybersec-notes'     THEN 2.0
                    WHEN 'owasp-cheatsheets'            THEN 2.0
                    WHEN 'owasp-wstg'                   THEN 1.8
                    WHEN 'ired-team'                    THEN 1.8
                    WHEN 'arsenal-ng'                   THEN 1.8
                    WHEN '0xdf-cheatsheets'             THEN 2.0
                    WHEN 'devhints'                     THEN 1.6
                    WHEN 'pure-bash-bible'              THEN 1.6
                    WHEN 'cryptohack-book'              THEN 2.0
                    WHEN 'pwncollege-software-exploitation' THEN 1.9
                    WHEN 'pwncollege-intro'             THEN 1.8
                    WHEN 'pwncollege-system-security'   THEN 1.8
                    WHEN 'pwncollege-linux-luminarium'  THEN 1.6
                    WHEN 'ctfsearch'                    THEN 1.2
                    WHEN 'pentest-book'                 THEN 1.5
                    WHEN 'oscp-cheatsheet'              THEN 1.5
                    WHEN 'ctf-wiki-en'                  THEN 1.5
                    WHEN 'hacking-skills'               THEN 1.8
                    WHEN 'tldr-pages'                   THEN -2.0
                    WHEN 'hijacklibs'                   THEN -2.0
                    ELSE 0.0
                  END
            ) AS rank,
            length(d.normalized) AS doc_len
        FROM documents_fts
        JOIN documents d ON d.id = documents_fts.rowid
        WHERE documents_fts MATCH ?1
          AND (?2 IS NULL OR lower(d.category) = lower(?2))
          AND (?3 IS NULL OR lower(d.repo) = lower(?3))
        ORDER BY rank ASC
        LIMIT ?6
    "#;

    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(
        params![
            fts_expr,
            effective_cat,
            effective_repo,
            phrase_like,
            raw_title_like,
            limit_i64
        ],
        |row| {
            Ok(SearchHit {
                id: row.get(0)?,
                filepath: row.get(1)?,
                repo: row.get(2)?,
                category: row.get(3)?,
                title: row.get(4)?,
                snippet: row.get(5)?,
                score: row.get(6)?,
                doc_len: row.get::<_, i64>(7).unwrap_or(0).max(0) as usize,
            })
        },
    )?;

    let mut hits = Vec::new();
    for row in rows {
        hits.push(row?);
    }
    Ok(hits)
}

/// Fuzzy title & repo matcher using Damerau-Levenshtein edit distance (<= 2) + subsequence bonus.
/// Catches typos like `kerberost` -> `Kerberoast`, `ceritpy` -> `certipy`, `chisl` -> `chisel`.
fn fuzzy_title_search(
    conn: &Connection,
    raw_query: &str,
    category_filter: Option<&str>,
    repo_filter: Option<&str>,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    let terms: Vec<String> = raw_query
        .split_whitespace()
        .filter(|p| {
            !p.starts_with("cat:") && !p.starts_with("category:") && !p.starts_with("repo:")
        })
        .map(|p| {
            p.chars()
                .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
                .collect::<String>()
                .to_ascii_lowercase()
        })
        .filter(|t| t.len() >= 3)
        .collect();

    if terms.is_empty() {
        return Ok(Vec::new());
    }

    let mut stmt = conn.prepare(
        r#"
        SELECT id, filepath, repo, category, title, substr(normalized, 1, 160), length(normalized)
        FROM documents
        WHERE (?1 IS NULL OR lower(category) = lower(?1))
          AND (?2 IS NULL OR lower(repo) = lower(?2))
        "#,
    )?;

    let rows = stmt.query_map(params![category_filter, repo_filter], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, i64>(6).unwrap_or(0).max(0) as usize,
        ))
    })?;

    let mut scored: Vec<(f64, SearchHit)> = Vec::new();
    for row in rows {
        let (id, filepath, repo, category, title, raw_snip, doc_len) = row?;
        let title_lower = title.to_ascii_lowercase();
        let title_words: Vec<&str> = title_lower
            .split(|c: char| !c.is_alphanumeric() && c != '-')
            .filter(|w| !w.is_empty())
            .collect();

        let mut total_score = 0.0f64;
        let mut matched_terms = 0usize;

        for term in &terms {
            let max_dist = if term.len() >= 6 { 2 } else { 1 };
            let mut best_term_score = 0.0f64;

            if title_lower.contains(term) {
                best_term_score = 12.0;
            } else {
                for word in &title_words {
                    if word.len().abs_diff(term.len()) > max_dist {
                        continue;
                    }
                    let dist = damerau_levenshtein(term, word);
                    if dist <= max_dist {
                        let s = (10.0 - (dist as f64) * 3.5).max(1.0);
                        if s > best_term_score {
                            best_term_score = s;
                        }
                    }
                }
            }

            if best_term_score > 0.0 {
                total_score += best_term_score;
                matched_terms += 1;
            }
        }

        if matched_terms == terms.len() {
            // Mild depth bonus so comprehensive guides rank above tiny stubs
            let depth_bonus = if doc_len >= 8000 {
                2.5
            } else if doc_len >= 2000 {
                1.2
            } else {
                0.0
            };
            let clean_snip = raw_snip.replace(['\r', '\n'], " ");
            scored.push((
                total_score + depth_bonus,
                SearchHit {
                    id,
                    filepath,
                    repo,
                    category,
                    title,
                    snippet: clean_snip,
                    score: -(total_score + depth_bonus),
                    doc_len,
                },
            ));
        }
    }

    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    Ok(scored.into_iter().take(limit).map(|(_, h)| h).collect())
}

fn fuse_search_hits_rrf(
    bm25_hits: Vec<SearchHit>,
    fuzzy_hits: Vec<SearchHit>,
    limit: usize,
) -> Vec<SearchHit> {
    let bm25_ids: Vec<i64> = bm25_hits.iter().map(|h| h.id).collect();
    let fuzzy_ids: Vec<i64> = fuzzy_hits.iter().map(|h| h.id).collect();

    let fused = rrf_scores(&[(&bm25_ids, 1.4), (&fuzzy_ids, 1.0)]);

    let mut by_id: HashMap<i64, SearchHit> = HashMap::new();
    for h in bm25_hits {
        by_id.entry(h.id).or_insert(h);
    }
    for h in fuzzy_hits {
        by_id.entry(h.id).or_insert(h);
    }

    let mut ranked: Vec<(f64, SearchHit)> = by_id
        .into_iter()
        .map(|(id, mut hit)| {
            let rrf = fused.get(&id).copied().unwrap_or(0.0);
            hit.score = -rrf;
            (rrf, hit)
        })
        .collect();

    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
    ranked.into_iter().take(limit).map(|(_, h)| h).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_tricky_queries_safely() {
        let parsed = parse_and_sanitize_query("cat:web sql-injection OR \"foo\" ***");
        assert_eq!(parsed.category.as_deref(), Some("web"));
        assert_eq!(
            parsed.fts_expr.as_deref(),
            Some("\"sql-injection\"* AND \"OR\"* AND \"foo\"*")
        );
    }

    #[test]
    fn expands_security_abbreviations() {
        let parsed = parse_and_sanitize_query("sqli bypass");
        assert_eq!(
            parsed.fts_expr.as_deref(),
            Some("(\"sql injection\" OR \"sqli\") AND \"bypass\"*")
        );

        let parsed2 = parse_and_sanitize_query("linux privesc");
        assert_eq!(
            parsed2.fts_expr.as_deref(),
            Some("\"linux\"* AND (\"privilege escalation\" OR \"privesc\")")
        );
    }

    #[test]
    fn handles_empty_and_punctuation_only_queries() {
        let parsed = parse_and_sanitize_query("   !!! ???   ");
        assert!(parsed.fts_expr.is_none());
    }

    #[test]
    fn computes_damerau_levenshtein_and_rrf() {
        assert_eq!(damerau_levenshtein("kerberost", "kerberoast"), 1);
        assert_eq!(damerau_levenshtein("ceritpy", "certipy"), 1); // transposition
        assert_eq!(damerau_levenshtein("prvesc", "privesc"), 1);

        let a = vec![10i64, 20, 30];
        let b = vec![20i64, 10, 40];
        let scores = rrf_scores(&[(&a, 1.2), (&b, 1.0)]);
        assert!(scores[&10] > scores[&30]);
        assert!(scores[&20] > scores[&40]);
    }
}
