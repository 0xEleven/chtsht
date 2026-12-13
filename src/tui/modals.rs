use crate::core::extractor::inject_variables;
use crate::core::guided::GuidedSession;
use crate::core::models::{CodeBlock, FetchedPage, LiveSearchResult, SearchHit};
use crate::tui::images::ImageManager;
use crate::tui::renderer::{RenderedHeading, RenderedImage, RenderedLink};
use crate::tui::theme::ThemePalette;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;
use std::cell::RefCell;
use std::collections::BTreeMap;

/// Editing state inside the Runtime Variables modal.
#[derive(Debug, Clone)]
pub struct VarEditState {
    pub is_new: bool,
    pub key: String,
    pub value: String,
    pub editing_key: bool,
}

/// Action triggered by an item in the floating right-click context menu.
#[derive(Debug, Clone)]
pub enum ContextAction {
    PasteSearch,
    CopyText { label: String, text: String },
    ClearSearch,
    OpenGuided,
    OpenUrl(String),
    FetchUrlInApp(String),
    OpenImage(usize),
    ToggleBookmark,
    FindInDoc,
    OpenLocalDoc(i64),
    OpenWebLive { title: String, url: String, guided: bool },
}

/// Single entry inside the mouse right-click context menu.
#[derive(Debug, Clone)]
pub struct ContextMenuItem {
    pub label: String,
    pub action: ContextAction,
}

/// Active modal overlay state.
#[derive(Debug, Clone)]
pub enum ActiveModal {
    None,
    CodeExtractor {
        blocks: Vec<CodeBlock>,
        selected: usize,
        apply_vars: bool,
    },
    RuntimeVars {
        entries: Vec<(String, String)>,
        selected: usize,
        editing: Option<VarEditState>,
    },
    UrlFetch {
        input: String,
        loading: bool,
        preview: Option<FetchedPage>,
        error: Option<String>,
    },
    LiveSearch {
        query: String,
        editing_query: bool,
        loading: bool,
        results: Vec<LiveSearchResult>,
        selected: usize,
        error: Option<String>,
    },
    SyncStatus {
        title: String,
        running: bool,
        logs: Vec<String>,
    },
    References {
        links: Vec<RenderedLink>,
        selected: usize,
    },
    Outline {
        headings: Vec<RenderedHeading>,
        selected: usize,
    },
    Bookmarks {
        items: Vec<SearchHit>,
        selected: usize,
    },
    ImageViewer {
        images: Vec<RenderedImage>,
        selected: usize,
    },
    GuidedMode {
        session: Box<GuidedSession>,
    },
    ContextMenu {
        x: u16,
        y: u16,
        items: Vec<ContextMenuItem>,
        selected: usize,
    },
    Help,
}

/// Render whichever modal overlay is currently active and return its clickable list `(rect, scroll_offset)`.
pub fn render_modal(
    frame: &mut Frame,
    modal: &ActiveModal,
    vars: &BTreeMap<String, String>,
    theme: &ThemePalette,
    image_manager: &RefCell<ImageManager>,
) -> Option<(Rect, usize)> {
    match modal {
        ActiveModal::None => None,
        ActiveModal::CodeExtractor {
            blocks,
            selected,
            apply_vars,
        } => Some(render_code_extractor(
            frame,
            blocks,
            *selected,
            *apply_vars,
            vars,
            theme,
        )),
        ActiveModal::RuntimeVars {
            entries,
            selected,
            editing,
        } => Some(render_runtime_vars(
            frame,
            entries,
            *selected,
            editing.as_ref(),
            theme,
        )),
        ActiveModal::UrlFetch {
            input,
            loading,
            preview,
            error,
        } => {
            render_url_fetch(frame, input, *loading, preview.as_ref(), error.as_deref(), theme);
            None
        }
        ActiveModal::LiveSearch {
            query,
            editing_query,
            loading,
            results,
            selected,
            error,
        } => Some(render_live_search(
            frame,
            query,
            *editing_query,
            *loading,
            results,
            *selected,
            error.as_deref(),
            theme,
        )),
        ActiveModal::SyncStatus {
            title,
            running,
            logs,
        } => {
            render_sync_status(frame, title, *running, logs, theme);
            None
        }
        ActiveModal::References { links, selected } => {
            Some(render_references_modal(frame, links, *selected, theme))
        }
        ActiveModal::Outline { headings, selected } => {
            Some(render_outline_modal(frame, headings, *selected, theme))
        }
        ActiveModal::Bookmarks { items, selected } => {
            Some(render_bookmarks_modal(frame, items, *selected, theme))
        }
        ActiveModal::ImageViewer { images, selected } => {
            render_image_viewer_modal(frame, images, *selected, theme, image_manager);
            None
        }
        ActiveModal::GuidedMode { session } => {
            Some(render_guided_mode_modal(frame, session, theme))
        }
        ActiveModal::ContextMenu {
            x,
            y,
            items,
            selected,
        } => Some(render_context_menu(frame, *x, *y, items, *selected, theme)),
        ActiveModal::Help => {
            render_help_modal(frame, theme);
            None
        }
    }
}

