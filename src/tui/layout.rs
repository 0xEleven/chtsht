use crate::tui::app::{
    AppState, FocusPane, LayoutRegions, ReaderAction, ResultEntry, ScreenMode, StatusAction,
};
use crate::tui::modals::render_modal;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, List, ListItem, Paragraph, Scrollbar, ScrollbarOrientation,
    ScrollbarState, Wrap,
};
use ratatui::Frame;

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Calm, concise starter chips on the centered Home screen (max 5 to prevent visual overload).
const HOME_CHIPS: &[&str] = &[
    "sqli",
    "kerberoast",
    "linux privesc",
    "adcs",
    "wiki kerberos",
];

const LOGO_LINES: &[&str] = &[
    "       __    __       __    __ ",
    "  ____/ /_  / /______/ /_  / /_",
    " / __/ __ \\/ __/ ___/ __ \\/ __/",
    "/ /_/ / / / /_(__  ) / / / /_  ",
    "\\__/_/ /_/\\__/____/_/ /_/\\__/  ",
];

pub fn spinner_char(tick: usize) -> &'static str {
    SPINNER_FRAMES[tick % SPINNER_FRAMES.len()]
}

/// Render the calm, ADHD-friendly TUI layout (Loading, Google-style Home, or Workspace)
/// and record exact hit-test rects + scroll offsets for pixel-accurate mouse controls.
pub fn draw(frame: &mut Frame, app: &AppState) {
    let mut regions = LayoutRegions::default();
    let area = frame.area();

    match app.screen {
        ScreenMode::Loading => {
            render_loading_screen(frame, area, app);
        }
        ScreenMode::Home => {
            let root = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(10), Constraint::Length(1)])
                .split(area);
            render_home_screen(frame, root[0], app, &mut regions);
            regions.status_bar = root[1];
            render_status_bar(frame, root[1], app, &mut regions);
        }
        ScreenMode::Workspace => {
            let root = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(3), // Clean bordered search bar
                    Constraint::Min(8),    // Main content workspace
                    Constraint::Length(1), // Minimalist calm status bar
                ])
                .split(area);

            regions.search_bar = root[0];
            render_search_bar(frame, root[0], app);

            if app.reader_fullscreen {
                // ADHD Zen Focus Mode: centered comfortable reading column (max 98 cols)
                let zen_width = root[1].width.min(98);
                let pad_x = root[1].width.saturating_sub(zen_width) / 2;
                let zen_rect = Rect {
                    x: root[1].x + pad_x,
                    y: root[1].y,
                    width: zen_width,
                    height: root[1].height,
                };
                regions.reader = zen_rect;
                render_reader(frame, zen_rect, app, &mut regions);
            } else if area.width >= 96 {
                let cols = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Percentage(32), Constraint::Percentage(68)])
                    .split(root[1]);

                let show_web_live = !app.offline_mode
                    && (app.live_searching || !app.live_results.is_empty())
                    && cols[0].height >= 20;

                if show_web_live {
                    let live_h = (cols[0].height / 3).clamp(8, 12);
                    let left_rows = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([
                            Constraint::Length(7),
                            Constraint::Min(6),
                            Constraint::Length(live_h),
                        ])
                        .split(cols[0]);

                    regions.categories = left_rows[0];
                    regions.results = left_rows[1];
                    regions.web_live = left_rows[2];
                    regions.reader = cols[1];

                    render_categories(frame, left_rows[0], app, &mut regions);
                    render_results(frame, left_rows[1], app, &mut regions, false);
                    render_web_live(frame, left_rows[2], app, &mut regions);
                    render_reader(frame, cols[1], app, &mut regions);
                } else {
                    let left_rows = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([Constraint::Length(8), Constraint::Min(6)])
                        .split(cols[0]);

                    regions.categories = left_rows[0];
                    regions.results = left_rows[1];
                    regions.reader = cols[1];

                    render_categories(frame, left_rows[0], app, &mut regions);
                    render_results(frame, left_rows[1], app, &mut regions, true);
                    render_reader(frame, cols[1], app, &mut regions);
                }
            } else {
                let rows = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Percentage(36), Constraint::Percentage(64)])
                    .split(root[1]);

                regions.results = rows[0];
                regions.reader = rows[1];

                render_results(frame, rows[0], app, &mut regions, true);
                render_reader(frame, rows[1], app, &mut regions);
            }

            regions.status_bar = root[2];
            render_status_bar(frame, root[2], app, &mut regions);
        }
    }

    let modal_meta = render_modal(
        frame,
        &app.modal,
        &app.vars.vars,
        &app.theme,
        &app.image_manager,
    );
    regions.modal_list = modal_meta.map(|(r, _)| r);
    regions.modal_list_offset = modal_meta.map(|(_, off)| off).unwrap_or(0);
    *app.regions.borrow_mut() = regions;
}

