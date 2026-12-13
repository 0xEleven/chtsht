use crate::error::Result;
use serde_json::Value as JsonValue;
use serde_yaml::Value as YamlValue;
use std::path::Path;

/// Result of normalizing a raw file into clean CommonMark + extracted title.
#[derive(Debug, Clone)]
pub struct NormalizedDoc {
    pub title: String,
    pub markdown: String,
    pub category_override: Option<String>,
}

/// Check if a file path should be indexed for a given repository format.
pub fn is_supported_file(path: &Path, format: &str) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower_name = name.to_ascii_lowercase();

    // Skip hidden/meta files like LICENSE or huge lockfiles
    if lower_name.starts_with('.')
        || matches!(
            lower_name.as_str(),
            "package-lock.json"
                | "yarn.lock"
                | "cargo.lock"
                | "tsconfig.json"
                | "package.json"
                | "composer.json"
                | ".eslintrc.json"
                | "summary.md"
                | "license"
                | "license.md"
                | "license.txt"
                | "copying"
                | "makefile"
                | "dockerfile"
                | "gemfile"
                | "rakefile"
                | "contributing.md"
                | "code_of_conduct.md"
                | "security.md"
        )
    {
        return false;
    }

    let ext_lower = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());

    match format.to_ascii_lowercase().as_str() {
        "gtfobins" => match ext_lower.as_deref() {
            None => true, // GTFOBins 2.0 stores extensionless YAML files in _gtfobins/
            Some("md" | "markdown" | "yml" | "yaml") => true,
            _ => false,
        },
        "cheat" => match ext_lower.as_deref() {
            None => true, // cheat/cheatsheets uses extensionless command files
            Some("md" | "markdown" | "txt") => true,
            _ => false,
        },
        "markdown" | "frontmatter" | "wadcoms" => {
            matches!(ext_lower.as_deref(), Some("md" | "markdown" | "mdx"))
        }
        "yaml" | "atomic" | "sigma" | "lolbas" | "loobins" | "loldrivers" | "hijacklibs"
        | "nuclei" | "arsenal" => {
            matches!(ext_lower.as_deref(), Some("yml" | "yaml" | "md"))
        }
        "json" | "ippsec" | "mitre" | "ctfsearch" => {
            matches!(ext_lower.as_deref(), Some("json" | "md"))
        }
        "csv" | "exploitdb" => matches!(ext_lower.as_deref(), Some("csv" | "md")),
        _ => matches!(
            ext_lower.as_deref(),
            Some("md" | "markdown" | "mdx" | "yml" | "yaml" | "json" | "csv" | "txt")
        ),
    }
}

/// Deterministically normalize raw file content into clean CommonMark.
pub fn normalize_file(path: &Path, raw: &str, format: &str) -> Result<NormalizedDoc> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let fallback_title = title_from_path(path);

    match ext.as_str() {
        "md" | "markdown" | "mdx" => Ok(normalize_markdown(raw, &fallback_title)),
        "yml" | "yaml" => normalize_yaml(raw, &fallback_title, format),
        "json" => normalize_json(raw, &fallback_title, format),
        "csv" => normalize_csv(raw, &fallback_title),
        "" if format.eq_ignore_ascii_case("gtfobins") => {
            let trimmed = raw.trim_start_matches('\u{feff}');
            if trimmed.starts_with("---\n") || trimmed.starts_with("---\r\n") {
                Ok(normalize_markdown(raw, &fallback_title))
            } else {
                normalize_yaml(raw, &fallback_title, format)
            }
        }
        "" if format.eq_ignore_ascii_case("cheat") => {
            Ok(normalize_cheat_sheet(raw, &fallback_title))
        }
        _ => Ok(NormalizedDoc {
            title: fallback_title.clone(),
            markdown: format!("# {fallback_title}\n\n```text\n{}\n```\n", raw.trim()),
            category_override: None,
        }),
    }
}