fn render_code_extractor(
    frame: &mut Frame,
    blocks: &[CodeBlock],
    selected: usize,
    apply_vars: bool,
    vars: &BTreeMap<String, String>,
    theme: &ThemePalette,
) -> (Rect, usize) {
    let area = centered_rect(84, 78, frame.area());
    frame.render_widget(Clear, area);

    let outer = Block::default()
        .title(format!(
            " Code Block Extractor ({} blocks) │ Vars: {} ",
            blocks.len(),
            if apply_vars { "ON" } else { "OFF" }
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_style(true))
        .style(Style::default().bg(theme.modal_bg));
    let inner = outer.inner(area);
    frame.render_widget(outer, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage(40),
            Constraint::Min(5),
            Constraint::Length(1),
        ])
        .split(inner);

    let mut offset = 0usize;
    if blocks.is_empty() {
        let empty = Paragraph::new("No fenced code blocks found in the active document.")
            .style(theme.muted_style());
        frame.render_widget(empty, chunks[0]);
    } else {
        let items: Vec<ListItem> = blocks
            .iter()
            .map(|b| {
                let first_line = b.raw_code.lines().next().unwrap_or("");
                let line = Line::from(vec![
                    Span::styled(
                        format!("#{} ", b.index + 1),
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled(
                        format!("[{}] ", b.language),
                        Style::default().fg(theme.warning),
                    ),
                    Span::styled(
                        format!("{} — ", b.heading),
                        Style::default().fg(theme.secondary),
                    ),
                    Span::styled(first_line.to_string(), Style::default().fg(theme.text)),
                ]);
                ListItem::new(line)
            })
            .collect();

        let mut list_state = ListState::default();
        list_state.select(Some(selected.min(blocks.len().saturating_sub(1))));

        let list = List::new(items)
            .block(
                Block::default()
                    .borders(Borders::BOTTOM)
                    .border_style(Style::default().fg(theme.border)),
            )
            .highlight_style(theme.selected_row())
            .highlight_symbol("▸ ");
        frame.render_stateful_widget(list, chunks[0], &mut list_state);
        offset = list_state.offset();

        if let Some(block) = blocks.get(selected) {
            let preview_code = if apply_vars {
                inject_variables(&block.raw_code, vars)
            } else {
                block.raw_code.clone()
            };

            let preview = Paragraph::new(preview_code)
                .block(
                    Block::default()
                        .title(format!(
                            " Preview [{}] (line {}) ",
                            block.language, block.line_start
                        ))
                        .borders(Borders::NONE),
                )
                .style(Style::default().fg(theme.success))
                .wrap(Wrap { trim: false });
            frame.render_widget(preview, chunks[1]);
        }
    }

    let help = Paragraph::new(Line::from(vec![
        Span::styled("↑/↓ j/k", theme.key_badge()),
        Span::raw(" select  "),
        Span::styled("Enter/y", theme.key_badge()),
        Span::raw(" copy  "),
        Span::styled("t", theme.key_badge()),
        Span::raw(" toggle vars  "),
        Span::styled("Esc", theme.key_badge()),
        Span::raw(" close"),
    ]))
    .style(theme.muted_style());
    frame.render_widget(help, chunks[2]);
    (chunks[0], offset)
}

fn render_runtime_vars(
    frame: &mut Frame,
    entries: &[(String, String)],
    selected: usize,
    editing: Option<&VarEditState>,
    theme: &ThemePalette,
) -> (Rect, usize) {
    let area = centered_rect(72, 70, frame.area());
    frame.render_widget(Clear, area);

    let outer = Block::default()
        .title(" Runtime Variables (vars.toml) ")
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_style(true))
        .style(Style::default().bg(theme.modal_bg));
    let inner = outer.inner(area);
    frame.render_widget(outer, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(5),
            Constraint::Length(4),
            Constraint::Length(1),
        ])
        .split(inner);

    let items: Vec<ListItem> = entries
        .iter()
        .map(|(k, v)| {
            ListItem::new(Line::from(vec![
                Span::styled(
                    format!("{k:<16}"),
                    Style::default()
                        .fg(theme.warning)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" = ", theme.muted_style()),
                Span::styled(v.clone(), Style::default().fg(theme.success)),
            ]))
        })
        .collect();

    let mut state = ListState::default();
    if !entries.is_empty() {
        state.select(Some(selected.min(entries.len().saturating_sub(1))));
    }
    let list = List::new(items)
        .highlight_style(theme.selected_row())
        .highlight_symbol("▸ ");
    frame.render_stateful_widget(list, chunks[0], &mut state);

    if let Some(edit) = editing {
        let key_style = if edit.editing_key {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text)
        };
        let val_style = if !edit.editing_key {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text)
        };
        let edit_box = Paragraph::new(vec![
            Line::from(vec![
                Span::styled("Key  : ", theme.muted_style()),
                Span::styled(
                    format!(
                        "{}{}",
                        edit.key,
                        if edit.editing_key { "█" } else { "" }
                    ),
                    key_style,
                ),
            ]),
            Line::from(vec![
                Span::styled("Value: ", theme.muted_style()),
                Span::styled(
                    format!(
                        "{}{}",
                        edit.value,
                        if !edit.editing_key { "█" } else { "" }
                    ),
                    val_style,
                ),
            ]),
        ])
        .block(
            Block::default()
                .title(if edit.is_new {
                    " Add Variable (Tab switches field, Enter saves) "
                } else {
                    " Edit Variable (Enter saves, Esc cancels) "
                })
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(theme.secondary)),
        );
        frame.render_widget(edit_box, chunks[1]);
    } else {
        let info = Paragraph::new(
            "Placeholders like <HOST>, {{HOST}}, {{target|default}}, ${HOST}, and $HOST are replaced automatically when copying code blocks.",
        )
        .style(theme.muted_style())
        .wrap(Wrap { trim: true });
        frame.render_widget(info, chunks[1]);
    }

    let help = Paragraph::new(Line::from(vec![
        Span::styled("j/k", theme.key_badge()),
        Span::raw(" move  "),
        Span::styled("Enter/e", theme.key_badge()),
        Span::raw(" edit  "),
        Span::styled("a", theme.key_badge()),
        Span::raw(" add  "),
        Span::styled("d", theme.key_badge()),
        Span::raw(" delete  "),
        Span::styled("Esc", theme.key_badge()),
        Span::raw(" close"),
    ]))
    .style(theme.muted_style());
    frame.render_widget(help, chunks[2]);
    (chunks[0], state.offset())
}