fn render_loading_screen(frame: &mut Frame, area: Rect, app: &AppState) {
    let theme = &app.theme;
    let spin = spinner_char(app.spinner_tick);

    let bar_width = 24usize;
    let pos = app.spinner_tick % bar_width;
    let mut bar = String::with_capacity(bar_width * 3);
    for i in 0..bar_width {
        let dist = i.abs_diff(pos);
        if dist == 0 {
            bar.push('━');
        } else if dist <= 2 {
            bar.push('─');
        } else {
            bar.push('·');
        }
    }

    let sync_line = if app.bg_sync_running {
        format!("{spin}  {}", app.bg_sync_status)
    } else if app.total_docs > 0 {
        format!("●  {} guides ready", app.total_docs)
    } else {
        format!("{spin}  Loading index...")
    };

    let mut lines: Vec<Line<'static>> = Vec::new();
    for (idx, logo) in LOGO_LINES.iter().enumerate() {
        let color = if idx < 2 {
            theme.accent
        } else if idx < 4 {
            theme.secondary
        } else {
            theme.success
        };
        lines.push(Line::from(Span::styled(
            (*logo).to_string(),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        )));
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        bar,
        Style::default().fg(theme.accent),
    )));
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        sync_line,
        Style::default().fg(theme.text),
    )));

    let content_height = lines.len() as u16;
    let top_pad = area.height.saturating_sub(content_height) / 2;
    let centered = Rect {
        x: area.x,
        y: area.y + top_pad,
        width: area.width,
        height: content_height.min(area.height),
    };

    frame.render_widget(Paragraph::new(lines).alignment(Alignment::Center), centered);
}