/// Normalize extensionless `cheat/cheatsheets` files into readable CommonMark with fenced code blocks.
fn normalize_cheat_sheet(raw: &str, fallback_title: &str) -> NormalizedDoc {
    let (_, body) = split_yaml_frontmatter(raw);
    let trimmed = body.trim();
    let markdown = if trimmed.contains("```") || trimmed.starts_with("# ") {
        normalize_markdown(raw, fallback_title).markdown
    } else {
        format!("# {fallback_title}\n\n```sh\n{trimmed}\n```\n")
    };
    NormalizedDoc {
        title: fallback_title.to_string(),
        markdown,
        category_override: None,
    }
}

/// Normalize Markdown with optional YAML frontmatter (including structured command maps).
pub fn normalize_markdown(raw: &str, fallback_title: &str) -> NormalizedDoc {
    let (frontmatter_yaml, body) = split_yaml_frontmatter(raw);
    let mut title = None;
    let mut category_override = None;
    let mut fm_rendered = String::new();

    if let Some(fm_str) = frontmatter_yaml {
        if let Ok(YamlValue::Mapping(map)) = serde_yaml::from_str::<YamlValue>(&fm_str) {
            if let Some(t) = yaml_get_str(&map, "title")
                .or_else(|| yaml_get_str(&map, "name"))
                .or_else(|| yaml_get_str(&map, "Name"))
            {
                title = Some(t);
            }
            if let Some(cat) = yaml_get_str(&map, "category") {
                category_override = Some(cat);
            }

            // Render structured frontmatter entries (e.g., description, command, functions, items)
            if let Some(desc) = yaml_get_str(&map, "description") {
                fm_rendered.push_str(&format!("> {desc}\n\n"));
            }
            if let Some(cmd) = yaml_get_str(&map, "command") {
                fm_rendered.push_str(&format!("## Command\n\n```bash\n{}\n```\n\n", cmd.trim()));
            }
            if let Some(funcs) = map.get(YamlValue::String("functions".to_string())) {
                render_yaml_value_as_md(&mut fm_rendered, funcs, 2);
            }
            if let Some(items) = map.get(YamlValue::String("items".to_string())) {
                fm_rendered.push_str("## Metadata\n\n");
                render_yaml_value_as_md(&mut fm_rendered, items, 3);
            }
        }
    }

    let cleaned_body = clean_markdown_directives(body);
    let heading_title = extract_first_heading(&cleaned_body).filter(|h| !is_generic_doc_title(h));
    let final_title = title
        .filter(|t| !is_generic_doc_title(t))
        .or(heading_title)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| fallback_title.to_string());

    let mut out = String::new();
    let body_trimmed = cleaned_body.trim();
    if !body_trimmed.starts_with("# ") {
        out.push_str(&format!("# {final_title}\n\n"));
    }
    if !fm_rendered.is_empty() {
        out.push_str(&fm_rendered);
    }
    out.push_str(body_trimmed);
    out.push('\n');

    NormalizedDoc {
        title: final_title,
        markdown: out,
        category_override,
    }
}