fn render_url_fetch(
    frame: &mut Frame,
    input: &str,
    loading: bool,
    preview: Option<&FetchedPage>,
    error: Option<&str>,
    theme: &ThemePalette,
) {
    let area = centered_rect(82, 74, frame.area());
    frame.render_widget(Clear, area);

    let outer = Block::default()
        .title(" Fetch URL to CommonMark ")
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_style(true))
        .style(Style::default().bg(theme.modal_bg));
    let inner = outer.inner(area);
    frame.render_widget(outer, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(5),
            Constraint::Length(1),
        ])
        .split(inner);

    let url_widget = Paragraph::new(format!("{input}█"))
        .block(
            Block::default()
                .title(" Target URL (https://...) ")
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(theme.accent)),
        )
        .style(Style::default().fg(theme.text));
    frame.render_widget(url_widget, chunks[0]);

    let body_text = if loading {
        Paragraph::new("Fetching and converting HTML to CommonMark...")
            .style(Style::default().fg(theme.warning))
    } else if let Some(err) = error {
        Paragraph::new(format!("Error: {err}"))
            .style(Style::default().fg(theme.danger))
            .wrap(Wrap { trim: true })
    } else if let Some(page) = preview {
        let excerpt: String = page.markdown.lines().take(24).collect::<Vec<_>>().join("\n");
        Paragraph::new(format!("Title: {}\n\n{excerpt}", page.title))
            .style(Style::default().fg(theme.text))
            .wrap(Wrap { trim: false })
    } else {
        Paragraph::new("Paste or type a URL and press Enter to fetch and preview.")
            .style(theme.muted_style())
    };
    frame.render_widget(body_text, chunks[1]);

    let help = Paragraph::new(Line::from(vec![
        Span::styled("Enter", theme.key_badge()),
        Span::raw(" fetch  "),
        Span::styled("Ctrl+S", theme.key_badge()),
        Span::raw(" save & index  "),
        Span::styled("Esc", theme.key_badge()),
        Span::raw(" close"),
    ]))
    .style(theme.muted_style());
    frame.render_widget(help, chunks[2]);
}