fn render_home_screen(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    regions: &mut LayoutRegions,
) {
    let theme = &app.theme;
    let spin = spinner_char(app.spinner_tick);

    // Spacious, calm Google-style vertical center
    let block_height = 14u16.min(area.height);
    let top_pad = area.height.saturating_sub(block_height) / 2;
    let center_v = Rect {
        x: area.x,
        y: area.y + top_pad,
        width: area.width,
        height: block_height,
    };

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(5), // Minimalist logo
            Constraint::Length(2), // Calm breathing room
            Constraint::Length(3), // Prominent bordered Search Bar
            Constraint::Length(1), // Breathing room
            Constraint::Length(1), // 5 clean starter chips
            Constraint::Length(1), // Breathing room
            Constraint::Min(1),    // Quiet 1-line status
        ])
        .split(center_v);

    let logo_lines: Vec<Line<'static>> = LOGO_LINES
        .iter()
        .enumerate()
        .map(|(idx, line)| {
            let color = match idx {
                0 | 1 => theme.accent,
                2 | 3 => theme.secondary,
                _ => theme.success,
            };
            Line::from(Span::styled(
                (*line).to_string(),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ))
        })
        .collect();
    frame.render_widget(
        Paragraph::new(logo_lines).alignment(Alignment::Center),
        rows[0],
    );

    // Centered, generously bordered Google-style search box
    let search_width = area.width.saturating_sub(10).clamp(32, 72);
    let search_x = area.x + area.width.saturating_sub(search_width) / 2;
    let search_rect = Rect {
        x: search_x,
        y: rows[2].y,
        width: search_width,
        height: 3,
    };
    regions.search_bar = search_rect;

    let display = if app.query.is_empty() {
        Line::from(vec![
            Span::styled(" ❯ ", Style::default().fg(theme.accent)),
            Span::styled("█", Style::default().fg(theme.accent)),
            Span::styled(" Search techniques, commands, CTF writeups, or Wikipedia...", theme.muted_style()),
        ])
    } else {
        Line::from(vec![
            Span::styled(" ❯ ", Style::default().fg(theme.accent)),
            Span::styled(
                format!("{}█", app.query),
                Style::default()
                    .fg(theme.text)
                    .add_modifier(Modifier::BOLD),
            ),
        ])
    };

    let search_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_style(true));
    frame.render_widget(Paragraph::new(display).block(search_block), search_rect);

    // 5 calm, well-spaced clickable quick-chips
    let mut chip_spans: Vec<Span<'static>> = Vec::new();
    let total_chips_width: usize = HOME_CHIPS
        .iter()
        .map(|c| c.len() + 2)
        .sum::<usize>()
        + HOME_CHIPS.len().saturating_sub(1) * 2;
    let mut cur_x = area.x + area.width.saturating_sub(total_chips_width as u16) / 2;

    for (idx, chip) in HOME_CHIPS.iter().enumerate() {
        if idx > 0 {
            chip_spans.push(Span::raw("  "));
            cur_x = cur_x.saturating_add(2);
        }
        let label = format!(" {chip} ");
        let w = label.len() as u16;
        regions.home_chips.push((
            Rect {
                x: cur_x,
                y: rows[4].y,
                width: w,
                height: 1,
            },
            (*chip).to_string(),
        ));
        cur_x = cur_x.saturating_add(w);
        chip_spans.push(Span::styled(
            label,
            Style::default().fg(theme.inline_code_fg).bg(theme.code_bg),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(chip_spans)).alignment(Alignment::Center),
        rows[4],
    );

    // Quiet single-line status (zero clutter)
    let status_line = if app.bg_sync_running {
        Line::from(vec![
            Span::styled(format!("{spin} "), Style::default().fg(theme.warning)),
            Span::styled(app.bg_sync_status.clone(), theme.muted_style()),
        ])
    } else if app.offline_mode {
        Line::from(vec![
            Span::styled("● ", Style::default().fg(theme.warning)),
            Span::styled(
                format!("{} guides  ·  offline mode", app.total_docs),
                theme.muted_style(),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled("● ", Style::default().fg(theme.success)),
            Span::styled(
                format!("{} guides ready  ·  press ? for shortcuts", app.total_docs),
                theme.muted_style(),
            ),
        ])
    };
    frame.render_widget(
        Paragraph::new(status_line).alignment(Alignment::Center),
        rows[6],
    );
}

fn render_search_bar(frame: &mut Frame, area: Rect, app: &AppState) {
    let theme = &app.theme;
    let focused = app.focus == FocusPane::Search;
    let spin = spinner_char(app.spinner_tick);

    let mut title_parts = vec![" Search".to_string()];
    if let Some(cat) = app.active_category.as_deref() {
        title_parts.push(format!("cat:{cat}"));
    }
    if app.live_searching {
        title_parts.push(format!("{spin} live"));
    } else if app.bg_sync_running {
        title_parts.push(format!("{spin} syncing"));
    }
    let title = format!("{} ", title_parts.join(" · "));

    let cursor = if focused { "█" } else { "" };
    let display = if app.query.is_empty() && !focused {
        Line::from(Span::styled(
            " / search...",
            theme.muted_style(),
        ))
    } else {
        Line::from(vec![
            Span::styled(" ❯ ", Style::default().fg(theme.accent)),
            Span::styled(
                format!("{}{cursor}", app.query),
                Style::default()
                    .fg(theme.text)
                    .add_modifier(Modifier::BOLD),
            ),
        ])
    };

    let block = Block::default()
        .title(Span::styled(title, theme.title_style(focused)))
        .borders(Borders::ALL)
        .border_type(if focused {
            BorderType::Thick
        } else {
            BorderType::Rounded
        })
        .border_style(theme.border_style(focused));

    frame.render_widget(Paragraph::new(display).block(block), area);
}

fn render_categories(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    regions: &mut LayoutRegions,
) {
    let theme = &app.theme;
    let focused = app.focus == FocusPane::Categories;
    let mut items = Vec::with_capacity(app.categories.len() + 1);

    let all_active = app.active_category.is_none();
    items.push(ListItem::new(Line::from(vec![
        Span::styled(
            if all_active { "● " } else { "  " },
            Style::default().fg(theme.success),
        ),
        Span::styled(
            format!("all ({})", app.total_docs),
            Style::default().fg(theme.text),
        ),
    ])));

    for (cat, count) in &app.categories {
        let is_active = app.active_category.as_deref() == Some(cat.as_str());
        items.push(ListItem::new(Line::from(vec![
            Span::styled(
                if is_active { "● " } else { "  " },
                Style::default().fg(theme.success),
            ),
            Span::styled(cat.clone(), Style::default().fg(theme.secondary)),
            Span::styled(format!(" ({count})"), theme.muted_style()),
        ])));
    }

    let mut state = app.categories_state.borrow_mut();
    state.select(Some(app.selected_category));

    let list = List::new(items)
        .block(
            Block::default()
                .title(Span::styled(" Topics ", theme.title_style(focused)))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(theme.border_style(focused)),
        )
        .highlight_style(theme.selected_row())
        .highlight_symbol("▸");

    frame.render_stateful_widget(list, area, &mut state);
    regions.categories_offset = state.offset();
}

fn render_results(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    regions: &mut LayoutRegions,
    include_live_inline: bool,
) {
    let theme = &app.theme;
    let focused = app.focus == FocusPane::Results;
    let entries: Vec<ResultEntry> = if include_live_inline {
        app.combined_entries()
    } else {
        app.results
            .iter()
            .cloned()
            .map(ResultEntry::Local)
            .collect()
    };
    let local_count = app.results.len();
    let live_count = app.live_results.len();

    let title = if include_live_inline && live_count > 0 {
        format!(" Matches ({local_count} + {live_count} web) ")
    } else {
        format!(" Matches ({local_count}) ")
    };

    if entries.is_empty() {
        let msg = if app.live_searching {
            format!("{} Searching live sources...", spinner_char(app.spinner_tick))
        } else {
            "No matches yet.\nTry another keyword or press Ctrl+G for web search.".to_string()
        };
        let empty = Paragraph::new(msg)
            .block(
                Block::default()
                    .title(Span::styled(title, theme.title_style(focused)))
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(theme.border_style(focused)),
            )
            .style(theme.muted_style())
            .wrap(Wrap { trim: true });
        frame.render_widget(empty, area);
        return;
    }

    let items: Vec<ListItem> = entries
        .iter()
        .map(|entry| match entry {
            ResultEntry::Local(hit) => {
                let depth_dot = if hit.doc_len >= 4000 { " ●" } else { "" };
                let line1 = Line::from(vec![
                    Span::styled(
                        hit.title.clone(),
                        Style::default()
                            .fg(theme.text)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(depth_dot, Style::default().fg(theme.success)),
                ]);
                let clean_snip: String = hit
                    .snippet
                    .replace(['\r', '\n'], " ")
                    .chars()
                    .take(56)
                    .collect();
                let line2 = Line::from(vec![
                    Span::styled(format!("{} · ", hit.repo), Style::default().fg(theme.warning)),
                    Span::styled(clean_snip, theme.muted_style()),
                ]);
                ListItem::new(vec![line1, line2])
            }
            ResultEntry::Live(live) => {
                let (tag, badge_color) = live_source_badge(&live.source, theme);
                let line1 = Line::from(vec![
                    Span::styled(
                        format!("[{tag}] "),
                        Style::default()
                            .fg(badge_color)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        live.title.clone(),
                        Style::default()
                            .fg(theme.text)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]);
                let clean_snip: String = live
                    .snippet
                    .replace(['\r', '\n'], " ")
                    .chars()
                    .take(56)
                    .collect();
                let line2 = Line::from(Span::styled(clean_snip, theme.muted_style()));
                ListItem::new(vec![line1, line2])
            }
        })
        .collect();

    let selected_idx = app
        .selected_result
        .min(entries.len().saturating_sub(1));
    let mut state = app.results_state.borrow_mut();
    state.select(Some(selected_idx));

    let list = List::new(items)
        .block(
            Block::default()
                .title(Span::styled(title, theme.title_style(focused)))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(theme.border_style(focused)),
        )
        .highlight_style(theme.selected_row())
        .highlight_symbol("▸ ");

    frame.render_stateful_widget(list, area, &mut state);
    regions.results_offset = state.offset();
}

fn live_source_badge(source: &str, theme: &crate::tui::theme::ThemePalette) -> (&'static str, ratatui::style::Color) {
    match source {
        "h1" => ("h1", theme.danger),
        "Tavily" => ("Tavily", theme.accent),
        "CTFtime" => ("CTFtime", theme.warning),
        "HackMD" => ("HackMD", theme.success),
        "GitBook" => ("GitBook", theme.inline_code_fg),
        "HackTricks" => ("HackTricks", theme.success),
        "ExploitNotes" => ("Exploit", theme.inline_code_fg),
        "Medium" => ("Medium", theme.secondary),
        "Dev.to" => ("Dev.to", theme.accent),
        "Substack" => ("Substack", theme.warning),
        "DFIR" => ("DFIR", theme.danger),
        "Blog" => ("Blog", theme.accent),
        "Writeup" => ("Writeup", theme.accent),
        "Reddit" => ("Reddit", theme.danger),
        "X" => ("X", theme.text),
        "0xdf" => ("0xdf", theme.success),
        "Wikipedia" => ("Wiki", theme.inline_code_fg),
        "Google" => ("Google", theme.accent),
        "GitHub" => ("GitHub", theme.secondary),
        "GitLab" => ("GitLab", theme.warning),
        "DuckDuckGo" => ("DDG", theme.warning),
        _ => ("Web", theme.warning),
    }
}

fn render_web_live(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    regions: &mut LayoutRegions,
) {
    let theme = &app.theme;
    let focused = app.focus == FocusPane::WebLive;

    let title = if app.live_searching {
        format!(
            " {} Web Live ({}) ",
            spinner_char(app.spinner_tick),
            app.live_results.len()
        )
    } else {
        format!(" Web Live ({}) · click to open ", app.live_results.len())
    };

    if app.live_results.is_empty() {
        let msg = if app.live_searching {
            format!(
                "{} Searching [h1], Tavily, 0xdf, Reddit, X & GitHub...",
                spinner_char(app.spinner_tick)
            )
        } else {
            "No live web hits for this query.".to_string()
        };
        let empty = Paragraph::new(msg)
            .block(
                Block::default()
                    .title(Span::styled(title, theme.title_style(focused)))
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(theme.border_style(focused)),
            )
            .style(theme.muted_style())
            .wrap(Wrap { trim: true });
        frame.render_widget(empty, area);
        return;
    }

    let items: Vec<ListItem> = app
        .live_results
        .iter()
        .map(|live| {
            let (tag, badge_color) = live_source_badge(&live.source, theme);
            let line1 = Line::from(vec![
                Span::styled(
                    format!("[{tag}] "),
                    Style::default()
                        .fg(badge_color)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    live.title.clone(),
                    Style::default()
                        .fg(theme.text)
                        .add_modifier(Modifier::BOLD),
                ),
            ]);
            let clean_snip: String = live
                .snippet
                .replace(['\r', '\n'], " ")
                .chars()
                .take(56)
                .collect();
            let line2 = Line::from(Span::styled(clean_snip, theme.muted_style()));
            ListItem::new(vec![line1, line2])
        })
        .collect();

    let selected_idx = app
        .selected_live
        .min(app.live_results.len().saturating_sub(1));
    let mut state = app.live_state.borrow_mut();
    state.select(Some(selected_idx));

    let list = List::new(items)
        .block(
            Block::default()
                .title(Span::styled(title, theme.title_style(focused)))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(theme.border_style(focused)),
        )
        .highlight_style(theme.selected_row())
        .highlight_symbol("▸ ");

    frame.render_stateful_widget(list, area, &mut state);
    regions.web_live_offset = state.offset();
}

fn render_reader_toolbar(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    regions: &mut LayoutRegions,
) {
    let theme = &app.theme;
    let can_back = !app.doc_history.is_empty();
    let can_fwd = !app.doc_forward.is_empty();
    let can_nav_dir = app.active_doc.is_some();
    let has_toc = !app.rendered_headings.is_empty();
    let has_links = !app.rendered_links.is_empty();

    let buttons: &[(&str, ReaderAction, bool)] = &[
        (" ◀ Back ", ReaderAction::Back, can_back),
        (" ▶ Fwd ", ReaderAction::Forward, can_fwd),
        (" ⬆ Up ", ReaderAction::UpDir, can_nav_dir),
        (" Tree ", ReaderAction::DirTree, can_nav_dir),
        (" TOC ", ReaderAction::Outline, has_toc),
        (" Links ", ReaderAction::Links, has_links),
        (" Find ", ReaderAction::Find, can_nav_dir),
        (
            if app.reader_fullscreen {
                " Split "
            } else {
                " Zen "
            },
            ReaderAction::ToggleZen,
            true,
        ),
    ];

    let mut spans: Vec<Span> = Vec::with_capacity(buttons.len() * 2 + 2);
    let mut cursor_x = area.x;
    let max_x = area.x.saturating_add(area.width);

    for (label, action, enabled) in buttons {
        let w = label.chars().count() as u16;
        if cursor_x.saturating_add(w) > max_x {
            break;
        }
        let style = if *enabled {
            Style::default()
                .fg(theme.accent)
                .bg(theme.status_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.muted).bg(theme.status_bg)
        };
        spans.push(Span::styled(*label, style));
        regions.reader_buttons.push((
            Rect {
                x: cursor_x,
                y: area.y,
                width: w,
                height: 1,
            },
            *action,
        ));
        cursor_x = cursor_x.saturating_add(w);
        if cursor_x < max_x {
            spans.push(Span::styled(" ", Style::default().bg(theme.status_bg)));
            cursor_x = cursor_x.saturating_add(1);
        }
    }

    // Optional right-side breadcrumb showing current folder/repo path
    let remaining = max_x.saturating_sub(cursor_x) as usize;
    if remaining >= 12 {
        if let Some(crumb) = app.active_reader_breadcrumb() {
            let max_crumb = remaining.saturating_sub(2);
            let display: String = if crumb.chars().count() > max_crumb {
                let tail: String = crumb
                    .chars()
                    .rev()
                    .take(max_crumb.saturating_sub(1))
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect();
                format!("…{tail}")
            } else {
                crumb
            };
            spans.push(Span::styled(
                format!(" {display}"),
                Style::default().fg(theme.muted).bg(theme.status_bg),
            ));
        }
    }

    let bar = Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.status_bg));
    frame.render_widget(bar, area);
}

fn render_reader(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    regions: &mut LayoutRegions,
) {
    let theme = &app.theme;
    let focused = app.focus == FocusPane::Reader || app.reader_fullscreen;
    let total_lines = app.rendered_doc.lines.len().max(1);
    let current_line = (app.reader_scroll as usize + 1).min(total_lines);
    let pct = ((current_line * 100) / total_lines).min(100);

    let star = if app.active_doc_bookmarked { "★ " } else { "" };
    let header_title = match &app.active_doc {
        Some(doc) => format!(" {star}{} · {} · {pct}% ", doc.title, doc.repo),
        None => " Reader ".to_string(),
    };

    let block = Block::default()
        .title(Span::styled(header_title, theme.title_style(focused)))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme.border_style(focused));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    // Reserve 1 top row for clickable Reader navigation controls (`◀ Back`, `▶ Fwd`, `⬆ Up`, `📁 Tree`, `☰ TOC`, `🔗 Links`, `🔍 Find`, `⤢ Zen`)
    let (toolbar_rect, content_inner) = if inner.height >= 5 {
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(3)])
            .split(inner);
        (Some(split[0]), split[1])
    } else {
        (None, inner)
    };

    if let Some(tb) = toolbar_rect {
        render_reader_toolbar(frame, tb, app, regions);
    }

    // Reserve 1 bottom row inside Reader when Ctrl+F in-doc search is active
    let (body_inner, find_bar_rect) = if app.in_doc_find_active {
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(3), Constraint::Length(1)])
            .split(content_inner);
        (split[0], Some(split[1]))
    } else {
        (content_inner, None)
    };

    // Generous horizontal padding (2 cols) for calm, comfortable reading
    let h_pad = if body_inner.width >= 50 { 2 } else { 1 };
    let text_area = body_inner.inner(Margin {
        horizontal: h_pad,
        vertical: 0,
    });
    regions.reader_text = text_area;

    // Pre-wrapped in MarkdownRenderer -> 1:1 exact visual line mapping for mouse clicks!
    let paragraph = Paragraph::new(app.rendered_doc.clone()).scroll((app.reader_scroll, 0));
    frame.render_widget(paragraph, text_area);

    // Render inline Markdown/HTML images over their reserved visual line slots with viewport clipping.
    if !app.rendered_images.is_empty() && text_area.width >= 8 && text_area.height >= 2 {
        let scroll_top = app.reader_scroll as usize;
        let scroll_bottom = scroll_top + text_area.height as usize;
        let mut mgr = app.image_manager.borrow_mut();

        for img in &app.rendered_images {
            if img.image_height == 0 {
                continue;
            }
            let img_top = img.image_start_line;
            let img_bottom = img_top + img.image_height;
            if img_bottom <= scroll_top || img_top >= scroll_bottom {
                continue;
            }

            let vis_top = img_top.max(scroll_top);
            let vis_bottom = img_bottom.min(scroll_bottom);
            let vis_h = vis_bottom.saturating_sub(vis_top);
            if vis_h == 0 {
                continue;
            }

            let clip_top = vis_top.saturating_sub(img_top);
            let clip_bottom = img_bottom.saturating_sub(vis_bottom);
            let rect = Rect {
                x: text_area.x.saturating_add(2),
                y: text_area.y.saturating_add((vis_top - scroll_top) as u16),
                width: text_area.width.saturating_sub(4).max(4),
                height: vis_h as u16,
            };

            let drawn = mgr.render_inline(
                frame,
                rect,
                &img.cache_key,
                clip_top,
                img.image_height,
                clip_bottom,
            );

            if !drawn && vis_h >= 1 {
                let status = mgr.status_text(&img.cache_key);
                let hint = if clip_top > 0 || clip_bottom > 0 {
                    format!("│ 🖼 [{status}] · scroll fully into view or click/`i` to zoom")
                } else {
                    format!("│ [{status}]  {}", img.src)
                };
                let hint_y = if clip_top == 0 {
                    rect.y
                } else {
                    rect.y.saturating_add(rect.height / 2)
                };
                frame.render_widget(
                    Paragraph::new(hint).style(theme.muted_style()),
                    Rect {
                        x: text_area.x,
                        y: hint_y,
                        width: text_area.width,
                        height: 1,
                    },
                );
            }
        }
    }

    if total_lines > body_inner.height as usize {
        let mut sb_state = ScrollbarState::new(total_lines).position(app.reader_scroll as usize);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None)
            .track_symbol(Some("│"))
            .thumb_symbol("┃")
            .track_style(Style::default().fg(theme.border))
            .thumb_style(Style::default().fg(theme.accent));
        frame.render_stateful_widget(scrollbar, body_inner, &mut sb_state);
    }

    if let Some(bar_rect) = find_bar_rect {
        let match_info = if app.in_doc_find_query.is_empty() {
            String::new()
        } else if app.find_matches.is_empty() {
            "  no matches".to_string()
        } else {
            format!(
                "  {}/{}",
                app.find_match_idx + 1,
                app.find_matches.len()
            )
        };
        let find_line = Line::from(vec![
            Span::styled(" Find: ", theme.key_badge()),
            Span::styled(
                format!("{}█", app.in_doc_find_query),
                Style::default()
                    .fg(theme.text)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(match_info, Style::default().fg(theme.warning)),
            Span::styled("   Enter next · Esc close", theme.muted_style()),
        ]);
        frame.render_widget(
            Paragraph::new(find_line).style(Style::default().bg(theme.status_bg)),
            bar_rect,
        );
    }
}

