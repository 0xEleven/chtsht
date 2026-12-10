use crate::tui::theme::ThemePalette;
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use syntect::easy::HighlightLines;
use syntect::highlighting::ThemeSet;
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

/// A clickable hyperlink/reference tracked at its exact visual line in the Reader.
#[derive(Debug, Clone)]
pub struct RenderedLink {
    pub line: usize,
    pub label: String,
    pub url: String,
}

/// A rendered fenced/indented code block tracked by its exact visual line span for one-click copy.
#[derive(Debug, Clone)]
pub struct RenderedCodeBlock {
    pub start_line: usize,
    pub end_line: usize,
    pub language: String,
    pub raw_code: String,
}

/// A Markdown heading tracked at its exact visual line for instant Table of Contents (`t`) jump.
#[derive(Debug, Clone)]
pub struct RenderedHeading {
    pub line: usize,
    pub level: u8,
    pub text: String,
}

/// Compiled Markdown output with exact visual-line metadata for mouse clicks, TOC, and `Ctrl+F`.
#[derive(Debug, Clone, Default)]
pub struct RenderedDocument {
    pub text: Text<'static>,
    pub links: Vec<RenderedLink>,
    pub code_blocks: Vec<RenderedCodeBlock>,
    pub headings: Vec<RenderedHeading>,
    pub find_matches: Vec<usize>,
}

/// Compiles CommonMark documents into syntax-highlighted, pre-wrapped `ratatui::text::Text`.
pub struct MarkdownRenderer {
    syntax_set: SyntaxSet,
    theme_set: ThemeSet,
}

impl MarkdownRenderer {
    pub fn new() -> Self {
        Self {
            syntax_set: SyntaxSet::load_defaults_newlines(),
            theme_set: ThemeSet::load_defaults(),
        }
    }

