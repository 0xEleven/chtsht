use crate::core::models::CodeBlock;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use std::collections::BTreeMap;

/// Parse fenced and indented code blocks from Markdown via `pulldown-cmark` AST,
/// preserving language tag, enclosing heading, and approximate start line.
pub fn extract_code_blocks(markdown: &str) -> Vec<CodeBlock> {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);

    let parser = Parser::new_ext(markdown, options).into_offset_iter();

    let mut blocks = Vec::new();
    let mut current_heading = String::from("Document");
    let mut in_heading = false;
    let mut heading_buf = String::new();

    let mut in_code = false;
    let mut code_lang = String::new();
    let mut code_buf = String::new();
    let mut code_line = 1usize;

    for (event, range) in parser {
        match event {
            Event::Start(Tag::Heading { .. }) => {
                in_heading = true;
                heading_buf.clear();
            }
            Event::End(TagEnd::Heading(_)) => {
                in_heading = false;
                let trimmed = heading_buf.trim();
                if !trimmed.is_empty() {
                    current_heading = trimmed.to_string();
                }
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                in_code = true;
                code_buf.clear();
                code_line = byte_offset_to_line(markdown, range.start);
                code_lang = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split_whitespace()
                        .next()
                        .unwrap_or("text")
                        .to_string(),
                    CodeBlockKind::Indented => "text".to_string(),
                };
                if code_lang.is_empty() {
                    code_lang = "text".to_string();
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                if in_code {
                    let trimmed = code_buf.trim_end().to_string();
                    if !trimmed.is_empty() {
                        let index = blocks.len();
                        blocks.push(CodeBlock {
                            index,
                            language: code_lang.clone(),
                            raw_code: trimmed,
                            heading: current_heading.clone(),
                            line_start: code_line,
                        });
                    }
                    in_code = false;
                }
            }
            Event::Text(text) | Event::Code(text) => {
                if in_heading {
                    heading_buf.push_str(&text);
                } else if in_code {
                    code_buf.push_str(&text);
                }
            }
            _ => {}
        }
    }

    blocks
}

/// Inject runtime variables from `vars.toml` into a code block.
///
/// Replaces `<KEY>`, `{{KEY}}`, `{{key|default}}` (case-insensitive, with arsenal-ng default
/// fallback), `${KEY}`, and standalone `$KEY` patterns.
pub fn inject_variables(raw_code: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = replace_mustache_placeholders(raw_code, vars);
    for (key, value) in vars {
        if key.is_empty() {
            continue;
        }
        let angle = format!("<{key}>");
        let angle_lower = format!("<{}>", key.to_ascii_lowercase());
        let dollar_braces = format!("${{{key}}}");

        out = out.replace(&angle, value);
        out = out.replace(&angle_lower, value);
        out = out.replace(&dollar_braces, value);
        out = replace_dollar_var(&out, key, value);
    }
    out
}

/// Resolve `{{name}}` and `{{name|default}}` placeholders (case-insensitive against `vars.toml`,
/// falling back to `default` when provided and no runtime variable is set).
fn replace_mustache_placeholders(input: &str, vars: &BTreeMap<String, String>) -> String {
    if !input.contains("{{") {
        return input.to_string();
    }

    let mut out = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };

        let inner = &after_open[..end];
        let (raw_name, default_val) = match inner.split_once('|') {
            Some((name, def)) => (name.trim(), Some(def)),
            None => (inner.trim(), None),
        };

        if let Some(val) = lookup_var_ci(vars, raw_name) {
            out.push_str(val);
        } else if let Some(def) = default_val {
            out.push_str(def);
        } else {
            out.push_str("{{");
            out.push_str(inner);
            out.push_str("}}");
        }

        rest = &after_open[end + 2..];
    }

    out.push_str(rest);
    out
}

fn lookup_var_ci<'a>(vars: &'a BTreeMap<String, String>, raw_name: &str) -> Option<&'a str> {
    if raw_name.is_empty() {
        return None;
    }
    if let Some(v) = vars.get(raw_name) {
        return Some(v.as_str());
    }
    let upper = raw_name.to_ascii_uppercase();
    if let Some(v) = vars.get(&upper) {
        return Some(v.as_str());
    }
    for (k, v) in vars {
        if k.eq_ignore_ascii_case(raw_name) {
            return Some(v.as_str());
        }
    }
    // Common arsenal-ng placeholder aliases mapped to standard chtsht vars.toml keys
    let alias = match upper.as_str() {
        "IP" | "TARGET" | "TARGET_IP" | "RHOST" | "DC_IP" => Some("HOST"),
        "USERNAME" => Some("USER"),
        "PASSWORD" => Some("PASS"),
        _ => None,
    };
    alias.and_then(|a| vars.get(a).map(String::as_str))
}

fn replace_dollar_var(input: &str, key: &str, value: &str) -> String {
    let needle = format!("${key}");
    if !input.contains(&needle) {
        return input.to_string();
    }

    let bytes = input.as_bytes();
    let needle_bytes = needle.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i..].starts_with(needle_bytes) {
            let after_idx = i + needle_bytes.len();
            let boundary_ok = after_idx == bytes.len()
                || !(bytes[after_idx].is_ascii_alphanumeric() || bytes[after_idx] == b'_');
            if boundary_ok {
                out.push_str(value);
                i = after_idx;
                continue;
            }
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn byte_offset_to_line(src: &str, offset: usize) -> usize {
    let clamped = offset.min(src.len());
    src[..clamped].bytes().filter(|&b| b == b'\n').count() + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_blocks_and_substitutes_variables() {
        let md = r#"
# Networking

## Port Check

```bash
nc -zv <HOST> <PORT>
curl http://${HOST}:$PORT/api
```

## Notes
No code here.

```python
print("{{USER}}")
```
"#;
        let blocks = extract_code_blocks(md);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].language, "bash");
        assert_eq!(blocks[0].heading, "Port Check");
        assert_eq!(blocks[1].language, "python");

        let mut vars = BTreeMap::new();
        vars.insert("HOST".to_string(), "10.0.0.5".to_string());
        vars.insert("PORT".to_string(), "8443".to_string());
        vars.insert("USER".to_string(), "alice".to_string());

        let rendered0 = inject_variables(&blocks[0].raw_code, &vars);
        assert_eq!(
            rendered0,
            "nc -zv 10.0.0.5 8443\ncurl http://10.0.0.5:8443/api"
        );

        let rendered1 = inject_variables(&blocks[1].raw_code, &vars);
        assert_eq!(rendered1, "print(\"alice\")");

        // Arsenal-ng {{arg|default}} and case-insensitive alias substitution
        let arsenal_cmd = "nmap -p {{ports|1-65535}} -T{{level|4}} {{target}} --user {{username}}";
        let rendered_arsenal = inject_variables(arsenal_cmd, &vars);
        assert_eq!(
            rendered_arsenal,
            "nmap -p 1-65535 -T4 10.0.0.5 --user alice"
        );
    }
}