/// Convert structured YAML documents (command lists, rule specs, metadata maps) to CommonMark.
fn normalize_yaml(raw: &str, fallback_title: &str, format: &str) -> Result<NormalizedDoc> {
    let parsed: YamlValue = match serde_yaml::from_str(raw) {
        Ok(val) => val,
        Err(_) => {
            return Ok(NormalizedDoc {
                title: fallback_title.to_string(),
                markdown: format!("# {fallback_title}\n\n```yaml\n{}\n```\n", raw.trim()),
                category_override: None,
            });
        }
    };

    if let YamlValue::Mapping(ref map) = parsed {
        if format.eq_ignore_ascii_case("arsenal")
            || (map.contains_key(YamlValue::String("tool".to_string()))
                && map.contains_key(YamlValue::String("actions".to_string())))
        {
            return Ok(normalize_arsenal_yaml(map, fallback_title));
        }
    }

    let mut title = fallback_title.to_string();
    let mut out = String::new();

    if let YamlValue::Mapping(ref map) = parsed {
        if let Some(t) = yaml_get_str(map, "title")
            .or_else(|| yaml_get_str(map, "Name"))
            .or_else(|| yaml_get_str(map, "name"))
            .or_else(|| yaml_get_str(map, "display_name"))
            .or_else(|| yaml_get_str(map, "id"))
        {
            title = t;
        }
        out.push_str(&format!("# {title}\n\n"));

        if let Some(desc) =
            yaml_get_str(map, "description").or_else(|| yaml_get_str(map, "Description"))
        {
            out.push_str(&format!("{desc}\n\n"));
        }

        // Render structured command/test arrays cleanly
        for (k, v) in map {
            let Some(key_str) = k.as_str() else {
                continue;
            };
            if matches!(
                key_str.to_ascii_lowercase().as_str(),
                "title" | "name" | "display_name" | "description"
            ) {
                continue;
            }
            out.push_str(&format!("## {}\n\n", humanize_key(key_str)));
            render_yaml_value_as_md(&mut out, v, 3);
        }
    } else {
        out.push_str(&format!("# {title}\n\n"));
        render_yaml_value_as_md(&mut out, &parsed, 2);
    }

    Ok(NormalizedDoc {
        title,
        markdown: out,
        category_override: None,
    })
}

/// Normalize `arsenal-ng` YAML cheat files (`tool`, `tags`, `actions[{title, desc, command}]`)
/// into clean CommonMark with per-command headings and fenced bash blocks.
fn normalize_arsenal_yaml(map: &serde_yaml::Mapping, fallback_title: &str) -> NormalizedDoc {
    let tool = yaml_get_str(map, "tool").unwrap_or_else(|| fallback_title.to_string());
    let mut out = format!("# {tool}\n\n");

    if let Some(YamlValue::Sequence(tags)) = map.get(YamlValue::String("tags".to_string())) {
        let tag_list: Vec<String> = tags
            .iter()
            .filter_map(|t| t.as_str().map(|s| format!("`{}`", s.trim())))
            .filter(|s| s != "``")
            .collect();
        if !tag_list.is_empty() {
            out.push_str(&format!("**Tags:** {}\n\n", tag_list.join(" ")));
        }
    }

    if let Some(YamlValue::Sequence(actions)) = map.get(YamlValue::String("actions".to_string())) {
        for action in actions {
            let YamlValue::Mapping(act) = action else {
                continue;
            };
            let act_title = yaml_get_str(act, "title").unwrap_or_else(|| tool.clone());
            out.push_str(&format!("## {act_title}\n\n"));

            if let Some(desc) = yaml_get_str(act, "desc").or_else(|| yaml_get_str(act, "description"))
            {
                let cleaned_desc = desc
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                if !cleaned_desc.is_empty() {
                    out.push_str(&format!("{cleaned_desc}\n\n"));
                }
            }

            if let Some(cmd) = yaml_get_str(act, "command") {
                out.push_str(&format!("```bash\n{}\n```\n\n", cmd.trim()));
            }
        }
    }

    NormalizedDoc {
        title: tool,
        markdown: out,
        category_override: None,
    }
}