#[allow(clippy::too_many_arguments)]
fn render_live_search(
    frame: &mut Frame,
    query: &str,
    editing_query: bool,
    loading: bool,
    results: &[LiveSearchResult],
    selected: usize,
    error: Option<&str>,
    theme: &ThemePalette,
) -> (Rect, usize) {
    let area = centered_rect(86, 80, frame.area());
    frame.render_widget(Clear, area);

    let outer = Block::default()
        .title(" Live Search (0xdf + Wikipedia + Google + DDG + GitHub) ")
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_style(true))
        .style(Style::default().bg(theme.modal_bg));
    let inner = outer.inner(area);
    frame.render_widget(outer, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(6),
            Constraint::Length(1),
        ])
        .split(inner);

    let cursor = if editing_query { "█" } else { "" };
    let search_box = Paragraph::new(format!("{query}{cursor}"))
        .block(
            Block::default()
                .title(if editing_query {
                    " Query [typing — Enter to search] "
                } else {
                    " Query [press / to edit] "
                })
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(theme.border_style(editing_query)),
        )
        .style(Style::default().fg(theme.text));
    frame.render_widget(search_box, chunks[0]);

    let mut offset = 0usize;
    if loading {
        let p = Paragraph::new(
            "Querying 0xdf, Wikipedia, Google, DuckDuckGo & GitHub (fused via RRF)...",
        )
        .style(Style::default().fg(theme.warning));
        frame.render_widget(p, chunks[1]);
    } else if let Some(err) = error {
        let p = Paragraph::new(format!("Search error: {err}"))
            .style(Style::default().fg(theme.danger))
            .wrap(Wrap { trim: true });
        frame.render_widget(p, chunks[1]);
    } else if results.is_empty() {
        let p = Paragraph::new(
            "Type a few words (e.g. 'kerberos', 'wiki active directory', '0xdf adcs', 'sqli') and press Enter.",
        )
        .style(theme.muted_style());
        frame.render_widget(p, chunks[1]);
    } else {
        let items: Vec<ListItem> = results
            .iter()
            .map(|r| {
                let badge_color = match r.source.as_str() {
                    "0xdf" => theme.success,
                    "Wikipedia" => theme.inline_code_fg,
                    "Google" => theme.accent,
                    "GitHub" => theme.secondary,
                    _ => theme.warning,
                };
                ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(
                            format!("[{}] ", r.source),
                            Style::default()
                                .fg(badge_color)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            r.title.clone(),
                            Style::default()
                                .fg(theme.text)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]),
                    Line::from(Span::styled(
                        format!("  {} — {}", r.url, r.snippet),
                        theme.muted_style(),
                    )),
                ])
            })
            .collect();

        let mut state = ListState::default();
        state.select(Some(selected.min(results.len().saturating_sub(1))));
        let list = List::new(items)
            .highlight_style(theme.selected_row())
            .highlight_symbol("▸ ");
        frame.render_stateful_widget(list, chunks[1], &mut state);
        offset = state.offset();
    }

    let help = Paragraph::new(Line::from(vec![
        Span::styled("/", theme.key_badge()),
        Span::raw(" edit  "),
        Span::styled("j/k", theme.key_badge()),
        Span::raw(" select  "),
        Span::styled("Enter", theme.key_badge()),
        Span::raw(" preview  "),
        Span::styled("s", theme.key_badge()),
        Span::raw(" save & index  "),
        Span::styled("Esc", theme.key_badge()),
        Span::raw(" close"),
    ]))
    .style(theme.muted_style());
    frame.render_widget(help, chunks[2]);
    (chunks[1], offset)
}

fn render_sync_status(
    frame: &mut Frame,
    title: &str,
    running: bool,
    logs: &[String],
    theme: &ThemePalette,
) {
    let area = centered_rect(76, 68, frame.area());
    frame.render_widget(Clear, area);

    let status_tag = if running { "RUNNING" } else { "DONE" };
    let outer = Block::default()
        .title(format!(" {title} [{status_tag}] "))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_style(true))
        .style(Style::default().bg(theme.modal_bg));
    let inner = outer.inner(area);
    frame.render_widget(outer, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(4), Constraint::Length(1)])
        .split(inner);

    let max_lines = chunks[0].height as usize;
    let start = logs.len().saturating_sub(max_lines);
    let visible: Vec<Line> = logs[start..]
        .iter()
        .map(|entry| {
            let style = if entry.starts_with("[ERR]") {
                Style::default().fg(theme.danger)
            } else if entry.starts_with("[OK]") {
                Style::default().fg(theme.success)
            } else {
                Style::default().fg(theme.text)
            };
            Line::from(Span::styled(entry.clone(), style))
        })
        .collect();

    frame.render_widget(Paragraph::new(visible).wrap(Wrap { trim: false }), chunks[0]);

    let help = Paragraph::new(Line::from(vec![
        Span::styled("Esc / Enter", theme.key_badge()),
        Span::raw(if running {
            " hide (sync continues in background)"
        } else {
            " close"
        }),
    ]))
    .style(theme.muted_style());
    frame.render_widget(help, chunks[1]);
}