    /// Render Markdown with exact viewport wrapping (`wrap_width`), clickable links & code blocks,
    /// heading outline, and optional `Ctrl+F` in-document match highlighting.
    pub fn render_with_meta(
        &self,
        markdown: &str,
        theme: &ThemePalette,
        wrap_width: usize,
        find_query: Option<&str>,
    ) -> RenderedDocument {
        let max_width = wrap_width.max(24);
        let mut options = Options::empty();
        options.insert(Options::ENABLE_TABLES);
        options.insert(Options::ENABLE_STRIKETHROUGH);
        options.insert(Options::ENABLE_TASKLISTS);

        let parser = Parser::new_ext(markdown, options);
        let mut lines: Vec<Line<'static>> = Vec::new();
        let mut current_spans: Vec<Span<'static>> = Vec::new();
        let mut pending_links: Vec<(String, String)> = Vec::new();
        let mut links: Vec<RenderedLink> = Vec::new();
        let mut code_blocks: Vec<RenderedCodeBlock> = Vec::new();
        let mut headings: Vec<RenderedHeading> = Vec::new();

        let mut style_stack: Vec<Style> = vec![Style::default().fg(theme.text)];
        let mut heading_level: Option<u8> = None;
        let mut heading_buf = String::new();
        let mut in_blockquote = false;
        let mut list_depth: usize = 0;

        let mut active_link_url: Option<String> = None;
        let mut active_link_label = String::new();

        let mut in_code_block = false;
        let mut code_lang = String::new();
        let mut code_buffer = String::new();

        let mut in_table_row = false;
        let mut table_cells: Vec<String> = Vec::new();
        let mut cell_buf = String::new();
        let mut in_table_cell = false;

        let quote_bar_color = theme.secondary;

        let flush_line = |lines: &mut Vec<Line<'static>>,
                          spans: &mut Vec<Span<'static>>,
                          pending_links: &mut Vec<(String, String)>,
                          links: &mut Vec<RenderedLink>,
                          quote: bool| {
            if spans.is_empty() {
                pending_links.clear();
                return;
            }
            let start_visual_line = lines.len();
            let taken = std::mem::take(spans);
            let wrapped = wrap_spans(taken, max_width, quote, quote_bar_color);
            let end_visual_line = start_visual_line + wrapped.len().saturating_sub(1);
            lines.extend(wrapped);

            for (label, url) in pending_links.drain(..) {
                // Attach the link to its exact rendered visual line (if paragraph wrapped, find exact line)
                let matched_line = (start_visual_line..=end_visual_line)
                    .find(|&ln| {
                        let line_txt: String =
                            lines[ln].spans.iter().map(|s| s.content.as_ref()).collect();
                        line_txt.contains(&label) || line_txt.contains(&url)
                    })
                    .unwrap_or(start_visual_line);
                links.push(RenderedLink {
                    line: matched_line,
                    label,
                    url,
                });
            }
        };

        for event in parser {
            match event {
                Event::Start(Tag::Heading { level, .. }) => {
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                    );
                    if !lines.is_empty() {
                        lines.push(Line::default());
                    }
                    let lvl = heading_to_u8(level);
                    heading_level = Some(lvl);
                    heading_buf.clear();
                    let prefix = match lvl {
                        1 => "█ ",
                        2 => "▸ ",
                        3 => "• ",
                        _ => "◦ ",
                    };
                    let style = theme.heading(lvl);
                    style_stack.push(style);
                    current_spans.push(Span::styled(prefix.to_string(), style));
                }
                Event::End(TagEnd::Heading(_)) => {
                    let heading_line = lines.len();
                    let lvl = heading_level.unwrap_or(2);
                    let clean_heading = heading_buf.trim().to_string();
                    if !clean_heading.is_empty() {
                        headings.push(RenderedHeading {
                            line: heading_line,
                            level: lvl,
                            text: clean_heading,
                        });
                    }
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                    );
                    if heading_level == Some(1) {
                        let rule_len = max_width.min(60);
                        lines.push(Line::from(Span::styled(
                            "━".repeat(rule_len),
                            Style::default().fg(theme.border),
                        )));
                    }
                    lines.push(Line::default());
                    heading_level = None;
                    heading_buf.clear();
                    style_stack.pop();
                }
                Event::Start(Tag::Paragraph) => {}
                Event::End(TagEnd::Paragraph) => {
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                    );
                    lines.push(Line::default());
                }
                Event::Start(Tag::BlockQuote(_)) => {
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                    );
                    in_blockquote = true;
                    style_stack.push(
                        Style::default()
                            .fg(theme.muted)
                            .add_modifier(Modifier::ITALIC),
                    );
                }
                Event::End(TagEnd::BlockQuote(_)) => {
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                    );
                    in_blockquote = false;
                    style_stack.pop();
                    lines.push(Line::default());
                }
                Event::Start(Tag::List(_)) => {
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                    );
                    list_depth += 1;
                }
                Event::End(TagEnd::List(_)) => {
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                    );
                    list_depth = list_depth.saturating_sub(1);
                    if list_depth == 0 {
                        lines.push(Line::default());
                    }
                }
                Event::Start(Tag::Item) => {
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                    );
                    let indent = "  ".repeat(list_depth.saturating_sub(1));
                    current_spans.push(Span::styled(
                        format!("{indent}• "),
                        Style::default().fg(theme.accent),
                    ));
                }
                Event::End(TagEnd::Item) => {
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                    );
                }
                Event::Start(Tag::Emphasis) => {
                    let cur = current_style(&style_stack, theme).add_modifier(Modifier::ITALIC);
                    style_stack.push(cur);
                }
                Event::End(TagEnd::Emphasis) => {
                    style_stack.pop();
                }
                Event::Start(Tag::Strong) => {
                    let cur = current_style(&style_stack, theme)
                        .fg(theme.warning)
                        .add_modifier(Modifier::BOLD);
                    style_stack.push(cur);
                }
                Event::End(TagEnd::Strong) => {
                    style_stack.pop();
                }
                Event::Start(Tag::Link { dest_url, .. }) => {
                    let cur = Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::UNDERLINED);
                    style_stack.push(cur);
                    let url_str = dest_url.into_string();
                    if url_str.starts_with("http://") || url_str.starts_with("https://") {
                        active_link_url = Some(url_str);
                        active_link_label.clear();
                    }
                }
                Event::End(TagEnd::Link) => {
                    style_stack.pop();
                    if let Some(url) = active_link_url.take() {
                        let label = if active_link_label.trim().is_empty() {
                            url.clone()
                        } else {
                            active_link_label.trim().to_string()
                        };
                        pending_links.push((label, url));
                        current_spans.push(Span::styled("↗", Style::default().fg(theme.accent)));
                        active_link_label.clear();
                    }
                }
                Event::Start(Tag::CodeBlock(kind)) => {
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                    );
                    in_code_block = true;
                    code_buffer.clear();
                    code_lang = match kind {
                        CodeBlockKind::Fenced(info) => {
                            info.split_whitespace().next().unwrap_or("text").to_string()
                        }
                        CodeBlockKind::Indented => "text".to_string(),
                    };
                }
                Event::End(TagEnd::CodeBlock) => {
                    if in_code_block {
                        let start_line = lines.len();
                        self.push_highlighted_code(
                            &mut lines,
                            &code_lang,
                            &code_buffer,
                            theme,
                            max_width,
                        );
                        let end_line = lines.len().saturating_sub(2).max(start_line);
                        let trimmed_code = code_buffer.trim_end().to_string();
                        if !trimmed_code.is_empty() {
                            code_blocks.push(RenderedCodeBlock {
                                start_line,
                                end_line,
                                language: if code_lang.is_empty() {
                                    "text".to_string()
                                } else {
                                    code_lang.clone()
                                },
                                raw_code: trimmed_code,
                            });
                        }
                        in_code_block = false;
                        code_buffer.clear();
                    }
                }
                Event::Start(Tag::Table(_)) => {
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                    );
                }
                Event::End(TagEnd::Table) => {
                    lines.push(Line::default());
                }
                Event::Start(Tag::TableHead) | Event::Start(Tag::TableRow) => {
                    in_table_row = true;
                    table_cells.clear();
                }
                Event::End(TagEnd::TableHead) => {
                    in_table_row = false;
                    let joined = table_cells.join(" │ ");
                    lines.push(Line::from(Span::styled(
                        format!("│ {joined} │"),
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    )));
                    lines.push(Line::from(Span::styled(
                        "─".repeat((joined.len() + 4).min(max_width)),
                        Style::default().fg(theme.border),
                    )));
                    table_cells.clear();
                }
                Event::End(TagEnd::TableRow) => {
                    in_table_row = false;
                    let joined = table_cells.join(" │ ");
                    lines.push(Line::from(Span::styled(
                        format!("│ {joined} │"),
                        Style::default().fg(theme.text),
                    )));
                    table_cells.clear();
                }
                Event::Start(Tag::TableCell) => {
                    in_table_cell = true;
                    cell_buf.clear();
                }
                Event::End(TagEnd::TableCell) => {
                    in_table_cell = false;
                    table_cells.push(cell_buf.trim().to_string());
                    cell_buf.clear();
                }
                Event::Code(inline) => {
                    if heading_level.is_some() {
                        heading_buf.push_str(&inline);
                    }
                    if in_table_cell {
                        cell_buf.push_str(&inline);
                    } else {
                        current_spans.push(Span::styled(
                            format!(" {inline} "),
                            Style::default().fg(theme.inline_code_fg).bg(theme.code_bg),
                        ));
                    }
                }
                Event::Text(text) => {
                    if in_code_block {
                        code_buffer.push_str(&text);
                    } else if in_table_cell && in_table_row {
                        cell_buf.push_str(&text);
                    } else {
                        let text_str = text.into_string();
                        if heading_level.is_some() {
                            heading_buf.push_str(&text_str);
                        }
                        if active_link_url.is_some() {
                            active_link_label.push_str(&text_str);
                        } else {
                            for token in text_str.split_whitespace() {
                                let clean = token.trim_matches(|c: char| {
                                    matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | ',' | ';' | '"')
                                });
                                if (clean.starts_with("https://") || clean.starts_with("http://"))
                                    && clean.len() > 10
                                {
                                    pending_links.push((clean.to_string(), clean.to_string()));
                                }
                            }
                        }
                        let style = current_style(&style_stack, theme);
                        current_spans.push(Span::styled(text_str, style));
                    }
                }
                Event::Html(raw_html) | Event::InlineHtml(raw_html) => {
                    let lower = raw_html.trim().to_ascii_lowercase();
                    if lower.starts_with("<br") {
                        flush_line(
                            &mut lines,
                            &mut current_spans,
                            &mut pending_links,
                            &mut links,
                            in_blockquote,
                        );
                    } else {
                        let stripped = strip_simple_html_tags(&raw_html);
                        let clean = stripped.trim();
                        if !clean.is_empty() {
                            if lower.contains("<summary") {
                                flush_line(
                                    &mut lines,
                                    &mut current_spans,
                                    &mut pending_links,
                                    &mut links,
                                    in_blockquote,
                                );
                                headings.push(RenderedHeading {
                                    line: lines.len(),
                                    level: 4,
                                    text: clean.to_string(),
                                });
                                lines.push(Line::from(Span::styled(
                                    format!("◦ {clean}"),
                                    theme.heading(4),
                                )));
                            } else {
                                current_spans.push(Span::styled(
                                    clean.to_string(),
                                    current_style(&style_stack, theme),
                                ));
                            }
                        }
                    }
                }
                Event::SoftBreak => {
                    if in_table_cell {
                        cell_buf.push(' ');
                    } else {
                        current_spans.push(Span::raw(" "));
                    }
                }
                Event::HardBreak => {
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                    );
                }
                Event::Rule => {
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                    );
                    lines.push(Line::from(Span::styled(
                        "─".repeat(max_width.min(60)),
                        Style::default().fg(theme.border),
                    )));
                    lines.push(Line::default());
                }
                Event::TaskListMarker(checked) => {
                    let marker = if checked { "[x] " } else { "[ ] " };
                    current_spans.push(Span::styled(
                        marker.to_string(),
                        Style::default().fg(theme.success),
                    ));
                }
                _ => {}
            }
        }

        flush_line(
            &mut lines,
            &mut current_spans,
            &mut pending_links,
            &mut links,
            in_blockquote,
        );

        let mut find_matches = Vec::new();
        if let Some(q) = find_query.map(str::trim).filter(|s| !s.is_empty()) {
            let needle = q.to_ascii_lowercase();
            let match_style = Style::default()
                .fg(theme.modal_bg)
                .bg(theme.warning)
                .add_modifier(Modifier::BOLD);
            for (idx, line) in lines.iter_mut().enumerate() {
                if highlight_line_matches(line, &needle, match_style) {
                    find_matches.push(idx);
                }
            }
        }

        RenderedDocument {
            text: Text::from(lines),
            links,
            code_blocks,
            headings,
            find_matches,
        }
    }

    fn push_highlighted_code(
        &self,
        lines: &mut Vec<Line<'static>>,
        lang: &str,
        code: &str,
        theme: &ThemePalette,
        max_width: usize,
    ) {
        let label = if lang.is_empty() { "text" } else { lang };
        lines.push(Line::from(vec![
            Span::styled("╭─ ", Style::default().fg(theme.border)),
            Span::styled(
                label.to_string(),
                Style::default()
                    .fg(theme.warning)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  click or `y` to copy", theme.muted_style()),
        ]));

        let syntax = self
            .syntax_set
            .find_syntax_by_token(label)
            .or_else(|| self.syntax_set.find_syntax_by_extension(label))
            .unwrap_or_else(|| self.syntax_set.find_syntax_plain_text());

        let syn_theme = self
            .theme_set
            .themes
            .get(theme.syntect_theme)
            .or_else(|| self.theme_set.themes.get("base16-ocean.dark"))
            .or_else(|| self.theme_set.themes.values().next());

        let code_width = max_width.saturating_sub(2).max(20);

        if let Some(syn_theme) = syn_theme {
            let mut highlighter = HighlightLines::new(syntax, syn_theme);
            for line_str in LinesWithEndings::from(code) {
                let mut raw_spans = Vec::new();
                match highlighter.highlight_line(line_str, &self.syntax_set) {
                    Ok(ranges) => {
                        for (style, slice) in ranges {
                            let clean = slice.trim_end_matches(['\r', '\n']);
                            if !clean.is_empty() {
                                let fg = Color::Rgb(
                                    style.foreground.r,
                                    style.foreground.g,
                                    style.foreground.b,
                                );
                                raw_spans.push(Span::styled(
                                    clean.to_string(),
                                    Style::default().fg(fg).bg(theme.code_bg),
                                ));
                            }
                        }
                    }
                    Err(_) => {
                        raw_spans.push(Span::styled(
                            line_str.trim_end_matches(['\r', '\n']).to_string(),
                            Style::default().fg(theme.text).bg(theme.code_bg),
                        ));
                    }
                }
                if raw_spans.is_empty() {
                    lines.push(Line::from(Span::styled(
                        "│ ",
                        Style::default().fg(theme.border),
                    )));
                } else {
                    for wrapped_line in wrap_code_spans(raw_spans, code_width, theme.border) {
                        lines.push(wrapped_line);
                    }
                }
            }
        } else {
            for line_str in code.lines() {
                let raw_spans = vec![Span::styled(
                    line_str.to_string(),
                    Style::default().fg(theme.text).bg(theme.code_bg),
                )];
                for wrapped_line in wrap_code_spans(raw_spans, code_width, theme.border) {
                    lines.push(wrapped_line);
                }
            }
        }

        let bar_len = max_width.saturating_sub(1).min(48);
        lines.push(Line::from(Span::styled(
            format!("╰{}", "─".repeat(bar_len)),
            Style::default().fg(theme.border),
        )));
        lines.push(Line::default());
    }
}

