use crate::tui::theme::ThemePalette;
use pulldown_cmark::{
    BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd,
};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use syntect::easy::HighlightLines;
use syntect::highlighting::ThemeSet;
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

/// Number of vertical terminal rows reserved for each inline image preview inside the Reader.
pub const INLINE_IMAGE_ROWS: usize = 12;

/// Classification of a clickable link inside the Markdown Reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkKind {
    /// External `http://` or `https://` URL (opens in browser / right-click fetches in-app).
    External,
    /// In-document `#section` Table of Contents anchor (jumps straight to heading).
    Anchor,
    /// Relative Markdown/doc link inside the same repository (e.g. `./foo.md` or `../bar/README.md`).
    RelativeDoc,
}

/// A clickable hyperlink, TOC anchor, or internal doc reference tracked at its exact visual line.
#[derive(Debug, Clone)]
pub struct RenderedLink {
    pub line: usize,
    pub label: String,
    pub url: String,
    pub kind: LinkKind,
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

/// A Markdown/HTML image tracked at its exact visual line span for inline graphics & lightbox zoom.
#[derive(Debug, Clone)]
pub struct RenderedImage {
    pub start_line: usize,
    pub image_start_line: usize,
    pub image_height: usize,
    pub end_line: usize,
    pub alt: String,
    pub src: String,
    pub cache_key: String,
}

/// Compiled Markdown output with exact visual-line metadata for mouse clicks, images, TOC, and `Ctrl+F`.
#[derive(Debug, Clone, Default)]
pub struct RenderedDocument {
    pub text: Text<'static>,
    pub links: Vec<RenderedLink>,
    pub code_blocks: Vec<RenderedCodeBlock>,
    pub headings: Vec<RenderedHeading>,
    pub images: Vec<RenderedImage>,
    pub find_matches: Vec<usize>,
}

/// Compiles CommonMark + GFM documents into syntax-highlighted, pre-wrapped `ratatui::text::Text`.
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