/// Convert JSON datasets into readable CommonMark sections and code blocks
/// (with dedicated rendering for MITRE ATT&CK STIX `attack-pattern` technique bundles).
fn normalize_json(raw: &str, fallback_title: &str, format: &str) -> Result<NormalizedDoc> {
    let parsed: JsonValue = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(_) => {
            return Ok(NormalizedDoc {
                title: fallback_title.to_string(),
                markdown: format!("# {fallback_title}\n\n```json\n{}\n```\n", raw.trim()),
                category_override: None,
            });
        }
    };

    if format.eq_ignore_ascii_case("mitre") || is_mitre_stix_bundle(&parsed) {
        if let Some(doc) = normalize_mitre_stix(&parsed, fallback_title) {
            return Ok(doc);
        }
    }

    let mut title = fallback_title.to_string();
    let mut out = String::new();

    match &parsed {
        JsonValue::Object(map) => {
            if let Some(t) = map
                .get("title")
                .or_else(|| map.get("name"))
                .and_then(JsonValue::as_str)
            {
                title = t.to_string();
            }
            out.push_str(&format!("# {title}\n\n"));
            render_json_object(&mut out, map, 2);
        }
        JsonValue::Array(items) => {
            out.push_str(&format!("# {title}\n\n"));
            let max_items = 300;
            for (idx, item) in items.iter().take(max_items).enumerate() {
                match item {
                    JsonValue::Object(obj) => {
                        let heading = obj
                            .get("title")
                            .or_else(|| obj.get("name"))
                            .or_else(|| obj.get("machine"))
                            .or_else(|| obj.get("command"))
                            .and_then(JsonValue::as_str)
                            .map(ToString::to_string)
                            .unwrap_or_else(|| format!("Entry {}", idx + 1));
                        out.push_str(&format!("## {heading}\n\n"));
                        render_json_object(&mut out, obj, 3);
                    }
                    other => {
                        out.push_str(&format!("- {}\n", compact_json_scalar(other)));
                    }
                }
            }
            if items.len() > max_items {
                out.push_str(&format!(
                    "\n*Showing first {max_items} of {} entries.*\n",
                    items.len()
                ));
            }
        }
        other => {
            out.push_str(&format!(
                "# {title}\n\n```json\n{}\n```\n",
                serde_json::to_string_pretty(other).unwrap_or_default()
            ));
        }
    }

    Ok(NormalizedDoc {
        title,
        markdown: out,
        category_override: None,
    })
}

fn is_mitre_stix_bundle(val: &JsonValue) -> bool {
    val.get("objects")
        .and_then(JsonValue::as_array)
        .and_then(|arr| arr.first())
        .and_then(|obj| obj.get("type"))
        .and_then(JsonValue::as_str)
        == Some("attack-pattern")
}

/// Convert a MITRE ATT&CK STIX `attack-pattern` JSON bundle into a clean technique-oriented
/// CommonMark guide with Tactics, Platforms, Overview, Detection, and clickable References.
fn normalize_mitre_stix(val: &JsonValue, fallback_title: &str) -> Option<NormalizedDoc> {
    let obj = val
        .get("objects")
        .and_then(JsonValue::as_array)?
        .iter()
        .find(|o| o.get("type").and_then(JsonValue::as_str) == Some("attack-pattern"))?;

    // Skip revoked / deprecated techniques
    if obj.get("revoked").and_then(JsonValue::as_bool) == Some(true)
        || obj.get("x_mitre_deprecated").and_then(JsonValue::as_bool) == Some(true)
    {
        return None;
    }

    let name = obj
        .get("name")
        .and_then(JsonValue::as_str)
        .unwrap_or(fallback_title);

    let mut technique_id: Option<String> = None;
    let mut ref_lines: Vec<String> = Vec::new();
    if let Some(refs) = obj.get("external_references").and_then(JsonValue::as_array) {
        for r in refs {
            let source = r.get("source_name").and_then(JsonValue::as_str).unwrap_or("");
            let ext_id = r.get("external_id").and_then(JsonValue::as_str);
            let desc = r.get("description").and_then(JsonValue::as_str);
            let url = r.get("url").and_then(JsonValue::as_str);

            if source == "mitre-attack" {
                if let Some(id) = ext_id {
                    technique_id = Some(id.to_string());
                }
            }
            if let Some(u) = url {
                let label = match (ext_id, desc) {
                    (Some(id), _) if source == "mitre-attack" => format!("MITRE ATT&CK {id}"),
                    (_, Some(d)) if !d.trim().is_empty() => d.trim().to_string(),
                    _ if !source.is_empty() => source.to_string(),
                    _ => u.to_string(),
                };
                ref_lines.push(format!("- [{label}]({u})"));
            }
        }
    }

    let full_title = match &technique_id {
        Some(id) => format!("{id} — {name}"),
        None => name.to_string(),
    };

    let mut out = format!("# {full_title}\n\n");

    if let Some(phases) = obj.get("kill_chain_phases").and_then(JsonValue::as_array) {
        let tactics: Vec<String> = phases
            .iter()
            .filter_map(|p| p.get("phase_name").and_then(JsonValue::as_str))
            .map(|t| format!("`{t}`"))
            .collect();
        if !tactics.is_empty() {
            out.push_str(&format!("**Tactics:** {}\n\n", tactics.join(" ")));
        }
    }

    if let Some(platforms) = obj.get("x_mitre_platforms").and_then(JsonValue::as_array) {
        let plats: Vec<String> = platforms
            .iter()
            .filter_map(JsonValue::as_str)
            .map(|p| format!("`{p}`"))
            .collect();
        if !plats.is_empty() {
            out.push_str(&format!("**Platforms:** {}\n\n", plats.join(" ")));
        }
    }

    if let Some(desc) = obj.get("description").and_then(JsonValue::as_str) {
        out.push_str("## Technique Overview\n\n");
        out.push_str(desc.trim());
        out.push_str("\n\n");
    }

    if let Some(detection) = obj.get("x_mitre_detection").and_then(JsonValue::as_str) {
        if !detection.trim().is_empty() {
            out.push_str("## Detection & Telemetry\n\n");
            out.push_str(detection.trim());
            out.push_str("\n\n");
        }
    }

    if !ref_lines.is_empty() {
        out.push_str("## References\n\n");
        for line in ref_lines {
            out.push_str(&line);
            out.push('\n');
        }
        out.push('\n');
    }

    Some(NormalizedDoc {
        title: full_title,
        markdown: out,
        category_override: None,
    })
}