impl Default for MarkdownRenderer {
    fn default() -> Self {
        Self::new()
    }
}

/// Deterministically word-wrap styled spans to `max_width` so rendered visual line indices
/// match mouse coordinates 1:1.
fn wrap_spans(
    spans: Vec<Span<'static>>,
    max_width: usize,
    quote: bool,
    quote_color: Color,
) -> Vec<Line<'static>> {
    let prefix_w = if quote { 2 } else { 0 };
    let limit = max_width.saturating_sub(prefix_w).max(16);

    let mut out_lines: Vec<Line<'static>> = Vec::new();
    let mut cur_spans: Vec<Span<'static>> = Vec::new();
    let mut cur_w = 0usize;

    let push_finished = |out: &mut Vec<Line<'static>>, row: &mut Vec<Span<'static>>| {
        if quote {
            let mut prefixed = vec![Span::styled("▎ ", Style::default().fg(quote_color))];
            prefixed.append(row);
            out.push(Line::from(prefixed));
        } else {
            out.push(Line::from(std::mem::take(row)));
        }
    };

    for span in spans {
        let style = span.style;
        let text = span.content.into_owned();
        if text.is_empty() {
            continue;
        }

        // Split preserving whitespace tokens for clean word boundaries
        let mut start = 0usize;
        let bytes = text.as_bytes();
        while start < text.len() {
            let is_ws = bytes[start].is_ascii_whitespace();
            let mut end = start;
            while end < text.len() && (bytes[end].is_ascii_whitespace() == is_ws) {
                end += 1;
                while end < text.len() && !text.is_char_boundary(end) {
                    end += 1;
                }
            }
            let chunk = &text[start..end];
            start = end;

            let chunk_w = chunk.chars().count();
            if cur_w > 0 && cur_w + chunk_w > limit {
                push_finished(&mut out_lines, &mut cur_spans);
                cur_w = 0;
                if is_ws {
                    continue;
                }
            }

            if chunk_w > limit {
                // Hard-break ultra-long tokens (like URLs) across visual lines
                let mut part = String::new();
                for ch in chunk.chars() {
                    if cur_w >= limit && !part.is_empty() {
                        cur_spans.push(Span::styled(std::mem::take(&mut part), style));
                        push_finished(&mut out_lines, &mut cur_spans);
                        cur_w = 0;
                    }
                    part.push(ch);
                    cur_w += 1;
                }
                if !part.is_empty() {
                    cur_spans.push(Span::styled(part, style));
                }
            } else {
                cur_spans.push(Span::styled(chunk.to_string(), style));
                cur_w += chunk_w;
            }
        }
    }

    if !cur_spans.is_empty() {
        push_finished(&mut out_lines, &mut cur_spans);
    }

    out_lines
}