fn render_references_modal(
    frame: &mut Frame,
    links: &[RenderedLink],
    selected: usize,
    theme: &ThemePalette,
) -> (Rect, usize) {
    let area = centered_rect(82, 72, frame.area());
    frame.render_widget(Clear, area);

    let outer = Block::default()
        .title(format!(" References ({}) ", links.len()))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_style(true))
        .style(Style::default().bg(theme.modal_bg));
    let inner = outer.inner(area);
    frame.render_widget(outer, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(5), Constraint::Length(1)])
        .split(inner);

    let mut offset = 0usize;
    if links.is_empty() {
        let empty = Paragraph::new("No external references found in this document.")
            .style(theme.muted_style());
        frame.render_widget(empty, chunks[0]);
    } else {
        let items: Vec<ListItem> = links
            .iter()
            .enumerate()
            .map(|(i, link)| {
                ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(
                            format!("#{} ", i + 1),
                            Style::default().fg(theme.accent),
                        ),
                        Span::styled(
                            format!("{} ↗", link.label),
                            Style::default()
                                .fg(theme.text)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]),
                    Line::from(Span::styled(
                        format!("  {}", link.url),
                        Style::default().fg(theme.inline_code_fg),
                    )),
                ])
            })
            .collect();

        let mut state = ListState::default();
        state.select(Some(selected.min(links.len().saturating_sub(1))));
        let list = List::new(items)
            .highlight_style(theme.selected_row())
            .highlight_symbol("▸ ");
        frame.render_stateful_widget(list, chunks[0], &mut state);
        offset = state.offset();
    }

    let help = Paragraph::new(Line::from(vec![
        Span::styled("Click/Enter", theme.key_badge()),
        Span::raw(" open  "),
        Span::styled("f", theme.key_badge()),
        Span::raw(" fetch into chtsht  "),
        Span::styled("c", theme.key_badge()),
        Span::raw(" copy URL  "),
        Span::styled("Esc", theme.key_badge()),
        Span::raw(" close"),
    ]))
    .style(theme.muted_style());
    frame.render_widget(help, chunks[1]);
    (chunks[0], offset)
}

fn render_outline_modal(
    frame: &mut Frame,
    headings: &[RenderedHeading],
    selected: usize,
    theme: &ThemePalette,
) -> (Rect, usize) {
    let area = centered_rect(64, 68, frame.area());
    frame.render_widget(Clear, area);

    let outer = Block::default()
        .title(format!(" Document Outline ({}) ", headings.len()))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_style(true))
        .style(Style::default().bg(theme.modal_bg));
    let inner = outer.inner(area);
    frame.render_widget(outer, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(4), Constraint::Length(1)])
        .split(inner);

    let mut offset = 0usize;
    if headings.is_empty() {
        frame.render_widget(
            Paragraph::new("No headings in this document.").style(theme.muted_style()),
            chunks[0],
        );
    } else {
        let items: Vec<ListItem> = headings
            .iter()
            .map(|h| {
                let indent = "  ".repeat(h.level.saturating_sub(1) as usize);
                ListItem::new(Line::from(vec![
                    Span::raw(indent),
                    Span::styled(h.text.clone(), theme.heading(h.level)),
                ]))
            })
            .collect();
        let mut state = ListState::default();
        state.select(Some(selected.min(headings.len().saturating_sub(1))));
        let list = List::new(items)
            .highlight_style(theme.selected_row())
            .highlight_symbol("▸ ");
        frame.render_stateful_widget(list, chunks[0], &mut state);
        offset = state.offset();
    }

    let help = Paragraph::new(Line::from(vec![
        Span::styled("Click/Enter", theme.key_badge()),
        Span::raw(" jump to section  "),
        Span::styled("j/k", theme.key_badge()),
        Span::raw(" move  "),
        Span::styled("Esc", theme.key_badge()),
        Span::raw(" close"),
    ]))
    .style(theme.muted_style());
    frame.render_widget(help, chunks[1]);
    (chunks[0], offset)
}

fn render_bookmarks_modal(
    frame: &mut Frame,
    items: &[SearchHit],
    selected: usize,
    theme: &ThemePalette,
) -> (Rect, usize) {
    let area = centered_rect(76, 68, frame.area());
    frame.render_widget(Clear, area);

    let outer = Block::default()
        .title(format!(" ★ Bookmarks ({}) ", items.len()))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_style(true))
        .style(Style::default().bg(theme.modal_bg));
    let inner = outer.inner(area);
    frame.render_widget(outer, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(4), Constraint::Length(1)])
        .split(inner);

    let mut offset = 0usize;
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new("No bookmarks yet. Press `b` while reading any guide to pin it here.")
                .style(theme.muted_style()),
            chunks[0],
        );
    } else {
        let list_items: Vec<ListItem> = items
            .iter()
            .map(|h| {
                ListItem::new(Line::from(vec![
                    Span::styled("★ ", Style::default().fg(theme.warning)),
                    Span::styled(
                        h.title.clone(),
                        Style::default()
                            .fg(theme.text)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("  · {} [{}]", h.repo, h.category),
                        theme.muted_style(),
                    ),
                ]))
            })
            .collect();
        let mut state = ListState::default();
        state.select(Some(selected.min(items.len().saturating_sub(1))));
        let list = List::new(list_items)
            .highlight_style(theme.selected_row())
            .highlight_symbol("▸ ");
        frame.render_stateful_widget(list, chunks[0], &mut state);
        offset = state.offset();
    }

    let help = Paragraph::new(Line::from(vec![
        Span::styled("Click/Enter", theme.key_badge()),
        Span::raw(" open  "),
        Span::styled("d", theme.key_badge()),
        Span::raw(" remove  "),
        Span::styled("Esc", theme.key_badge()),
        Span::raw(" close"),
    ]))
    .style(theme.muted_style());
    frame.render_widget(help, chunks[1]);
    (chunks[0], offset)
}