/// Convert CSV tables into clean Markdown tables (capped for readability).
fn normalize_csv(raw: &str, fallback_title: &str) -> Result<NormalizedDoc> {
    let mut reader = csv::ReaderBuilder::new()
        .flexible(true)
        .from_reader(raw.as_bytes());

    let headers: Vec<String> = reader
        .headers()
        .map(|h| h.iter().map(escape_md_cell).collect())
        .unwrap_or_default();

    let mut out = format!("# {fallback_title}\n\n");
    if headers.is_empty() {
        out.push_str("*(Empty CSV dataset)*\n");
        return Ok(NormalizedDoc {
            title: fallback_title.to_string(),
            markdown: out,
            category_override: None,
        });
    }

    out.push_str(&format!("| {} |\n", headers.join(" | ")));
    let sep: Vec<&str> = headers.iter().map(|_| "---").collect();
    out.push_str(&format!("| {} |\n", sep.join(" | ")));

    let max_rows = 500;
    let mut total_rows = 0usize;
    for record in reader.records() {
        let Ok(rec) = record else { continue };
        total_rows += 1;
        if total_rows <= max_rows {
            let cells: Vec<String> = (0..headers.len())
                .map(|i| escape_md_cell(rec.get(i).unwrap_or("")))
                .collect();
            out.push_str(&format!("| {} |\n", cells.join(" | ")));
        }
    }

    if total_rows > max_rows {
        out.push_str(&format!(
            "\n*Showing first {max_rows} of {total_rows} rows.*\n"
        ));
    }

    Ok(NormalizedDoc {
        title: fallback_title.to_string(),
        markdown: out,
        category_override: None,
    })
}

fn split_yaml_frontmatter(raw: &str) -> (Option<String>, &str) {
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let Some(rest) = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))
    else {
        return (None, raw);
    };

    if let Some(idx) = rest.find("\n---") {
        let fm = &rest[..idx];
        let after = &rest[idx + 4..];
        let body = after
            .strip_prefix("\r\n")
            .or_else(|| after.strip_prefix('\n'))
            .unwrap_or(after);
        (Some(fm.to_string()), body)
    } else {
        (None, raw)
    }
}