fn wrap_code_spans(
    spans: Vec<Span<'static>>,
    max_width: usize,
    border_color: Color,
) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let mut cur = vec![Span::styled("│ ", Style::default().fg(border_color))];
    let mut cur_w = 0usize;

    for span in spans {
        let style = span.style;
        let mut buf = String::new();
        for ch in span.content.chars() {
            if cur_w >= max_width && !buf.is_empty() {
                cur.push(Span::styled(std::mem::take(&mut buf), style));
                out.push(Line::from(cur));
                cur = vec![Span::styled("│ ", Style::default().fg(border_color))];
                cur_w = 0;
            }
            buf.push(ch);
            cur_w += 1;
        }
        if !buf.is_empty() {
            cur.push(Span::styled(buf, style));
        }
    }

    if cur.len() > 1 || out.is_empty() {
        out.push(Line::from(cur));
    }
    out
}

/// Highlight all case-insensitive occurrences of `needle` inside a rendered `Line`.
fn highlight_line_matches(line: &mut Line<'static>, needle: &str, highlight: Style) -> bool {
    let mut matched = false;
    let mut new_spans: Vec<Span<'static>> = Vec::with_capacity(line.spans.len());

    for span in std::mem::take(&mut line.spans) {
        let text = span.content.into_owned();
        let lower = text.to_ascii_lowercase();
        if !lower.contains(needle) {
            new_spans.push(Span::styled(text, span.style));
            continue;
        }
        matched = true;
        // Safe byte-offset highlighting when ASCII-lowercasing preserves length
        if lower.len() == text.len() {
            let mut pos = 0usize;
            while let Some(rel) = lower[pos..].find(needle) {
                let abs = pos + rel;
                if abs > pos {
                    new_spans.push(Span::styled(text[pos..abs].to_string(), span.style));
                }
                let end = abs + needle.len();
                new_spans.push(Span::styled(text[abs..end].to_string(), highlight));
                pos = end;
            }
            if pos < text.len() {
                new_spans.push(Span::styled(text[pos..].to_string(), span.style));
            }
        } else {
            new_spans.push(Span::styled(text, highlight));
        }
    }

    line.spans = new_spans;
    matched
}

fn strip_simple_html_tags(raw: &str) -> String {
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
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn current_style(stack: &[Style], theme: &ThemePalette) -> Style {
    stack
        .last()
        .copied()
        .unwrap_or_else(|| Style::default().fg(theme.text))
}

fn heading_to_u8(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}