    /// Render Markdown with exact viewport wrapping (`wrap_width`), clickable links, images & code
    /// blocks, heading outline, aligned tables, callouts, and optional `Ctrl+F` match highlighting.
    pub fn render_with_meta(
        &self,
        markdown: &str,
        theme: &ThemePalette,
        wrap_width: usize,
        find_query: Option<&str>,
        inline_images: bool,
    ) -> RenderedDocument {
        let max_width = wrap_width.max(24);
        let mut options = Options::empty();
        options.insert(Options::ENABLE_TABLES);
        options.insert(Options::ENABLE_STRIKETHROUGH);
        options.insert(Options::ENABLE_TASKLISTS);
        options.insert(Options::ENABLE_FOOTNOTES);
        options.insert(Options::ENABLE_GFM);

        let parser = Parser::new_ext(markdown, options);
        let mut lines: Vec<Line<'static>> = Vec::new();
        let mut current_spans: Vec<Span<'static>> = Vec::new();
        let mut pending_links: Vec<(String, String, LinkKind)> = Vec::new();
        let mut links: Vec<RenderedLink> = Vec::new();
        let mut code_blocks: Vec<RenderedCodeBlock> = Vec::new();
        let mut headings: Vec<RenderedHeading> = Vec::new();
        let mut images: Vec<RenderedImage> = Vec::new();

        let mut style_stack: Vec<Style> = vec![Style::default().fg(theme.text)];
        let mut heading_level: Option<u8> = None;
        let mut heading_buf = String::new();
        let mut in_blockquote = false;
        let mut quote_bar_color = theme.secondary;
        let mut quote_check_callout = false;
        let mut list_stack: Vec<Option<u64>> = Vec::new();

        let mut active_link: Option<(String, LinkKind)> = None;
        let mut active_link_label = String::new();

        let mut active_image_src: Option<String> = None;
        let mut active_image_alt = String::new();

        let mut in_code_block = false;
        let mut code_lang = String::new();
        let mut code_buffer = String::new();

        let mut in_table_head = false;
        let mut in_table_row = false;
        let mut in_table_cell = false;
        let mut table_header: Vec<String> = Vec::new();
        let mut table_rows: Vec<Vec<String>> = Vec::new();
        let mut table_cells: Vec<String> = Vec::new();
        let mut cell_buf = String::new();

        let flush_line = |lines: &mut Vec<Line<'static>>,
                          spans: &mut Vec<Span<'static>>,
                          pending_links: &mut Vec<(String, String, LinkKind)>,
                          links: &mut Vec<RenderedLink>,
                          quote: bool,
                          bar_color: Color| {
            if spans.is_empty() {
                pending_links.clear();
                return;
            }
            let start_visual_line = lines.len();
            let taken = std::mem::take(spans);
            let wrapped = wrap_spans(taken, max_width, quote, bar_color);
            let end_visual_line = start_visual_line + wrapped.len().saturating_sub(1);
            lines.extend(wrapped);

            for (label, url, kind) in pending_links.drain(..) {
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
                    kind,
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
                        quote_bar_color,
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
                        quote_bar_color,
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
                    if in_blockquote && quote_check_callout {
                        quote_check_callout = false;
                        if let Some(color) = rewrite_obsidian_callout(&mut current_spans, theme) {
                            quote_bar_color = color;
                        }
                    }
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                        quote_bar_color,
                    );
                    lines.push(Line::default());
                }
                Event::Start(Tag::BlockQuote(kind)) => {
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                        quote_bar_color,
                    );
                    in_blockquote = true;
                    if let Some(alert_kind) = kind {
                        let (label, color) = match alert_kind {
                            BlockQuoteKind::Note => ("ℹ NOTE", theme.accent),
                            BlockQuoteKind::Tip => ("✦ TIP", theme.success),
                            BlockQuoteKind::Important => ("◆ IMPORTANT", theme.secondary),
                            BlockQuoteKind::Warning => ("▲ WARNING", theme.warning),
                            BlockQuoteKind::Caution => ("✖ CAUTION", theme.danger),
                        };
                        quote_bar_color = color;
                        quote_check_callout = false;
                        lines.push(Line::from(vec![
                            Span::styled("▎ ", Style::default().fg(color)),
                            Span::styled(
                                label.to_string(),
                                Style::default()
                                    .fg(color)
                                    .add_modifier(Modifier::BOLD),
                            ),
                        ]));
                    } else {
                        quote_bar_color = theme.secondary;
                        quote_check_callout = true;
                    }
                    style_stack.push(
                        Style::default()
                            .fg(theme.muted)
                            .add_modifier(Modifier::ITALIC),
                    );
                }
                Event::End(TagEnd::BlockQuote(_)) => {
                    if quote_check_callout {
                        if let Some(color) = rewrite_obsidian_callout(&mut current_spans, theme) {
                            quote_bar_color = color;
                        }
                    }
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                        quote_bar_color,
                    );
                    in_blockquote = false;
                    quote_bar_color = theme.secondary;
                    quote_check_callout = false;
                    style_stack.pop();
                    lines.push(Line::default());
                }
                Event::Start(Tag::List(start_num)) => {
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                        quote_bar_color,
                    );
                    list_stack.push(start_num);
                }
                Event::End(TagEnd::List(_)) => {
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                        quote_bar_color,
                    );
                    list_stack.pop();
                    if list_stack.is_empty() {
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
                        quote_bar_color,
                    );
                    let depth = list_stack.len().saturating_sub(1);
                    let indent = "  ".repeat(depth);
                    let bullet = match list_stack.last_mut() {
                        Some(Some(num)) => {
                            let cur = *num;
                            *num = cur.saturating_add(1);
                            format!("{indent}{cur}. ")
                        }
                        _ => {
                            let sym = match depth {
                                0 => "•",
                                1 => "◦",
                                _ => "▪",
                            };
                            format!("{indent}{sym} ")
                        }
                    };
                    current_spans.push(Span::styled(bullet, Style::default().fg(theme.accent)));
                }
                Event::End(TagEnd::Item) => {
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                        quote_bar_color,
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
                Event::Start(Tag::Strikethrough) => {
                    let cur = current_style(&style_stack, theme)
                        .fg(theme.muted)
                        .add_modifier(Modifier::CROSSED_OUT);
                    style_stack.push(cur);
                }
                Event::End(TagEnd::Strikethrough) => {
                    style_stack.pop();
                }
                Event::Start(Tag::Link { dest_url, .. }) => {
                    let url_str = dest_url.into_string().trim().to_string();
                    let lower = url_str.to_ascii_lowercase();
                    let kind = if lower.starts_with("http://") || lower.starts_with("https://") {
                        Some(LinkKind::External)
                    } else if url_str.starts_with('#') && url_str.len() > 1 {
                        Some(LinkKind::Anchor)
                    } else if !url_str.is_empty()
                        && !lower.starts_with("mailto:")
                        && !lower.starts_with("javascript:")
                        && !lower.starts_with("data:")
                    {
                        Some(LinkKind::RelativeDoc)
                    } else {
                        None
                    };
                    let color = match kind {
                        Some(LinkKind::Anchor) => theme.secondary,
                        Some(LinkKind::RelativeDoc) => theme.inline_code_fg,
                        _ => theme.accent,
                    };
                    let cur = Style::default()
                        .fg(color)
                        .add_modifier(Modifier::UNDERLINED);
                    style_stack.push(cur);
                    if let Some(k) = kind {
                        active_link = Some((url_str, k));
                        active_link_label.clear();
                    }
                }
                Event::End(TagEnd::Link) => {
                    style_stack.pop();
                    if let Some((url, kind)) = active_link.take() {
                        let label = if active_link_label.trim().is_empty() {
                            url.clone()
                        } else {
                            active_link_label.trim().to_string()
                        };
                        let (glyph, color) = match kind {
                            LinkKind::External => ("↗", theme.accent),
                            LinkKind::Anchor => ("↓", theme.secondary),
                            LinkKind::RelativeDoc => ("→", theme.inline_code_fg),
                        };
                        pending_links.push((label, url, kind));
                        current_spans.push(Span::styled(glyph, Style::default().fg(color)));
                        active_link_label.clear();
                    }
                }
                Event::Start(Tag::Image { dest_url, .. }) => {
                    active_image_src = Some(dest_url.into_string());
                    active_image_alt.clear();
                }
                Event::End(TagEnd::Image) => {
                    if let Some(src) = active_image_src.take() {
                        let alt = active_image_alt.trim().to_string();
                        active_image_alt.clear();
                        flush_line(
                            &mut lines,
                            &mut current_spans,
                            &mut pending_links,
                            &mut links,
                            in_blockquote,
                            quote_bar_color,
                        );
                        push_image_block(
                            &mut lines,
                            &mut images,
                            src,
                            alt,
                            theme,
                            max_width,
                            inline_images,
                        );
                    }
                }
                Event::Start(Tag::CodeBlock(kind)) => {
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                        quote_bar_color,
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
                        quote_bar_color,
                    );
                    table_header.clear();
                    table_rows.clear();
                }
                Event::End(TagEnd::Table) => {
                    push_aligned_table(&mut lines, &table_header, &table_rows, theme, max_width);
                    table_header.clear();
                    table_rows.clear();
                    lines.push(Line::default());
                }
                Event::Start(Tag::TableHead) => {
                    in_table_head = true;
                    in_table_row = true;
                    table_cells.clear();
                }
                Event::End(TagEnd::TableHead) => {
                    in_table_head = false;
                    in_table_row = false;
                    table_header = std::mem::take(&mut table_cells);
                }
                Event::Start(Tag::TableRow) => {
                    in_table_row = true;
                    table_cells.clear();
                }
                Event::End(TagEnd::TableRow) => {
                    in_table_row = false;
                    if !table_cells.is_empty() {
                        if in_table_head {
                            table_header = std::mem::take(&mut table_cells);
                        } else {
                            table_rows.push(std::mem::take(&mut table_cells));
                        }
                    }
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
                    if active_image_src.is_some() {
                        active_image_alt.push_str(&inline);
                    } else {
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
                }
                Event::Text(text) => {
                    if active_image_src.is_some() {
                        active_image_alt.push_str(&text);
                    } else if in_code_block {
                        code_buffer.push_str(&text);
                    } else if in_table_cell && in_table_row {
                        cell_buf.push_str(&text);
                    } else {
                        let text_str = text.into_string();
                        if heading_level.is_some() {
                            heading_buf.push_str(&text_str);
                        }

                        if active_link.is_some() {
                            active_link_label.push_str(&text_str);
                        } else {
                            for token in text_str.split_whitespace() {
                                let clean = token.trim_matches(|c: char| {
                                    matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | ',' | ';' | '"')
                                });
                                if (clean.starts_with("https://") || clean.starts_with("http://"))
                                    && clean.len() > 10
                                {
                                    pending_links.push((
                                        clean.to_string(),
                                        clean.to_string(),
                                        LinkKind::External,
                                    ));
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
                            quote_bar_color,
                        );
                    } else if lower.contains("<img") {
                        for (src, alt) in extract_html_images(&raw_html) {
                            flush_line(
                                &mut lines,
                                &mut current_spans,
                                &mut pending_links,
                                &mut links,
                                in_blockquote,
                                quote_bar_color,
                            );
                            push_image_block(
                                &mut lines,
                                &mut images,
                                src,
                                alt,
                                theme,
                                max_width,
                                inline_images,
                            );
                        }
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
                                    quote_bar_color,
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
                    } else if active_image_src.is_some() {
                        active_image_alt.push(' ');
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
                        quote_bar_color,
                    );
                }
                Event::Rule => {
                    flush_line(
                        &mut lines,
                        &mut current_spans,
                        &mut pending_links,
                        &mut links,
                        in_blockquote,
                        quote_bar_color,
                    );
                    lines.push(Line::from(Span::styled(
                        "─".repeat(max_width.min(60)),
                        Style::default().fg(theme.border),
                    )));
                    lines.push(Line::default());
                }
                Event::TaskListMarker(checked) => {
                    let marker = if checked { "[x] " } else { "[ ] " };
                    let color = if checked { theme.success } else { theme.muted };
                    current_spans.push(Span::styled(
                        marker.to_string(),
                        Style::default().fg(color),
                    ));
                }
                Event::FootnoteReference(label) => {
                    current_spans.push(Span::styled(
                        format!("[^{label}]"),
                        Style::default().fg(theme.secondary),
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
            quote_bar_color,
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
            images,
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

        let resolved_token = normalize_syntax_token(label);
        let syntax = self
            .syntax_set
            .find_syntax_by_token(resolved_token)
            .or_else(|| self.syntax_set.find_syntax_by_extension(resolved_token))
            .or_else(|| self.syntax_set.find_syntax_by_token(label))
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

/// Emit an inline image slot (or compact badge when `inline_images` is disabled) and record its
/// visual line span so `render_reader` can draw terminal pixel graphics cleanly over the slot.
fn push_image_block(
    lines: &mut Vec<Line<'static>>,
    images: &mut Vec<RenderedImage>,
    src: String,
    alt: String,
    theme: &ThemePalette,
    max_width: usize,
    inline_images: bool,
) {
    let trimmed_src = src.trim().to_string();
    if trimmed_src.is_empty() {
        return;
    }

    let display_label = if !alt.is_empty() {
        alt.clone()
    } else {
        trimmed_src
            .rsplit('/')
            .next()
            .unwrap_or(&trimmed_src)
            .split(['?', '#'])
            .next()
            .unwrap_or(&trimmed_src)
            .to_string()
    };
    let short_label: String = display_label.chars().take(max_width.saturating_sub(26).max(16)).collect();

    let start_line = lines.len();
    if inline_images {
        lines.push(Line::from(vec![
            Span::styled("╭─ 🖼 ", Style::default().fg(theme.accent)),
            Span::styled(
                short_label,
                Style::default()
                    .fg(theme.text)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  click or `i` to zoom", theme.muted_style()),
        ]));

        let image_start_line = lines.len();
        for _ in 0..INLINE_IMAGE_ROWS {
            lines.push(Line::default());
        }

        let bar_len = max_width.saturating_sub(1).min(48);
        lines.push(Line::from(Span::styled(
            format!("╰{}", "─".repeat(bar_len)),
            Style::default().fg(theme.border),
        )));
        let end_line = lines.len().saturating_sub(1);
        lines.push(Line::default());

        images.push(RenderedImage {
            start_line,
            image_start_line,
            image_height: INLINE_IMAGE_ROWS,
            end_line,
            alt,
            cache_key: trimmed_src.clone(),
            src: trimmed_src,
        });
    } else {
        lines.push(Line::from(vec![
            Span::styled("[🖼 ", Style::default().fg(theme.accent)),
            Span::styled(
                short_label,
                Style::default()
                    .fg(theme.text)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" — click or `i` to view]", theme.muted_style()),
        ]));
        let end_line = start_line;
        lines.push(Line::default());

        images.push(RenderedImage {
            start_line,
            image_start_line: start_line,
            image_height: 0,
            end_line,
            alt,
            cache_key: trimmed_src.clone(),
            src: trimmed_src,
        });
    }
}

/// Render a column-aligned Unicode table fitted cleanly within `max_width`.
fn push_aligned_table(
    lines: &mut Vec<Line<'static>>,
    header: &[String],
    rows: &[Vec<String>],
    theme: &ThemePalette,
    max_width: usize,
) {
    let col_count = header
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if col_count == 0 {
        return;
    }

    let mut widths = vec![1usize; col_count];
    for (i, cell) in header.iter().enumerate() {
        widths[i] = widths[i].max(cell.chars().count());
    }
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i < col_count {
                widths[i] = widths[i].max(cell.chars().count());
            }
        }
    }

    // Budget available inside `│ col1 │ col2 │` (3 chars per col + 1 trailing border)
    let overhead = col_count * 3 + 1;
    let avail = max_width.saturating_sub(overhead).max(col_count * 4);
    let total_w: usize = widths.iter().sum();
    if total_w > avail {
        let min_col = 4usize;
        for w in &mut widths {
            let scaled = (*w * avail) / total_w.max(1);
            *w = scaled.max(min_col);
        }
    }

    let make_border = |left: &str, mid: &str, right: &str| -> Line<'static> {
        let mut s = String::from(left);
        for (idx, &w) in widths.iter().enumerate() {
            s.push_str(&"─".repeat(w + 2));
            if idx + 1 < col_count {
                s.push_str(mid);
            }
        }
        s.push_str(right);
        Line::from(Span::styled(s, Style::default().fg(theme.border)))
    };

    let format_row = |cells: &[String], cell_style: Style| -> Line<'static> {
        let mut spans = vec![Span::styled("│", Style::default().fg(theme.border))];
        for (idx, &w) in widths.iter().enumerate() {
            let raw = cells.get(idx).map(String::as_str).unwrap_or("");
            let cell_txt = fit_cell(raw, w);
            spans.push(Span::styled(format!(" {cell_txt} "), cell_style));
            spans.push(Span::styled("│", Style::default().fg(theme.border)));
        }
        Line::from(spans)
    };

    lines.push(make_border("┌", "┬", "┐"));
    if !header.is_empty() {
        lines.push(format_row(
            header,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
        lines.push(make_border("├", "┼", "┤"));
    }
    for row in rows {
        lines.push(format_row(row, Style::default().fg(theme.text)));
    }
    lines.push(make_border("└", "┴", "┘"));
}

fn fit_cell(text: &str, width: usize) -> String {
    let char_len = text.chars().count();
    if char_len <= width {
        let pad = width - char_len;
        format!("{text}{}", " ".repeat(pad))
    } else if width > 1 {
        let truncated: String = text.chars().take(width - 1).collect();
        format!("{truncated}…")
    } else {
        text.chars().take(width).collect()
    }
}

/// Detect Obsidian-style single-line callouts (e.g. `> [!WARNING] text`) even when
/// `pulldown-cmark` splits `[`, `!WARNING`, `]` across multiple `Text` events.
fn rewrite_obsidian_callout(spans: &mut Vec<Span<'static>>, theme: &ThemePalette) -> Option<Color> {
    let combined: String = spans.iter().map(|s| s.content.as_ref()).collect();
    let trimmed = combined.trim_start();
    let specs: &[(&str, &str, Color)] = &[
        ("[!NOTE]", "ℹ NOTE", theme.accent),
        ("[!TIP]", "✦ TIP", theme.success),
        ("[!IMPORTANT]", "◆ IMPORTANT", theme.secondary),
        ("[!WARNING]", "▲ WARNING", theme.warning),
        ("[!CAUTION]", "✖ CAUTION", theme.danger),
    ];
    let upper = trimmed.to_ascii_uppercase();
    for &(tag, label, color) in specs {
        if upper.starts_with(tag) {
            let rest = trimmed[tag.len()..].trim_start().to_string();
            let base_style = spans
                .last()
                .map(|s| s.style)
                .unwrap_or_else(|| Style::default().fg(theme.muted));
            spans.clear();
            spans.push(Span::styled(
                label.to_string(),
                Style::default()
                    .fg(color)
                    .add_modifier(Modifier::BOLD),
            ));
            if !rest.is_empty() {
                spans.push(Span::styled(format!(" {rest}"), base_style));
            }
            return Some(color);
        }
    }
    None
}

/// Map common Markdown fenced language identifiers to tokens recognized by `syntect`'s default set.
fn normalize_syntax_token(lang: &str) -> &str {
    match lang.trim().to_ascii_lowercase().as_str() {
        "sh" | "zsh" | "shell" | "console" | "shellsession" | "bash" => "sh",
        "py" | "python" | "python3" => "py",
        "js" | "javascript" | "jsx" | "mjs" | "cjs" => "js",
        "ts" | "typescript" | "tsx" => "js",
        "rs" | "rust" => "rs",
        "rb" | "ruby" => "rb",
        "yml" | "yaml" => "yaml",
        "ps1" | "powershell" | "pwsh" | "ps" => "sh",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" | "c++" => "cpp",
        "cs" | "csharp" | "c#" => "cs",
        "go" | "golang" => "go",
        "java" | "kotlin" | "kt" => "java",
        "php" => "php",
        "sql" | "mysql" | "postgres" | "postgresql" | "sqlite" | "tsql" => "sql",
        "json" | "jsonc" => "json",
        "xml" | "svg" | "plist" => "xml",
        "html" | "htm" => "html",
        "css" | "scss" | "less" => "css",
        "md" | "markdown" => "md",
        "diff" | "patch" => "diff",
        "makefile" | "make" | "mk" => "Makefile",
        "dockerfile" | "docker" => "sh",
        "toml" | "ini" | "conf" | "cfg" | "env" => "yaml",
        "http" | "https" => "yaml",
        "pl" | "perl" => "pl",
        "lua" => "lua",
        "r" => "r",
        _ => lang,
    }
}

/// Extract `(src, alt)` pairs from raw HTML `<img ...>` tags.
fn extract_html_images(raw_html: &str) -> Vec<(String, String)> {
    let mut results = Vec::new();
    let lower = raw_html.to_ascii_lowercase();
    let mut search_from = 0usize;

    while let Some(rel_start) = lower[search_from..].find("<img") {
        let start = search_from + rel_start;
        let Some(rel_end) = lower[start..].find('>') else {
            break;
        };
        let end = start + rel_end + 1;
        let tag = &raw_html[start..end];
        if let Some(src) = extract_html_attr(tag, "src") {
            let alt = extract_html_attr(tag, "alt").unwrap_or_default();
            results.push((src, alt));
        }
        search_from = end;
    }

    results
}

fn extract_html_attr(tag: &str, attr_name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let needle = format!("{attr_name}=");
    let pos = lower.find(&needle)?;
    let rest = tag[pos + needle.len()..].trim_start();
    if let Some(quoted) = rest.strip_prefix('"') {
        let end = quoted.find('"')?;
        Some(quoted[..end].trim().to_string())
    } else if let Some(quoted) = rest.strip_prefix('\'') {
        let end = quoted.find('\'')?;
        Some(quoted[..end].trim().to_string())
    } else {
        let end = rest
            .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
            .unwrap_or(rest.len());
        let val = rest[..end].trim();
        if val.is_empty() {
            None
        } else {
            Some(val.to_string())
        }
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

/// Convert a Markdown heading into a GitHub/GitBook/MkDocs-compatible anchor slug.
pub fn slugify_heading(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_dash = false;
    for ch in text.trim().chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_dash = false;
        } else if (ch.is_whitespace() || ch == '-' || ch == '_') && !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_end_matches('-').to_string()
}

/// Match a Markdown `#anchor` link (plus optional link label) to the target heading in the document.
pub fn find_heading_for_anchor<'a>(
    headings: &'a [RenderedHeading],
    anchor: &str,
    label: &str,
) -> Option<&'a RenderedHeading> {
    let raw_anchor = anchor.trim().trim_start_matches('#');
    let decoded = percent_decode_simple(raw_anchor);
    let target_slug = slugify_heading(&decoded);
    let label_slug = slugify_heading(label);

    if target_slug.is_empty() && label_slug.is_empty() {
        return None;
    }

    // 1. Exact GitHub-style slug match
    if let Some(h) = headings
        .iter()
        .find(|h| slugify_heading(&h.text) == target_slug)
    {
        return Some(h);
    }

    // 2. Match ignoring GitHub's duplicate `-1` / `-2` suffix
    if let Some((stem, suffix)) = target_slug.rsplit_once('-') {
        if !stem.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()) {
            if let Some(h) = headings.iter().find(|h| slugify_heading(&h.text) == stem) {
                return Some(h);
            }
        }
    }

    // 3. Exact match on link label slug
    if !label_slug.is_empty() {
        if let Some(h) = headings
            .iter()
            .find(|h| slugify_heading(&h.text) == label_slug)
        {
            return Some(h);
        }
    }

    // 4. Compact alphanumeric match (handles emoji/symbol differences)
    let compact = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let target_compact = compact(&decoded);
    let label_compact = compact(label);
    headings.iter().find(|h| {
        let hc = compact(&h.text);
        (!target_compact.is_empty() && (hc == target_compact || hc.contains(&target_compact)))
            || (!label_compact.is_empty() && (hc == label_compact || hc.contains(&label_compact)))
    })
}

fn percent_decode_simple(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::theme::ThemeKind;

    #[test]
    fn renders_markdown_and_html_images_tables_and_ordered_lists() {
        let renderer = MarkdownRenderer::new();
        let theme = ThemeKind::TokyoNight.palette();
        let md = r#"# Diagram Guide

1. First step
2. Second step with ~~deprecated~~ text

> [!WARNING] Watch out for Kerberos clock skew.

![Kerberos Flow](https://example.com/kerberos.png)

<img src="./local.png" alt="Local Diagram" />

| Tool | Protocol |
| --- | --- |
| impacket | SMB |

```bash
echo "hello"
```
"#;
        let doc = renderer.render_with_meta(md, &theme, 80, None, true);
        assert_eq!(doc.images.len(), 2);
        assert_eq!(doc.images[0].src, "https://example.com/kerberos.png");
        assert_eq!(doc.images[0].alt, "Kerberos Flow");
        assert_eq!(doc.images[0].image_height, INLINE_IMAGE_ROWS);
        assert_eq!(doc.images[1].src, "./local.png");
        assert_eq!(doc.images[1].alt, "Local Diagram");
        assert_eq!(doc.code_blocks.len(), 1);

        let full_text: String = doc
            .text
            .lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(full_text.contains("1. First step"));
        assert!(full_text.contains("2. Second step"));
        assert!(full_text.contains("▲ WARNING"));
        assert!(full_text.contains("┌"));
        assert!(full_text.contains("impacket"));
    }

    #[test]
    fn tracks_toc_anchors_and_relative_doc_links() {
        let renderer = MarkdownRenderer::new();
        let theme = ThemeKind::TokyoNight.palette();
        let md = r#"# Summary

- [Union Based SQLi](#union-based-sqli)
- [Blind Techniques](./Blind/README.md)

## Union Based SQLi

Details here.
"#;
        let doc = renderer.render_with_meta(md, &theme, 80, None, false);
        assert_eq!(doc.links.len(), 2);
        assert_eq!(doc.links[0].kind, LinkKind::Anchor);
        assert_eq!(doc.links[0].url, "#union-based-sqli");
        assert_eq!(doc.links[1].kind, LinkKind::RelativeDoc);
        assert_eq!(doc.links[1].url, "./Blind/README.md");

        let target =
            find_heading_for_anchor(&doc.headings, &doc.links[0].url, &doc.links[0].label)
                .expect("should match heading");
        assert_eq!(target.text, "Union Based SQLi");
    }
}