fn render_status_bar(
    frame: &mut Frame,
    area: Rect,
    app: &AppState,
    regions: &mut LayoutRegions,
) {
    let theme = &app.theme;
    // Calm, minimalist 7-item footer (all other shortcuts live in `?` Help)
    let buttons: Vec<(&str, String, StatusAction)> = vec![
        ("/", " Search  ".to_string(), StatusAction::Search),
        ("f", " Focus  ".to_string(), StatusAction::Fullscreen),
        ("y", " Copy  ".to_string(), StatusAction::Code),
        ("t", " Outline  ".to_string(), StatusAction::Outline),
        ("o", " Refs  ".to_string(), StatusAction::Refs),
        ("T", format!(" {}  ", theme.kind.name()), StatusAction::Theme),
        ("?", " Help".to_string(), StatusAction::Help),
    ];

    let mut spans = vec![Span::raw(" ")];
    let mut cur_x = area.x.saturating_add(1);

    for (badge, label, action) in buttons {
        let width = (badge.len() + label.len()) as u16;
        regions.status_buttons.push((
            Rect {
                x: cur_x,
                y: area.y,
                width,
                height: 1,
            },
            action,
        ));
        cur_x = cur_x.saturating_add(width);

        spans.push(Span::styled(badge.to_string(), theme.key_badge()));
        let label_style = if matches!(action, StatusAction::Theme) {
            Style::default().fg(theme.secondary)
        } else {
            Style::default().fg(theme.muted)
        };
        spans.push(Span::styled(label, label_style));
    }

    if app.bg_sync_running {
        spans.push(Span::styled("  ·  ", Style::default().fg(theme.border)));
        spans.push(Span::styled(
            format!("{} {}", spinner_char(app.spinner_tick), app.bg_sync_status),
            Style::default().fg(theme.warning),
        ));
    } else if !app.status_message.is_empty() {
        spans.push(Span::styled("  ·  ", Style::default().fg(theme.border)));
        spans.push(Span::styled(
            app.status_message.clone(),
            Style::default().fg(theme.success),
        ));
    } else if let Some(ver) = &app.available_update {
        spans.push(Span::styled("  ·  ", Style::default().fg(theme.border)));
        spans.push(Span::styled(
            format!("↑ {ver} available (`chtsht update`)"),
            Style::default().fg(theme.warning),
        ));
    }

    frame.render_widget(
        Paragraph::new(Line::from(spans))
            .style(Style::default().fg(theme.muted).bg(theme.status_bg)),
        area,
    );
}