fn clean_markdown_directives(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for line in input.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("{{#") && trimmed.ends_with("}}") {
            // Strip mdBook include/template directives (used by HackTricks)
            continue;
        }
        if trimmed.starts_with("{%") && trimmed.ends_with("%}") {
            // Convert GitBook hint/tab tags cleanly instead of leaking liquid syntax
            if trimmed.contains("endhint") || trimmed.contains("endtab") || trimmed.contains("endtabs") {
                continue;
            }
            if let Some(start) = trimmed.find("title=\"") {
                let rest = &trimmed[start + 7..];
                if let Some(end) = rest.find('"') {
                    out.push_str(&format!("### {}\n", &rest[..end]));
                    continue;
                }
            }
            continue;
        }
        // Unwrap HTML <details>/<summary> blocks used heavily in HackTricks & PayloadsAllTheThings
        let lower = trimmed.to_ascii_lowercase();
        if lower == "<details>" || lower == "</details>" || lower.starts_with("<details ") {
            out.push('\n');
            continue;
        }
        if lower.starts_with("<summary>") && lower.ends_with("</summary>") {
            let inner = &trimmed[9..trimmed.len() - 10].trim();
            if !inner.is_empty() {
                out.push_str(&format!("\n#### {inner}\n\n"));
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn extract_first_heading(md: &str) -> Option<String> {
    for line in md.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("# ") {
            let cleaned = rest.trim().trim_end_matches('#').trim();
            if !cleaned.is_empty() {
                return Some(cleaned.to_string());
            }
        }
    }
    None
}

fn is_generic_doc_title(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "readme"
            | "index"
            | "description"
            | "writeup"
            | "write-up"
            | "write up"
            | "walkthrough"
            | "solution"
            | "notes"
            | "note"
            | "challenge"
            | "overview"
            | "summary"
    )
}

fn title_from_path(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Untitled");

    let base = if is_generic_doc_title(stem) {
        path.parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or(stem)
    } else {
        stem
    };

    humanize_key(base)
}

fn humanize_key(raw: &str) -> String {
    raw.replace(['_', '-'], " ")
        .split_whitespace()
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => {
                    let mut s = first.to_uppercase().to_string();
                    s.push_str(chars.as_str());
                    s
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn yaml_get_str(map: &serde_yaml::Mapping, key: &str) -> Option<String> {
    map.get(YamlValue::String(key.to_string()))
        .and_then(YamlValue::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn render_yaml_value_as_md(out: &mut String, val: &YamlValue, depth: usize) {
    let heading_level = "#".repeat(depth.min(6));
    match val {
        YamlValue::Null => {}
        YamlValue::Bool(b) => out.push_str(&format!("- `{b}`\n\n")),
        YamlValue::Number(n) => out.push_str(&format!("- `{n}`\n\n")),
        YamlValue::String(s) => {
            if s.contains('\n') {
                out.push_str(&format!("```sh\n{}\n```\n\n", s.trim()));
            } else {
                out.push_str(&format!("{}\n\n", s.trim()));
            }
        }
        YamlValue::Sequence(seq) => {
            for item in seq {
                match item {
                    YamlValue::Mapping(map) => {
                        if let Some(desc) = yaml_get_str(map, "description")
                            .or_else(|| yaml_get_str(map, "Description"))
                            .or_else(|| yaml_get_str(map, "name"))
                        {
                            out.push_str(&format!("{heading_level} {desc}\n\n"));
                        }
                        if let Some(code) = yaml_get_str(map, "code")
                            .or_else(|| yaml_get_str(map, "command"))
                            .or_else(|| yaml_get_str(map, "Command"))
                        {
                            out.push_str(&format!("```sh\n{}\n```\n\n", code.trim()));
                        }
                        for (k, v) in map {
                            let Some(ks) = k.as_str() else { continue };
                            if matches!(
                                ks.to_ascii_lowercase().as_str(),
                                "description" | "code" | "command" | "name"
                            ) {
                                continue;
                            }
                            if let Some(sv) = v.as_str() {
                                if sv.contains('\n') {
                                    out.push_str(&format!(
                                        "**{}**:\n```sh\n{}\n```\n\n",
                                        humanize_key(ks),
                                        sv.trim()
                                    ));
                                } else {
                                    out.push_str(&format!("- **{}**: {}\n", humanize_key(ks), sv));
                                }
                            } else {
                                out.push_str(&format!("**{}**:\n\n", humanize_key(ks)));
                                render_yaml_value_as_md(out, v, depth + 1);
                            }
                        }
                        out.push('\n');
                    }
                    YamlValue::String(s) => {
                        out.push_str(&format!("- {s}\n"));
                    }
                    other => {
                        render_yaml_value_as_md(out, other, depth + 1);
                    }
                }
            }
            out.push('\n');
        }
        YamlValue::Mapping(map) => {
            for (k, v) in map {
                let key_label = k.as_str().unwrap_or("Entry");
                if let Some(sv) = v.as_str() {
                    if is_code_like_key(key_label) || sv.contains('\n') {
                        out.push_str(&format!(
                            "{heading_level} {}\n\n```sh\n{}\n```\n\n",
                            humanize_key(key_label),
                            sv.trim()
                        ));
                    } else {
                        out.push_str(&format!("- **{}**: {}\n", humanize_key(key_label), sv));
                    }
                } else {
                    out.push_str(&format!("{heading_level} {}\n\n", humanize_key(key_label)));
                    render_yaml_value_as_md(out, v, depth + 1);
                }
            }
            out.push('\n');
        }
        YamlValue::Tagged(tagged) => render_yaml_value_as_md(out, &tagged.value, depth),
    }
}

fn render_json_object(
    out: &mut String,
    map: &serde_json::Map<String, JsonValue>,
    depth: usize,
) {
    let heading_level = "#".repeat(depth.min(6));
    for (k, v) in map {
        match v {
            JsonValue::String(s) => {
                if is_code_like_key(k) || s.contains('\n') {
                    out.push_str(&format!(
                        "{heading_level} {}\n\n```sh\n{}\n```\n\n",
                        humanize_key(k),
                        s.trim()
                    ));
                } else {
                    out.push_str(&format!("- **{}**: {}\n", humanize_key(k), s));
                }
            }
            JsonValue::Array(arr) => {
                out.push_str(&format!("- **{}**: ", humanize_key(k)));
                let joined: Vec<String> = arr.iter().map(compact_json_scalar).collect();
                out.push_str(&joined.join(", "));
                out.push('\n');
            }
            JsonValue::Object(inner) => {
                out.push_str(&format!("\n{heading_level} {}\n\n", humanize_key(k)));
                render_json_object(out, inner, depth + 1);
            }
            other => {
                out.push_str(&format!(
                    "- **{}**: {}\n",
                    humanize_key(k),
                    compact_json_scalar(other)
                ));
            }
        }
    }
    out.push('\n');
}

fn compact_json_scalar(v: &JsonValue) -> String {
    match v {
        JsonValue::Null => "null".to_string(),
        JsonValue::Bool(b) => b.to_string(),
        JsonValue::Number(n) => n.to_string(),
        JsonValue::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn is_code_like_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    matches!(
        k.as_str(),
        "command" | "commands" | "code" | "cmd" | "payload" | "script" | "query" | "detection"
    )
}

fn escape_md_cell(s: &str) -> String {
    s.replace('|', "\\|").replace(['\r', '\n'], " ").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn normalizes_frontmatter_markdown() {
        let raw = r#"---
title: Tar Command
category: cli
functions:
  archive:
    - description: Create a gzipped tarball
      code: tar -czf archive.tar.gz dir/
---
Some extra notes here.
"#;
        let doc = normalize_file(Path::new("tar.md"), raw, "markdown").expect("normalize");
        assert_eq!(doc.title, "Tar Command");
        assert_eq!(doc.category_override.as_deref(), Some("cli"));
        assert!(doc.markdown.contains("tar -czf archive.tar.gz dir/"));
    }

    #[test]
    fn normalizes_csv_table() {
        let raw = "id,name,cmd\n1,list,ls -la\n2,disk,df -h\n";
        let doc = normalize_file(Path::new("cmds.csv"), raw, "csv").expect("csv");
        assert!(doc.markdown.contains("| id | name | cmd |"));
        assert!(doc.markdown.contains("| 1 | list | ls -la |"));
    }

    #[test]
    fn normalizes_yaml_commands() {
        let raw = "name: Sample Tool\ndescription: Lists files\ncommand: ls -la\n";
        let doc = normalize_file(Path::new("sample.yaml"), raw, "yaml").expect("yaml");
        assert_eq!(doc.title, "Sample Tool");
        assert!(doc.markdown.contains("ls -la"));
    }

    #[test]
    fn normalizes_extensionless_gtfobins_and_cheat_files() {
        assert!(is_supported_file(Path::new("_gtfobins/find"), "gtfobins"));
        assert!(!is_supported_file(Path::new("_gtfobins/LICENSE"), "gtfobins"));
        assert!(is_supported_file(Path::new("cheatsheets/nmap"), "cheat"));

        let gtfobin_yaml = "functions:\n  shell:\n    - code: find . -exec /bin/sh \\; -quit\n";
        let doc = normalize_file(Path::new("_gtfobins/find"), gtfobin_yaml, "gtfobins")
            .expect("gtfobin");
        assert_eq!(doc.title, "Find");
        assert!(doc.markdown.contains("find . -exec /bin/sh"));

        let cheat_raw = "# Scan top ports\nnmap -sV -sC 10.10.10.10\n";
        let cheat_doc =
            normalize_file(Path::new("cheatsheets/nmap"), cheat_raw, "cheat").expect("cheat");
        assert_eq!(cheat_doc.title, "Nmap");
        assert!(cheat_doc.markdown.contains("nmap -sV -sC"));
    }

    #[test]
    fn normalizes_arsenal_yaml_cheat_file() {
        let raw = r#"tool: certipy
tags: [active-directory, adcs, kerberos]
actions:
  - title: certipy - find vulnerable templates
    desc: |
      Enumerate AD CS templates for ESC1-ESC8.
    command: "certipy find -u {{username}}@{{domain}} -dc-ip {{dc_ip}} -output {{prefix|results}}"
"#;
        let doc = normalize_file(Path::new("certipy.yaml"), raw, "arsenal").expect("arsenal");
        assert_eq!(doc.title, "certipy");
        assert!(doc.markdown.contains("**Tags:** `active-directory` `adcs` `kerberos`"));
        assert!(doc.markdown.contains("## certipy - find vulnerable templates"));
        assert!(doc.markdown.contains("```bash\ncertipy find -u {{username}}@{{domain}}"));
    }

    #[test]
    fn normalizes_mitre_attack_stix_json() {
        let raw = r#"{
          "type": "bundle",
          "objects": [{
            "type": "attack-pattern",
            "name": "Kerberoasting",
            "description": "Adversaries may abuse a valid Kerberos ticket-granting ticket to request service tickets.",
            "x_mitre_platforms": ["Windows"],
            "x_mitre_detection": "Monitor Event ID 4769 for RC4 encryption.",
            "kill_chain_phases": [{"phase_name": "credential-access"}],
            "external_references": [
              {"source_name": "mitre-attack", "external_id": "T1558.003", "url": "https://attack.mitre.org/techniques/T1558/003"}
            ]
          }]
        }"#;
        let doc = normalize_file(Path::new("attack-pattern--123.json"), raw, "mitre").expect("mitre");
        assert_eq!(doc.title, "T1558.003 — Kerberoasting");
        assert!(doc.markdown.contains("## Technique Overview"));
        assert!(doc.markdown.contains("## Detection & Telemetry"));
        assert!(doc.markdown.contains("[MITRE ATT&CK T1558.003](https://attack.mitre.org/techniques/T1558/003)"));
    }
}