fn render_help_modal(frame: &mut Frame, theme: &ThemePalette) {
    let area = centered_rect(76, 76, frame.area());
    frame.render_widget(Clear, area);

    let outer = Block::default()
        .title(" chtsht — Quick Guide ")
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_style(true))
        .style(Style::default().bg(theme.modal_bg));
    let inner = outer.inner(area);
    frame.render_widget(outer, area);

    let row = |k: &str, desc: &str| {
        Line::from(vec![
            Span::styled(format!("  {k:<14}"), theme.key_badge()),
            Span::styled(desc.to_string(), Style::default().fg(theme.text)),
        ])
    };
    let section = |title: &str| {
        Line::from(Span::styled(
            format!(" {title}"),
            Style::default()
                .fg(theme.success)
                .add_modifier(Modifier::BOLD),
        ))
    };

    let lines = vec![
        section("Navigation & Focus"),
        row("/", "Focus search bar"),
        row("H / Esc", "Return to centered Home search"),
        row("f", "Toggle Zen Focus reader (centered column)"),
        row("Tab", "Cycle panes (Search -> Topics -> Matches -> Reader)"),
        row("t", "Jump to section (Table of Contents outline)"),
        row("Ctrl+F  n/N", "Find inside active document (next / previous)"),
        Line::default(),
        section("Commands, Images, Links & Bookmarks"),
        row("Click code / y", "Copy command with vars.toml & {{arg|default}} filled"),
        row("G (Guided)", "Launch HTB-style Guided Mode (Q&A checkpoints, zero spoilers)"),
        row("Click img / i", "Open full-resolution Image Lightbox (`I` toggles inline images)"),
        row("Click link / o", "Jump TOC (`↓`), open linked guide (`→`), or web ref (`↗`)"),
        row("b / B", "Toggle bookmark on active guide / open Bookmarks"),
        row("v", "Edit runtime variables (HOST, LHOST, USER, etc.)"),
        Line::default(),
        section("Search Operators & Live Web"),
        row("Ctrl+G", "Dedicated live search (Tavily + Reddit + X + 0xdf + Wiki + GitHub)"),
        row("cat: / repo:", "Filter by topic or repo (e.g. cat:techniques, repo:arsenal-ng)"),
        row("year: / type:", "Filter CTF writeups (e.g. year:2024 type:pwn heap)"),
        row("reddit/x/wiki", "Scope live search: `reddit`, `r/netsec`, `x`, `tavily`, `0xdf`"),
        row("T / S / C / w", "Cycle theme / Sync repos / Crawl feeds / Fetch URL"),
        Line::default(),
        Line::from(Span::styled(
            "  Press Esc, Enter, or ? to close",
            theme.muted_style(),
        )),
    ];

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_image_viewer_modal(
    frame: &mut Frame,
    images: &[RenderedImage],
    selected: usize,
    theme: &ThemePalette,
    image_manager: &RefCell<ImageManager>,
) {
    let area = centered_rect(88, 86, frame.area());
    frame.render_widget(Clear, area);

    let mut mgr = image_manager.borrow_mut();
    let proto_label = mgr.protocol_label();
    let high_res = mgr.is_high_res();

    let (title, status_line, img_key) = if let Some(img) = images.get(selected) {
        let label = if !img.alt.is_empty() {
            img.alt.as_str()
        } else {
            img.src.rsplit('/').next().unwrap_or(&img.src)
        };
        let status = mgr.status_text(&img.cache_key);
        (
            format!(
                " 🖼 Image {}/{} · {} ({}) ",
                selected + 1,
                images.len(),
                label.chars().take(48).collect::<String>(),
                proto_label
            ),
            format!(" {}  ·  {} ", img.src, status),
            Some(img.cache_key.clone()),
        )
    } else {
        (
            format!(" 🖼 Images ({proto_label}) "),
            " No images in the active document.".to_string(),
            None,
        )
    };

    let outer = Block::default()
        .title(Span::styled(title, theme.title_style(true)))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_style(true))
        .style(Style::default().bg(theme.modal_bg));
    let inner = outer.inner(area);
    frame.render_widget(outer, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(4),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(inner);

    if let Some(key) = img_key {
        let drawn = mgr.render_modal(frame, chunks[0], &key);
        if !drawn {
            let status = mgr.status_text(&key);
            let msg = format!(
                "\n  Image preview: {status}\n\n  Source: {key}\n\n  Press `o` to open in your system image viewer / browser."
            );
            frame.render_widget(
                Paragraph::new(msg)
                    .style(theme.muted_style())
                    .wrap(Wrap { trim: false }),
                chunks[0],
            );
        }
    } else {
        frame.render_widget(
            Paragraph::new("No Markdown or HTML images found in this document.")
                .style(theme.muted_style()),
            chunks[0],
        );
    }

    frame.render_widget(
        Paragraph::new(status_line).style(Style::default().fg(theme.muted)),
        chunks[1],
    );

    let mut help_spans = vec![
        Span::styled("←/→ or n/p", theme.key_badge()),
        Span::raw(" prev/next  "),
        Span::styled("o", theme.key_badge()),
        Span::raw(" open external  "),
        Span::styled("Esc", theme.key_badge()),
        Span::raw(" close"),
    ];
    if !high_res {
        help_spans.push(Span::styled(
            "   (Halfblocks mode — use Kitty/Ghostty/WezTerm or `o` for full HD)",
            Style::default().fg(theme.warning),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(help_spans)).style(theme.muted_style()),
        chunks[2],
    );
}

fn render_guided_mode_modal(
    frame: &mut Frame,
    session: &GuidedSession,
    theme: &ThemePalette,
) -> (Rect, usize) {
    let area = centered_rect(92, 88, frame.area());
    frame.render_widget(Clear, area);

    let total = session.steps.len().max(1);
    let solved = session.solved_count();
    let bar_len = 10usize;
    let filled = (solved * bar_len) / total;
    let progress_bar = format!("{}{}", "█".repeat(filled), "░".repeat(bar_len - filled));

    let title = format!(
        " 🎓 Guided Mode · {} · [{progress_bar}] {solved}/{total} · Score: {}/{} ",
        session.title.chars().take(36).collect::<String>(),
        session.score(),
        session.max_score()
    );

    let outer = Block::default()
        .title(Span::styled(title, theme.title_style(true)))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_style(true))
        .style(Style::default().bg(theme.modal_bg));
    let inner = outer.inner(area);
    frame.render_widget(outer, area);

    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(8), Constraint::Length(1)])
        .split(inner);

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(32), Constraint::Percentage(68)])
        .split(root[0]);

    // Left column: Checkpoint progression list
    let items: Vec<ListItem> = session
        .steps
        .iter()
        .enumerate()
        .map(|(idx, step)| {
            let (icon, color) = if session.solved.contains(&idx) {
                if session.revealed.contains(&idx) {
                    ("○ ", theme.warning)
                } else {
                    ("✓ ", theme.success)
                }
            } else if idx == session.current {
                ("▸ ", theme.accent)
            } else {
                ("· ", theme.muted)
            };
            ListItem::new(Line::from(vec![
                Span::styled(icon, Style::default().fg(color).add_modifier(Modifier::BOLD)),
                Span::styled(
                    format!("{}. {}", idx + 1, step.phase),
                    Style::default().fg(if idx == session.current {
                        theme.text
                    } else if session.solved.contains(&idx) {
                        theme.success
                    } else {
                        theme.muted
                    }),
                ),
            ]))
        })
        .collect();

    let mut list_state = ListState::default();
    list_state.select(Some(
        session
            .current
            .min(session.steps.len().saturating_sub(1)),
    ));
    let list = List::new(items)
        .block(
            Block::default()
                .title(Span::styled(" Checkpoints ", theme.title_style(false)))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(theme.border_style(false)),
        )
        .highlight_style(theme.selected_row());
    frame.render_stateful_widget(list, cols[0], &mut list_state);
    let list_offset = list_state.offset();

    // Right column: Active checkpoint prompt, hints, answer box & unlocked takeaway
    let right_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(6), Constraint::Length(3)])
        .split(cols[1]);

    if let Some(step) = session.steps.get(session.current) {
        let is_done = session.solved.contains(&session.current);
        let is_revealed = session.revealed.contains(&session.current);
        let hint_tier = session.hints_used.get(&session.current).copied().unwrap_or(0);

        let mut lines: Vec<Line<'static>> = vec![
            Line::from(vec![
                Span::styled(
                    format!(" {} ", step.phase),
                    Style::default()
                        .fg(theme.modal_bg)
                        .bg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw("  "),
                Span::styled(
                    format!("+{} pts", step.points),
                    Style::default().fg(theme.warning),
                ),
                Span::styled(
                    format!("  ·  source: {}", session.source_repo),
                    theme.muted_style(),
                ),
            ]),
            Line::default(),
            Line::from(Span::styled(
                step.prompt.clone(),
                Style::default()
                    .fg(theme.text)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::default(),
        ];

        // Progressive hints (unlocked 1 -> 2 -> 3 via Ctrl+H)
        for tier in 1..=hint_tier {
            let label = match tier {
                1 => "Hint 1 (Methodology): ",
                2 => "Hint 2 (Format): ",
                _ => "Hint 3 (Redacted clue): ",
            };
            lines.push(Line::from(vec![
                Span::styled(
                    label,
                    Style::default()
                        .fg(theme.warning)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    step.hints[(tier - 1) as usize].clone(),
                    Style::default().fg(theme.text),
                ),
            ]));
        }
        if hint_tier > 0 {
            lines.push(Line::default());
        }

        // Immediate verification feedback
        if let Some((ok, msg)) = &session.feedback {
            lines.push(Line::from(Span::styled(
                msg.clone(),
                Style::default()
                    .fg(if *ok { theme.success } else { theme.danger })
                    .add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::default());
        }

        // Unlocked answer + methodology takeaway + command (ONLY after solving or revealing!)
        if is_done {
            let status_hdr = if is_revealed {
                "○ Revealed Answer: "
            } else {
                "✓ Verified Answer: "
            };
            lines.push(Line::from(vec![
                Span::styled(
                    status_hdr,
                    Style::default()
                        .fg(if is_revealed {
                            theme.warning
                        } else {
                            theme.success
                        })
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    step.canonical_answer.clone(),
                    Style::default()
                        .fg(theme.text)
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
            lines.push(Line::default());
            lines.push(Line::from(Span::styled(
                "Why this matters:",
                Style::default()
                    .fg(theme.secondary)
                    .add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(Span::styled(
                step.explanation.clone(),
                Style::default().fg(theme.text),
            )));

            if let Some(cmd) = &step.reference_cmd {
                lines.push(Line::default());
                lines.push(Line::from(Span::styled(
                    "Reference command (press Ctrl+Y to copy with vars.toml):",
                    Style::default().fg(theme.muted),
                )));
                for cmd_line in cmd.lines().take(4) {
                    lines.push(Line::from(Span::styled(
                        format!("  {cmd_line}"),
                        Style::default().fg(theme.inline_code_fg).bg(theme.code_bg),
                    )));
                }
            }
        } else {
            lines.push(Line::from(Span::styled(
                format!(
                    "Answer format: {}   (solve on your target, then enter your finding below)",
                    step.answer_mask
                ),
                theme.muted_style(),
            )));
        }

        let prompt_panel = Paragraph::new(lines)
            .block(
                Block::default()
                    .title(Span::styled(
                        format!(" Step {} of {} ", session.current + 1, total),
                        theme.title_style(true),
                    ))
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(theme.border_style(true)),
            )
            .wrap(Wrap { trim: false });
        frame.render_widget(prompt_panel, right_chunks[0]);

        // Answer input box
        let input_title = if is_done {
            " Solved — press Tab/↓ for next step "
        } else {
            " Your Answer (Enter to verify) "
        };
        let input_line = Line::from(vec![
            Span::styled(" > ", Style::default().fg(theme.accent).add_modifier(Modifier::BOLD)),
            Span::styled(session.input.clone(), Style::default().fg(theme.text)),
            if !is_done {
                Span::styled("█", Style::default().fg(theme.accent))
            } else {
                Span::raw("")
            },
        ]);
        let input_box = Paragraph::new(input_line).block(
            Block::default()
                .title(Span::styled(input_title, theme.title_style(!is_done)))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(theme.border_style(!is_done)),
        );
        frame.render_widget(input_box, right_chunks[1]);
    }

    let help = Paragraph::new(Line::from(vec![
        Span::styled("Enter", theme.key_badge()),
        Span::raw(" verify  "),
        Span::styled("Ctrl+H", theme.key_badge()),
        Span::raw(" hint (1-3)  "),
        Span::styled("Ctrl+R", theme.key_badge()),
        Span::raw(" reveal  "),
        Span::styled("↑/↓/Tab", theme.key_badge()),
        Span::raw(" step  "),
        Span::styled("Ctrl+Y", theme.key_badge()),
        Span::raw(" copy cmd  "),
        Span::styled("Esc", theme.key_badge()),
        Span::raw(" close (auto-saved)"),
    ]))
    .style(theme.muted_style());
    frame.render_widget(help, root[1]);

    (cols[0], list_offset)
}

fn render_context_menu(
    frame: &mut Frame,
    click_x: u16,
    click_y: u16,
    items: &[ContextMenuItem],
    selected: usize,
    theme: &ThemePalette,
) -> (Rect, usize) {
    let screen = frame.area();
    let max_label_w = items
        .iter()
        .map(|it| it.label.chars().count())
        .max()
        .unwrap_or(14);
    let width = ((max_label_w + 6) as u16).clamp(20, 36).min(screen.width);
    let height = ((items.len() + 2) as u16).clamp(3, 14).min(screen.height);

    let x = click_x.min(screen.width.saturating_sub(width));
    let y = click_y.min(screen.height.saturating_sub(height));
    let area = Rect {
        x,
        y,
        width,
        height,
    };

    frame.render_widget(Clear, area);

    let list_items: Vec<ListItem> = items
        .iter()
        .map(|item| {
            ListItem::new(Line::from(Span::styled(
                format!(" {}", item.label),
                Style::default().fg(theme.text),
            )))
        })
        .collect();

    let mut state = ListState::default();
    if !items.is_empty() {
        state.select(Some(selected.min(items.len() - 1)));
    }

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_style(true))
        .style(Style::default().bg(theme.modal_bg));
    let inner = block.inner(area);

    let list = List::new(list_items)
        .block(block)
        .highlight_style(theme.selected_row())
        .highlight_symbol("▸");
    frame.render_stateful_widget(list, area, &mut state);

    (inner, state.offset())
}

/// Compute a centered rectangle occupying `percent_x` by `percent_y` of `area`.
pub fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}
