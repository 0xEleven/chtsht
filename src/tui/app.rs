use crate::config::{AppPaths, RuntimeVars};
use crate::core::clipboard::{copy_to_clipboard, read_from_clipboard};
use crate::core::crawler::crawl_feeds;
use crate::core::extractor::{extract_code_blocks, inject_variables};
use crate::core::fetcher::{build_http_client, fetch_url, save_fetched_page};
use crate::core::indexer::{
    count_documents, find_document_by_path, get_document_by_id, list_bookmarks, list_categories,
    open_db, reindex_all, toggle_bookmark,
};
use crate::core::live_search::live_web_search;
use crate::core::models::{Document, FetchedPage, LiveSearchResult, SearchHit, SyncEvent};
use crate::core::search::search_documents;
use crate::core::sync::{read_local_head_sha, sync_repos};
use crate::core::updater::check_for_update_cached;
use crate::error::Result;
use crate::tui::images::{
    encode_protocol_blocking, extract_source_url_from_markdown, load_and_prepare_image_async,
    resolve_image_source, EncodedProtocolResult, ImageContext, ImageManager, PreparedImage,
    ResolvedImageSource, MAX_CONCURRENT_IMAGE_JOBS,
};
use crate::tui::layout::draw;
use crate::tui::modals::{ActiveModal, ContextAction, ContextMenuItem, DirEntryItem, VarEditState};
use crate::tui::renderer::{
    find_heading_for_anchor, LinkKind, MarkdownRenderer, RenderedCodeBlock, RenderedHeading,
    RenderedImage, RenderedLink, INLINE_IMAGE_ROWS,
};
use crate::tui::theme::{ThemeKind, ThemePalette};
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event, EventStream, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use futures::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::text::Text;
use ratatui::widgets::ListState;
use ratatui::Terminal;
use reqwest::Client;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Semaphore};

const CHANNEL_CAPACITY: usize = 128;
/// Skip automatic startup background sync if last sync was within 6 hours.
const AUTO_SYNC_COOLDOWN_SECS: u64 = 6 * 3600;

const WELCOME_MARKDOWN: &str = r#"# Welcome to `chtsht`

Your offline-first documentation indexer, RSS/sitemap reader, and CommonMark cheat-sheet engine.

## Quick Start

1. Press **`S`** to clone/update configured Git repositories from `~/.config/chtsht/repos.toml` and build the FTS5 index.
2. Press **`C`** to crawl configured sitemaps & RSS feeds from `~/.config/chtsht/feeds.toml`.
3. Press **`/`** to search across all indexed notes instantly with BM25 ranking (supports `cat:<category>` and `repo:<name>` filters).
4. Press **`Ctrl+G`** to run a live search across **0xdf (HTB writeups & cheatsheets)**, DuckDuckGo, and GitHub (prefix with `0xdf ` to search only 0xdf), preview any result with **`Enter`**, or press **`s`** to save it offline.
5. Press **`w`** to fetch any URL directly to clean Markdown and optionally index it.
6. Press **`y`** on any document to extract fenced code blocks with runtime variable substitution (`v` edits `vars.toml`) and copy to clipboard.

## Adding Your Own Repositories & Local CTF Notes

Edit `~/.config/chtsht/repos.toml` and append any Git documentation repository or local notes folder:

```toml
[[repos]]
name = "my-notes"
url = "https://github.com/example/my-notes.git"
category = "pentest"
format = "markdown"

[[local]]
name = "my-ctf-notes"
path = "~/Documents/ctf-notes"
category = "ctf"
format = "markdown"
```

Run `chtsht sources list` to inspect sources or `chtsht sources merge-defaults` to pull in newly curated sources.
"#;

/// High-level TUI screen mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenMode {
    /// Animated startup splash while initial stats load & silent background sync starts.
    Loading,
    /// Clean full-screen centered search bar (like google.com).
    Home,
    /// Full multi-pane results + reader workspace.
    Workspace,
}

/// Unified entry shown in the Results pane (offline local FTS5 or real-time live web).
#[derive(Debug, Clone)]
pub enum ResultEntry {
    Local(SearchHit),
    Live(LiveSearchResult),
}

/// Clickable status bar actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusAction {
    Search,
    Live,
    Fullscreen,
    Code,
    Outline,
    Refs,
    Theme,
    Help,
}

/// Clickable Reader toolbar controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReaderAction {
    Back,
    Forward,
    UpDir,
    DirTree,
    Outline,
    Links,
    Find,
    ToggleZen,
}

/// Last rendered bounding boxes and scroll offsets for pixel-accurate mouse hit-testing.
#[derive(Debug, Clone, Default)]
pub struct LayoutRegions {
    pub search_bar: Rect,
    pub categories: Rect,
    pub categories_offset: usize,
    pub results: Rect,
    pub results_offset: usize,
    pub web_live: Rect,
    pub web_live_offset: usize,
    pub reader: Rect,
    pub reader_text: Rect,
    pub reader_buttons: Vec<(Rect, ReaderAction)>,
    pub status_bar: Rect,
    pub home_chips: Vec<(Rect, String)>,
    pub status_buttons: Vec<(Rect, StatusAction)>,
    pub modal_list: Option<Rect>,
    pub modal_list_offset: usize,
}

/// Currently focused TUI pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusPane {
    Search,
    Categories,
    Results,
    WebLive,
    Reader,
}

impl FocusPane {
    fn next(self, has_web_live: bool) -> Self {
        match self {
            FocusPane::Search => FocusPane::Categories,
            FocusPane::Categories => FocusPane::Results,
            FocusPane::Results => {
                if has_web_live {
                    FocusPane::WebLive
                } else {
                    FocusPane::Reader
                }
            }
            FocusPane::WebLive => FocusPane::Reader,
            FocusPane::Reader => FocusPane::Search,
        }
    }

    fn prev(self, has_web_live: bool) -> Self {
        match self {
            FocusPane::Search => FocusPane::Reader,
            FocusPane::Categories => FocusPane::Search,
            FocusPane::Results => FocusPane::Categories,
            FocusPane::WebLive => FocusPane::Results,
            FocusPane::Reader => {
                if has_web_live {
                    FocusPane::WebLive
                } else {
                    FocusPane::Results
                }
            }
        }
    }
}

/// Async messages sent from background tokio tasks into the Elm-style reducer.
#[derive(Debug)]
pub enum AppMessage {
    StatsLoaded {
        total_docs: usize,
        categories: Vec<(String, usize)>,
    },
    SearchCompleted {
        seq: u64,
        hits: Vec<SearchHit>,
    },
    DocumentLoaded(Document),
    LiveSearchCompleted(std::result::Result<Vec<LiveSearchResult>, String>),
    InlineLiveSearchCompleted {
        seq: u64,
        result: std::result::Result<Vec<LiveSearchResult>, String>,
    },
    UrlFetched {
        result: std::result::Result<FetchedPage, String>,
        auto_save: bool,
    },
    PageSaved(std::result::Result<(String, i64), String>),
    SyncProgress(SyncEvent),
    BackgroundFinished(String),
    SilentSyncProgress(String),
    SilentSyncFinished(String),
    ImageLoaded {
        key: String,
        result: std::result::Result<PreparedImage, Option<String>>,
    },
    ImageEncoded(EncodedProtocolResult),
    UpdateAvailable(String),
}

/// Elm-style TUI application state.
pub struct AppState {
    pub paths: AppPaths,
    pub http_client: Client,
    pub renderer: MarkdownRenderer,
    pub tx: mpsc::Sender<AppMessage>,

    pub screen: ScreenMode,
    pub offline_mode: bool,
    pub spinner_tick: usize,
    pub stats_loaded: bool,
    pub bg_sync_running: bool,
    pub bg_sync_status: String,

    pub focus: FocusPane,
    pub modal: ActiveModal,
    pub should_quit: bool,

    pub query: String,
    pub search_seq: u64,
    pub live_seq: u64,
    pub live_searching: bool,
    pub live_debounce_deadline: Option<Instant>,
    pub live_results: Vec<LiveSearchResult>,

    pub total_docs: usize,
    pub categories: Vec<(String, usize)>,
    pub selected_category: usize,
    pub active_category: Option<String>,
    pub categories_state: RefCell<ListState>,

    pub results: Vec<SearchHit>,
    pub selected_result: usize,
    pub results_state: RefCell<ListState>,
    pub selected_live: usize,
    pub live_state: RefCell<ListState>,

    pub active_doc: Option<Document>,
    pub active_doc_bookmarked: bool,
    pub bookmarked_ids: HashSet<i64>,
    pub rendered_doc: Text<'static>,
    pub rendered_links: Vec<RenderedLink>,
    pub rendered_code_blocks: Vec<RenderedCodeBlock>,
    pub rendered_headings: Vec<RenderedHeading>,
    pub rendered_images: Vec<RenderedImage>,
    pub image_manager: RefCell<ImageManager>,
    pub repo_urls: HashMap<String, String>,
    pub image_sem: Arc<Semaphore>,
    pub doc_generation: Arc<AtomicU64>,
    pub last_reader_width: usize,
    pub reader_scroll: u16,
    pub reader_fullscreen: bool,
    pub pending_anchor: Option<(String, String)>,
    pub doc_history: Vec<(Document, u16)>,
    pub doc_forward: Vec<(Document, u16)>,

    pub in_doc_find_active: bool,
    pub in_doc_find_query: String,
    pub find_matches: Vec<usize>,
    pub find_match_idx: usize,

    pub theme: ThemePalette,
    pub vars: RuntimeVars,
    pub status_message: String,
    pub available_update: Option<String>,
    pub regions: RefCell<LayoutRegions>,
}

/// RAII terminal guard that restores raw mode, alternate screen, and mouse capture on drop.
pub struct TerminalGuard;

impl TerminalGuard {
    pub fn enter() -> Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal_state();
    }
}

/// Restore terminal state safely (used by both `TerminalGuard::drop` and panic hook).
pub fn restore_terminal_state() {
    let _ = disable_raw_mode();
    let mut stdout = io::stdout();
    let _ = execute!(stdout, LeaveAlternateScreen, DisableMouseCapture);
}

/// Launch the interactive TUI event loop.
pub async fn run_tui(
    paths: AppPaths,
    initial_query: Option<String>,
    offline_mode: bool,
) -> Result<()> {
    // Ensure SQLite schema exists & load initial bookmark IDs before launching UI
    let initial_bookmarks: HashSet<i64> = {
        let db_path = paths.db_path.clone();
        tokio::task::spawn_blocking(move || -> Result<HashSet<i64>> {
            let conn = open_db(&db_path)?;
            let bms = list_bookmarks(&conn)?;
            Ok(bms.into_iter().map(|h| h.id).collect())
        })
        .await??
    };

    let _guard = TerminalGuard::enter()?;
    // Detect terminal graphics protocol (Kitty/Sixel/iTerm2/Halfblocks) after alternate screen,
    // before crossterm EventStream claims stdin.
    let image_manager = ImageManager::detect();
    let inline_images_enabled = image_manager.inline_enabled;

    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let (tx, mut rx) = mpsc::channel::<AppMessage>(CHANNEL_CAPACITY);
    let http_client = build_http_client()?;
    let renderer = MarkdownRenderer::new();
    let vars = paths.load_vars().unwrap_or_default();
    let repo_urls: HashMap<String, String> = paths
        .load_repos()
        .map(|m| {
            m.repos
                .into_iter()
                .map(|r| (r.name.to_ascii_lowercase(), r.url))
                .collect()
        })
        .unwrap_or_default();
    let theme = ThemeKind::from_id(&paths.load_theme_id()).palette();

    let init_width = terminal.size().map(|s| s.width as usize).unwrap_or(90);
    let reader_wrap_w = ((init_width * 2) / 3).saturating_sub(6).max(40);
    let welcome_rendered = renderer.render_with_meta(
        WELCOME_MARKDOWN,
        &theme,
        reader_wrap_w,
        None,
        inline_images_enabled,
    );
    let start_query = initial_query.unwrap_or_default();
    let has_initial_query = !start_query.is_empty();
    let initial_screen = if has_initial_query {
        ScreenMode::Workspace
    } else {
        ScreenMode::Loading
    };
    let initial_focus = if has_initial_query {
        FocusPane::Results
    } else {
        FocusPane::Search
    };

    let should_sync = !offline_mode && paths.should_auto_sync(AUTO_SYNC_COOLDOWN_SECS);

    let mut app = AppState {
        paths,
        http_client,
        renderer,
        tx,
        screen: initial_screen,
        offline_mode,
        spinner_tick: 0,
        stats_loaded: false,
        bg_sync_running: should_sync,
        bg_sync_status: if should_sync {
            "Syncing sources in background...".to_string()
        } else {
            String::new()
        },
        focus: initial_focus,
        modal: ActiveModal::None,
        should_quit: false,
        query: start_query,
        search_seq: 0,
        live_seq: 0,
        live_searching: false,
        live_debounce_deadline: None,
        live_results: Vec::new(),
        total_docs: 0,
        categories: Vec::new(),
        selected_category: 0,
        active_category: None,
        categories_state: RefCell::new(ListState::default()),
        results: Vec::new(),
        selected_result: 0,
        results_state: RefCell::new(ListState::default()),
        selected_live: 0,
        live_state: RefCell::new(ListState::default()),
        active_doc: None,
        active_doc_bookmarked: false,
        bookmarked_ids: initial_bookmarks,
        rendered_doc: welcome_rendered.text,
        rendered_links: welcome_rendered.links,
        rendered_code_blocks: welcome_rendered.code_blocks,
        rendered_headings: welcome_rendered.headings,
        rendered_images: welcome_rendered.images,
        image_manager: RefCell::new(image_manager),
        repo_urls,
        image_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_IMAGE_JOBS)),
        doc_generation: Arc::new(AtomicU64::new(1)),
        last_reader_width: reader_wrap_w,
        reader_scroll: 0,
        reader_fullscreen: false,
        pending_anchor: None,
        doc_history: Vec::new(),
        doc_forward: Vec::new(),
        in_doc_find_active: false,
        in_doc_find_query: String::new(),
        find_matches: Vec::new(),
        find_match_idx: 0,
        theme,
        vars,
        status_message: String::new(),
        available_update: None,
        regions: RefCell::new(LayoutRegions::default()),
    };

    app.spawn_load_stats();
    if should_sync {
        app.spawn_silent_background_sync();
    }
    if !offline_mode {
        app.spawn_update_check();
    }
    if has_initial_query {
        app.spawn_search();
        app.schedule_inline_live_search();
    }

    let mut term_events = EventStream::new();
    let mut anim_tick = tokio::time::interval(Duration::from_millis(85));
    let mut needs_redraw = true;

    loop {
        if needs_redraw {
            terminal.draw(|frame| draw(frame, &app))?;
            app.sync_reader_wrap_width();
            app.prefetch_visible_images();
            app.drain_pending_image_encodes();
            needs_redraw = false;
        }

        if app.should_quit {
            break;
        }

        tokio::select! {
            _ = anim_tick.tick() => {
                if app.on_tick() {
                    needs_redraw = true;
                }
            }
            maybe_event = term_events.next() => {
                match maybe_event {
                    Some(Ok(Event::Key(key))) => {
                        if key.kind == KeyEventKind::Press {
                            app.handle_key(key);
                            needs_redraw = true;
                        }
                    }
                    Some(Ok(Event::Mouse(mouse))) => {
                        let actionable = matches!(
                            mouse.kind,
                            MouseEventKind::Down(MouseButton::Left | MouseButton::Right)
                                | MouseEventKind::ScrollDown
                                | MouseEventKind::ScrollUp
                        );
                        if actionable {
                            app.handle_mouse(mouse);
                            needs_redraw = true;
                        }
                    }
                    Some(Ok(Event::Resize(_, _))) => {
                        needs_redraw = true;
                    }
                    Some(Err(_)) | None => break,
                    _ => {}
                }
            }
            maybe_msg = rx.recv() => {
                if let Some(msg) = maybe_msg {
                    app.reduce(msg);
                    needs_redraw = true;
                }
            }
        }
    }

    Ok(())
}

impl AppState {
    pub fn combined_entries(&self) -> Vec<ResultEntry> {
        let mut out = Vec::with_capacity(self.results.len() + self.live_results.len());
        for hit in &self.results {
            out.push(ResultEntry::Local(hit.clone()));
        }
        for live in &self.live_results {
            out.push(ResultEntry::Live(live.clone()));
        }
        out
    }

    fn is_animating(&self) -> bool {
        self.screen == ScreenMode::Loading
            || self.bg_sync_running
            || self.live_searching
            || matches!(
                self.modal,
                ActiveModal::UrlFetch { loading: true, .. }
                    | ActiveModal::LiveSearch { loading: true, .. }
                    | ActiveModal::SyncStatus { running: true, .. }
            )
    }

    /// Returns `true` if UI state visually changed and requires a redraw (avoids idle repaints).
    fn on_tick(&mut self) -> bool {
        let mut changed = self.is_animating();
        if changed {
            self.spinner_tick = self.spinner_tick.wrapping_add(1);
        }

        // Smoothly reveal the Google-style Home screen once stats load (~680ms minimum animation)
        if self.screen == ScreenMode::Loading && self.stats_loaded && self.spinner_tick >= 8 {
            self.screen = ScreenMode::Home;
            self.focus = FocusPane::Search;
            changed = true;
        }

        // Fire debounced real-time live web search 350ms after the user pauses typing
        if let Some(deadline) = self.live_debounce_deadline {
            if Instant::now() >= deadline {
                self.live_debounce_deadline = None;
                let trimmed = self.query.trim().to_string();
                if trimmed.len() >= 2 && self.screen == ScreenMode::Workspace {
                    self.spawn_inline_live_search(trimmed);
                    changed = true;
                }
            }
        }

        changed
    }

    fn schedule_inline_live_search(&mut self) {
        if self.offline_mode {
            self.live_debounce_deadline = None;
            self.live_searching = false;
            self.live_results.clear();
            return;
        }
        let trimmed = self.query.trim();
        if trimmed.len() < 2 {
            self.live_debounce_deadline = None;
            self.live_searching = false;
            self.live_results.clear();
            return;
        }
        self.live_debounce_deadline = Some(Instant::now() + Duration::from_millis(350));
    }

    fn enter_home(&mut self) {
        self.screen = ScreenMode::Home;
        self.focus = FocusPane::Search;
        self.reader_fullscreen = false;
        self.query.clear();
        self.active_category = None;
        self.live_results.clear();
        self.live_searching = false;
        self.live_debounce_deadline = None;
    }

    fn run_query_in_workspace(&mut self, query: String) {
        self.query = query.clone();
        self.screen = ScreenMode::Workspace;
        self.reader_fullscreen = false;
        self.focus = FocusPane::Results;
        self.spawn_search();
        let trimmed = query.trim().to_string();
        if !self.offline_mode && trimmed.len() >= 2 {
            self.live_debounce_deadline = None;
            self.spawn_inline_live_search(trimmed);
        }
    }
    fn reduce(&mut self, msg: AppMessage) {
        match msg {
            AppMessage::StatsLoaded {
                total_docs,
                categories,
            } => {
                self.stats_loaded = true;
                self.total_docs = total_docs;
                self.categories = categories;
                if self.selected_category > self.categories.len() {
                    self.selected_category = 0;
                }
            }
            AppMessage::SearchCompleted { seq, hits } => {
                if seq < self.search_seq {
                    return;
                }
                self.results = hits;
                self.selected_result = 0;
                if let Some(first) = self.results.first() {
                    self.spawn_load_document(first.id);
                } else if self.total_docs == 0 {
                    self.active_doc = None;
                    self.apply_rendered_markdown(WELCOME_MARKDOWN);
                    self.reader_scroll = 0;
                }
            }
            AppMessage::DocumentLoaded(doc) => {
                self.doc_generation.fetch_add(1, Ordering::Relaxed);
                self.active_doc_bookmarked = self.bookmarked_ids.contains(&doc.id);
                self.in_doc_find_active = false;
                self.in_doc_find_query.clear();
                self.find_matches.clear();
                self.find_match_idx = 0;
                let normalized = doc.normalized.clone();
                self.active_doc = Some(doc);
                self.reader_scroll = 0;
                self.apply_rendered_markdown(&normalized);
                if let Some((anchor, label)) = self.pending_anchor.take() {
                    if let Some(h) =
                        find_heading_for_anchor(&self.rendered_headings, &anchor, &label)
                    {
                        self.reader_scroll = h.line.min(u16::MAX as usize) as u16;
                        self.status_message = format!("Jumped to: {}", h.text);
                    }
                }
            }
            AppMessage::LiveSearchCompleted(res) => {
                if let ActiveModal::LiveSearch {
                    loading,
                    results,
                    selected,
                    error,
                    editing_query,
                    ..
                } = &mut self.modal
                {
                    *loading = false;
                    match res {
                        Ok(items) => {
                            *results = items;
                            *selected = 0;
                            *error = None;
                            *editing_query = false;
                        }
                        Err(err) => {
                            *error = Some(err);
                        }
                    }
                }
            }
            AppMessage::InlineLiveSearchCompleted { seq, result } => {
                if seq < self.live_seq {
                    return;
                }
                self.live_searching = false;
                if let Ok(items) = result {
                    self.live_results = items;
                    self.selected_live = 0;
                }
            }
            AppMessage::UrlFetched { result, auto_save } => match result {
                Ok(page) => {
                    if auto_save {
                        self.spawn_save_page(page, "web-notes".to_string(), "notes".to_string());
                    } else {
                        self.doc_generation.fetch_add(1, Ordering::Relaxed);
                        let md = page.markdown.clone();
                        self.active_doc = Some(Document {
                            id: -1,
                            filepath: page.url.clone(),
                            repo: "web-preview".to_string(),
                            category: "web".to_string(),
                            title: page.title.clone(),
                            sha256: String::new(),
                            normalized: md.clone(),
                            updated_at: 0,
                        });
                        self.reader_scroll = 0;
                        self.apply_rendered_markdown(&md);

                        if let ActiveModal::UrlFetch {
                            loading,
                            preview,
                            error,
                            ..
                        } = &mut self.modal
                        {
                            *loading = false;
                            *preview = Some(page);
                            *error = None;
                        } else {
                            self.modal = ActiveModal::None;
                            self.focus = FocusPane::Reader;
                        }
                        self.status_message = "Loaded web preview".to_string();
                    }
                }
                Err(err) => {
                    if let ActiveModal::UrlFetch { loading, error, .. } = &mut self.modal {
                        *loading = false;
                        *error = Some(err.clone());
                    }
                    if err.contains("403") {
                        self.status_message =
                            "Site blocked automated fetch (403) — press o or right-click to open in browser"
                                .to_string();
                    } else {
                        self.status_message = format!("Fetch failed: {err}");
                    }
                }
            },
            AppMessage::PageSaved(res) => match res {
                Ok((title, doc_id)) => {
                    self.status_message = format!("Fetched & indexed: {title}");
                    self.modal = ActiveModal::None;
                    self.screen = ScreenMode::Workspace;
                    self.focus = FocusPane::Reader;
                    self.spawn_load_stats();
                    self.spawn_load_document(doc_id);
                }
                Err(err) => {
                    self.status_message = format!("Save error: {err}");
                }
            },
            AppMessage::SyncProgress(event) => {
                let line = match event {
                    SyncEvent::Started { total, label } => format!("[START] {label} ({total})"),
                    SyncEvent::Progress { item, message } => format!("[..] {item}: {message}"),
                    SyncEvent::ItemDone { item, detail } => format!("[OK] {item}: {detail}"),
                    SyncEvent::ItemFailed { item, error } => format!("[ERR] {item}: {error}"),
                    SyncEvent::IndexStats(stats) => format!(
                        "[OK] Index updated: {} indexed, {} unchanged, {} removed ({} scanned)",
                        stats.indexed, stats.skipped, stats.deleted, stats.scanned
                    ),
                };
                self.status_message = line.clone();
                if let ActiveModal::SyncStatus { logs, .. } = &mut self.modal {
                    logs.push(line);
                }
            }
            AppMessage::BackgroundFinished(summary) => {
                self.status_message = summary.clone();
                if let ActiveModal::SyncStatus { running, logs, .. } = &mut self.modal {
                    *running = false;
                    logs.push(format!("[OK] {summary}"));
                }
                self.spawn_load_stats();
                if self.screen == ScreenMode::Workspace {
                    self.spawn_search();
                }
            }
            AppMessage::SilentSyncProgress(msg) => {
                self.bg_sync_status = msg;
            }
            AppMessage::SilentSyncFinished(summary) => {
                self.bg_sync_running = false;
                self.bg_sync_status = summary.clone();
                self.status_message = summary;
                self.spawn_load_stats();
                if self.screen == ScreenMode::Workspace {
                    self.spawn_search();
                }
            }
            AppMessage::ImageLoaded { key, result } => match result {
                Ok(prepared) => {
                    self.image_manager
                        .borrow_mut()
                        .insert_result(key, Ok(prepared));
                }
                Err(Some(err)) => {
                    self.image_manager.borrow_mut().insert_result(key, Err(err));
                }
                Err(None) => {
                    // Cancelled because user switched documents; clear Loading slot so revisiting loads it
                    self.image_manager.borrow_mut().clear_if_loading(&key);
                }
            },
            AppMessage::ImageEncoded(encoded) => {
                self.image_manager.borrow_mut().insert_encoded(encoded);
            }
            AppMessage::UpdateAvailable(tag) => {
                self.available_update = Some(tag);
            }
        }
    }

    fn sync_reader_wrap_width(&mut self) {
        let width = self.regions.borrow().reader_text.width as usize;
        if width >= 24 && width != self.last_reader_width {
            self.last_reader_width = width;
            let md = self
                .active_doc
                .as_ref()
                .map(|d| d.normalized.clone())
                .unwrap_or_else(|| WELCOME_MARKDOWN.to_string());
            self.apply_rendered_markdown(&md);
        }
    }

    fn apply_rendered_markdown(&mut self, markdown: &str) {
        let find_q = if self.in_doc_find_query.trim().is_empty() {
            None
        } else {
            Some(self.in_doc_find_query.as_str())
        };
        let inline_images = self.image_manager.borrow().inline_enabled;
        let rendered = self.renderer.render_with_meta(
            markdown,
            &self.theme,
            self.last_reader_width,
            find_q,
            inline_images,
        );
        self.rendered_doc = rendered.text;
        self.rendered_links = rendered.links;
        self.rendered_code_blocks = rendered.code_blocks;
        self.rendered_headings = rendered.headings;
        let mut images = rendered.images;
        let ctx = self.active_image_context();
        for img in &mut images {
            img.cache_key = canonical_image_key(&img.src, &ctx);
        }
        self.rendered_images = images;
        if self.find_match_idx >= rendered.find_matches.len() {
            self.find_match_idx = 0;
        }
        self.find_matches = rendered.find_matches;
        self.prefetch_visible_images();
    }

    fn active_image_context(&self) -> ImageContext {
        let Some(doc) = &self.active_doc else {
            return ImageContext::default();
        };
        let repo_lower = doc.repo.to_ascii_lowercase();
        let repo_url = self.repo_urls.get(&repo_lower).cloned();
        let repo_dir = if repo_url.is_some() {
            Some(self.paths.repos_dir.join(&doc.repo))
        } else {
            None
        };
        let repo_head_sha = repo_dir.as_deref().and_then(read_local_head_sha);
        let page_source_url = if doc.filepath.starts_with("http://")
            || doc.filepath.starts_with("https://")
        {
            Some(doc.filepath.clone())
        } else {
            extract_source_url_from_markdown(&doc.normalized)
        };

        ImageContext {
            doc_filepath: Some(doc.filepath.clone()),
            repo_dir,
            repo_url,
            repo_head_sha,
            page_source_url,
        }
    }

    /// Viewport-prioritized non-blocking image prefetch: immediately loads images on screen and
    /// within ~2 viewports ahead of `reader_scroll` so top diagrams pop in without waiting on
    /// images far down a long document.
    fn prefetch_visible_images(&self) {
        if self.rendered_images.is_empty() {
            return;
        }
        let ctx = self.active_image_context();
        let scroll = self.reader_scroll as usize;
        let viewport_h = (self.regions.borrow().reader_text.height as usize).max(36);
        let window_start = scroll.saturating_sub(viewport_h / 2);
        let window_end = scroll.saturating_add(viewport_h * 3);

        let inline_w = self.last_reader_width.saturating_sub(4).clamp(16, 160) as u16;
        let inline_rect = Rect::new(0, 0, inline_w, INLINE_IMAGE_ROWS as u16);

        let picker = self.image_manager.borrow().picker_clone();
        let current_gen = self.doc_generation.load(Ordering::Relaxed);

        // Prioritize images inside/near the current scroll viewport (always include the first 4 images)
        for (idx, img) in self.rendered_images.iter().enumerate() {
            let in_window = idx < 4 || (img.end_line >= window_start && img.start_line <= window_end);
            if !in_window {
                continue;
            }
            let key = img.cache_key.clone();
            let should_load = self.image_manager.borrow_mut().mark_loading_if_new(&key);
            if !should_load {
                continue;
            }
            let source = resolve_image_source(&img.src, &ctx);
            let client = self.http_client.clone();
            let cache_dir = self.paths.images_cache_dir.clone();
            let offline = self.offline_mode;
            let picker_clone = picker.clone();
            let sem = Arc::clone(&self.image_sem);
            let active_gen = Arc::clone(&self.doc_generation);
            let tx = self.tx.clone();
            tokio::spawn(async move {
                let result = load_and_prepare_image_async(
                    client,
                    cache_dir,
                    source,
                    offline,
                    picker_clone,
                    inline_rect,
                    sem,
                    current_gen,
                    active_gen,
                )
                .await;
                let _ = tx.send(AppMessage::ImageLoaded { key, result }).await;
            });
        }
    }

    /// Spawn background `spawn_blocking` tasks for any off-thread resize/clip/modal encodes
    /// requested during the latest `draw()` pass (keeps scrolling & modal opening 100% lag-free).
    fn drain_pending_image_encodes(&self) {
        let jobs = self.image_manager.borrow_mut().drain_pending_encodes();
        if jobs.is_empty() {
            return;
        }
        let picker = self.image_manager.borrow().picker_clone();
        for job in jobs {
            let picker_clone = picker.clone();
            let tx = self.tx.clone();
            tokio::spawn(async move {
                if let Ok(Some(encoded)) =
                    tokio::task::spawn_blocking(move || encode_protocol_blocking(&picker_clone, job))
                        .await
                {
                    let _ = tx.send(AppMessage::ImageEncoded(encoded)).await;
                }
            });
        }
    }

    fn open_image_viewer(&mut self, initial_idx: usize) {
        if self.rendered_images.is_empty() {
            self.status_message = "No images in the active document".to_string();
            return;
        }
        let selected = initial_idx.min(self.rendered_images.len().saturating_sub(1));
        // Ensure the selected image is kicked off immediately even if far down the document
        if let Some(img) = self.rendered_images.get(selected) {
            let key = img.cache_key.clone();
            if self.image_manager.borrow_mut().mark_loading_if_new(&key) {
                let ctx = self.active_image_context();
                let source = resolve_image_source(&img.src, &ctx);
                let client = self.http_client.clone();
                let cache_dir = self.paths.images_cache_dir.clone();
                let offline = self.offline_mode;
                let picker = self.image_manager.borrow().picker_clone();
                let inline_w = self.last_reader_width.saturating_sub(4).clamp(16, 160) as u16;
                let inline_rect = Rect::new(0, 0, inline_w, INLINE_IMAGE_ROWS as u16);
                let sem = Arc::clone(&self.image_sem);
                let current_gen = self.doc_generation.load(Ordering::Relaxed);
                let active_gen = Arc::clone(&self.doc_generation);
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    let result = load_and_prepare_image_async(
                        client,
                        cache_dir,
                        source,
                        offline,
                        picker,
                        inline_rect,
                        sem,
                        current_gen,
                        active_gen,
                    )
                    .await;
                    let _ = tx.send(AppMessage::ImageLoaded { key, result }).await;
                });
            }
        }
        self.modal = ActiveModal::ImageViewer {
            images: self.rendered_images.clone(),
            selected,
        };
    }

    fn toggle_inline_images(&mut self) {
        let now_enabled = {
            let mut mgr = self.image_manager.borrow_mut();
            mgr.inline_enabled = !mgr.inline_enabled;
            mgr.inline_enabled
        };
        let proto = self.image_manager.borrow().protocol_label();
        self.rerender_active_document();
        self.status_message = if now_enabled {
            format!("Inline images ON ({proto})")
        } else {
            "Inline images OFF (compact badges — click or press `i` to view)".to_string()
        };
    }

    fn spawn_update_check(&self) {
        let client = self.http_client.clone();
        let paths = self.paths.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            if let Some(tag) = check_for_update_cached(&client, &paths).await {
                let _ = tx.send(AppMessage::UpdateAvailable(tag)).await;
            }
        });
    }

    fn rerender_active_document(&mut self) {
        let md = self
            .active_doc
            .as_ref()
            .map(|d| d.normalized.clone())
            .unwrap_or_else(|| WELCOME_MARKDOWN.to_string());
        self.apply_rendered_markdown(&md);
    }

    fn jump_to_find_match(&mut self, delta: isize) {
        if self.find_matches.is_empty() {
            return;
        }
        let len = self.find_matches.len() as isize;
        self.find_match_idx = (self.find_match_idx as isize + delta).rem_euclid(len) as usize;
        let line = self.find_matches[self.find_match_idx];
        self.reader_scroll = line.saturating_sub(2).min(u16::MAX as usize) as u16;
    }

    fn cycle_theme(&mut self) {
        let next_kind = self.theme.kind.next();
        self.theme = next_kind.palette();
        let _ = self.paths.save_theme_id(next_kind.id());
        self.rerender_active_document();
        self.status_message = format!("Theme: {}", next_kind.name());
    }

    fn open_references_modal(&mut self) {
        let mut seen = HashSet::new();
        let all_links: Vec<RenderedLink> = self
            .rendered_links
            .iter()
            .filter(|l| seen.insert((l.kind, l.url.clone())))
            .cloned()
            .collect();
        self.modal = ActiveModal::References {
            links: all_links,
            selected: 0,
        };
    }

    fn push_doc_history(&mut self) {
        if let Some(cur) = self.active_doc.clone() {
            let duplicate = self
                .doc_history
                .last()
                .is_some_and(|(prev, _)| prev.filepath == cur.filepath && prev.title == cur.title);
            if !duplicate {
                self.doc_history.push((cur, self.reader_scroll));
                if self.doc_history.len() > 32 {
                    self.doc_history.remove(0);
                }
            }
            self.doc_forward.clear();
        }
    }

    fn navigate_back(&mut self) {
        if let Some((prev_doc, prev_scroll)) = self.doc_history.pop() {
            if let Some(cur) = self.active_doc.clone() {
                self.doc_forward.push((cur, self.reader_scroll));
                if self.doc_forward.len() > 32 {
                    self.doc_forward.remove(0);
                }
            }
            let title = prev_doc.title.clone();
            self.reduce(AppMessage::DocumentLoaded(prev_doc));
            self.reader_scroll = prev_scroll;
            self.status_message = format!("◀ Back: {title}");
        } else {
            self.status_message = "No previous document in history".to_string();
        }
    }

    fn navigate_forward(&mut self) {
        if let Some((next_doc, next_scroll)) = self.doc_forward.pop() {
            if let Some(cur) = self.active_doc.clone() {
                self.doc_history.push((cur, self.reader_scroll));
                if self.doc_history.len() > 32 {
                    self.doc_history.remove(0);
                }
            }
            let title = next_doc.title.clone();
            self.reduce(AppMessage::DocumentLoaded(next_doc));
            self.reader_scroll = next_scroll;
            self.status_message = format!("▶ Forward: {title}");
        } else {
            self.status_message = "No forward document in history".to_string();
        }
    }

    pub fn active_reader_breadcrumb(&self) -> Option<String> {
        let doc = self.active_doc.as_ref()?;
        let ctx = self.active_image_context();
        if let Some(src_url) = ctx.page_source_url.as_deref() {
            if let Ok(parsed) = url::Url::parse(src_url) {
                let host = parsed.host_str().unwrap_or("");
                let path = parsed.path().trim_matches('/');
                if path.is_empty() {
                    return Some(host.to_string());
                }
                return Some(format!("{host}/{path}"));
            }
        }
        let fp = std::path::Path::new(&doc.filepath);
        if let Some(repo_dir) = ctx.repo_dir.as_deref() {
            if let Ok(rel) = fp.strip_prefix(repo_dir) {
                return Some(format!("{}/{}", doc.repo, rel.to_string_lossy().replace('\\', "/")));
            }
        }
        Some(doc.repo.clone())
    }

    fn execute_reader_action(&mut self, action: ReaderAction) {
        self.focus = FocusPane::Reader;
        match action {
            ReaderAction::Back => self.navigate_back(),
            ReaderAction::Forward => self.navigate_forward(),
            ReaderAction::UpDir => self.navigate_up_directory(),
            ReaderAction::DirTree => self.open_directory_browser(false),
            ReaderAction::Outline => self.open_outline_modal(),
            ReaderAction::Links => self.open_references_modal(),
            ReaderAction::Find => {
                self.in_doc_find_active = true;
            }
            ReaderAction::ToggleZen => {
                self.reader_fullscreen = !self.reader_fullscreen;
            }
        }
    }

    fn navigate_up_directory(&mut self) {
        let ctx = self.active_image_context();
        if let Some(src_url) = ctx.page_source_url.as_deref() {
            if let Some(parent_url) = compute_parent_web_url(src_url) {
                self.push_doc_history();
                self.status_message = format!("⬆ Parent folder: {parent_url}");
                self.spawn_fetch_url(parent_url, true);
                return;
            }
        }
        self.open_directory_browser(true);
    }

    fn open_directory_browser(&mut self, start_at_parent: bool) {
        let Some(doc) = self.active_doc.clone() else {
            self.status_message = "Open a document first to browse its directory".to_string();
            return;
        };

        // 1. If viewing a web GitHub/GitLab/blog page, jump to parent folder or open Links modal
        let ctx = self.active_image_context();
        if let Some(src_url) = ctx.page_source_url.as_deref() {
            if start_at_parent {
                if let Some(parent_url) = compute_parent_web_url(src_url) {
                    self.push_doc_history();
                    self.status_message = format!("Fetching directory {parent_url}...");
                    self.spawn_fetch_url(parent_url, true);
                    return;
                }
            } else if let Some(dir_url) = compute_web_tree_url(src_url) {
                if dir_url != src_url {
                    self.push_doc_history();
                    self.status_message = format!("Fetching directory {dir_url}...");
                    self.spawn_fetch_url(dir_url, true);
                    return;
                }
                // Already viewing a GitHub/GitLab tree folder -> show clickable Links navigator
                self.open_references_modal();
                return;
            } else if !self.rendered_links.is_empty() {
                self.open_references_modal();
                return;
            }
        }

        // 2. Local repo / notes document -> open interactive Directory Browser modal
        let fp = std::path::PathBuf::from(&doc.filepath);
        let Some(mut cur_dir) = fp.parent().map(|p| p.to_path_buf()) else {
            self.status_message = "No local directory for this document".to_string();
            return;
        };
        if !cur_dir.is_dir() {
            self.status_message = "Directory not available locally".to_string();
            return;
        }
        let repo_root = ctx
            .repo_dir
            .filter(|r| cur_dir.starts_with(r))
            .unwrap_or_else(|| cur_dir.clone());

        if start_at_parent && cur_dir != repo_root {
            if let Some(p) = cur_dir.parent() {
                if p.starts_with(&repo_root) {
                    cur_dir = p.to_path_buf();
                }
            }
        }

        let entries = read_dir_entries(&cur_dir, &repo_root);
        let initial_sel = entries
            .iter()
            .position(|e| e.path == fp)
            .unwrap_or(0);
        self.modal = ActiveModal::DirBrowser {
            repo: doc.repo,
            repo_root,
            current_dir: cur_dir,
            entries,
            selected: initial_sel,
        };
    }

    fn open_dir_browser_entry(
        &mut self,
        repo: String,
        repo_root: std::path::PathBuf,
        entry: DirEntryItem,
    ) {
        if entry.is_dir {
            let new_entries = read_dir_entries(&entry.path, &repo_root);
            self.modal = ActiveModal::DirBrowser {
                repo,
                repo_root,
                current_dir: entry.path,
                entries: new_entries,
                selected: 0,
            };
            return;
        }

        // File selected -> try SQLite indexed document first, otherwise read directly from disk!
        let path_str = entry.path.to_string_lossy().to_string();
        if let Ok(conn) = open_db(&self.paths.db_path) {
            if let Ok(Some(target_doc)) =
                find_document_by_path(&conn, &repo, std::slice::from_ref(&path_str), &[])
            {
                self.push_doc_history();
                self.modal = ActiveModal::None;
                self.focus = FocusPane::Reader;
                let title = target_doc.title.clone();
                self.reduce(AppMessage::DocumentLoaded(target_doc));
                self.status_message = format!("Opened: {title}");
                return;
            }
        }

        // Fallback: read unindexed local file directly (e.g. solver.py, Dockerfile, Makefile, .txt)
        match std::fs::read(&entry.path) {
            Ok(bytes) => {
                if bytes.len() > 2 * 1024 * 1024 || bytes[..bytes.len().min(1024)].contains(&0u8) {
                    self.status_message =
                        format!("Binary or large file ({} bytes): {}", bytes.len(), entry.name);
                    return;
                }
                let raw = String::from_utf8_lossy(&bytes).into_owned();
                let lower = entry.name.to_ascii_lowercase();
                let normalized = if lower.ends_with(".md") || lower.ends_with(".markdown") {
                    raw
                } else {
                    let lang = guess_fence_lang_from_name(&entry.name);
                    format!("# {}\n\n```{lang}\n{}\n```\n", entry.name, raw.trim_end_matches('\n'))
                };
                self.push_doc_history();
                self.modal = ActiveModal::None;
                self.focus = FocusPane::Reader;
                let doc = Document {
                    id: -1,
                    filepath: path_str,
                    repo,
                    category: "files".to_string(),
                    title: entry.name.clone(),
                    sha256: String::new(),
                    normalized,
                    updated_at: 0,
                };
                self.reduce(AppMessage::DocumentLoaded(doc));
                self.status_message = format!("Opened file: {}", entry.name);
            }
            Err(err) => {
                self.status_message = format!("Failed to read {}: {err}", entry.name);
            }
        }
    }

    fn activate_reader_link(&mut self, link: RenderedLink) {
        match link.kind {
            LinkKind::External => {
                let ctx = self.active_image_context();
                if should_fetch_link_in_app(&link.url, ctx.page_source_url.as_deref()) {
                    self.push_doc_history();
                    self.status_message = format!("Fetching & indexing {}...", link.url);
                    self.spawn_fetch_url(link.url, true);
                } else {
                    match open_url_in_browser(&link.url) {
                        Ok(()) => {
                            self.status_message = format!("Opened in browser: {}", link.url);
                        }
                        Err(err) => {
                            self.status_message = format!("Open error: {err}");
                        }
                    }
                }
            }
            LinkKind::Anchor => {
                if let Some(h) =
                    find_heading_for_anchor(&self.rendered_headings, &link.url, &link.label)
                {
                    self.reader_scroll = h.line.min(u16::MAX as usize) as u16;
                    self.status_message = format!("Jumped to: {}", h.text);
                } else {
                    self.status_message = format!("Section not found: {}", link.label);
                }
            }
            LinkKind::RelativeDoc => {
                let (raw_path, anchor_opt) = match link.url.split_once('#') {
                    Some((p, a)) => (p.trim(), Some(format!("#{a}"))),
                    None => (link.url.trim(), None),
                };

                // If active document is a crawled/fetched web page, resolve relative link against its web URL
                let ctx = self.active_image_context();
                if let Some(base_str) = ctx.page_source_url.as_deref() {
                    if let Ok(base) = url::Url::parse(base_str) {
                        if let Ok(joined) = base.join(&link.url) {
                            let target_url = joined.to_string();
                            self.push_doc_history();
                            self.status_message = format!("Fetching & indexing {target_url}...");
                            self.spawn_fetch_url(target_url, true);
                            return;
                        }
                    }
                }

                let Some(doc) = self.active_doc.clone() else {
                    return;
                };

                let (exact_cands, suffix_cands) =
                    build_relative_doc_candidates(&doc.filepath, ctx.repo_dir.as_deref(), raw_path);
                let db_path = self.paths.db_path.clone();
                let repo = doc.repo.clone();
                let link_label = link.label.clone();

                match open_db(&db_path)
                    .and_then(|conn| find_document_by_path(&conn, &repo, &exact_cands, &suffix_cands))
                {
                    Ok(Some(target_doc)) => {
                        self.push_doc_history();
                        self.pending_anchor = anchor_opt.map(|a| (a, link_label));
                        let title = target_doc.title.clone();
                        self.reduce(AppMessage::DocumentLoaded(target_doc));
                        if self.status_message.is_empty() {
                            self.status_message = format!("Opened guide: {title}");
                        }
                    }
                    _ => {
                        // Fallback: maybe the link label matches a heading inside this doc
                        if let Some(h) = find_heading_for_anchor(
                            &self.rendered_headings,
                            anchor_opt.as_deref().unwrap_or(raw_path),
                            &link.label,
                        ) {
                            self.reader_scroll = h.line.min(u16::MAX as usize) as u16;
                            self.status_message = format!("Jumped to: {}", h.text);
                        } else {
                            self.status_message =
                                format!("Linked page not indexed locally: {}", link.url);
                        }
                    }
                }
            }
        }
    }

    fn open_outline_modal(&mut self) {
        self.modal = ActiveModal::Outline {
            headings: self.rendered_headings.clone(),
            selected: 0,
        };
    }

    fn toggle_active_bookmark(&mut self) {
        let Some(doc) = &self.active_doc else {
            return;
        };
        if doc.id <= 0 {
            self.status_message = "Save web preview first (`s`) to bookmark it".to_string();
            return;
        }
        if let Ok(conn) = open_db(&self.paths.db_path) {
            if let Ok(now_bookmarked) = toggle_bookmark(&conn, doc.id) {
                self.active_doc_bookmarked = now_bookmarked;
                if now_bookmarked {
                    self.bookmarked_ids.insert(doc.id);
                    self.status_message = format!("★ Bookmarked: {}", doc.title);
                } else {
                    self.bookmarked_ids.remove(&doc.id);
                    self.status_message = format!("Removed bookmark: {}", doc.title);
                }
            }
        }
    }

    fn open_bookmarks_modal(&mut self) {
        let items = open_db(&self.paths.db_path)
            .and_then(|conn| list_bookmarks(&conn))
            .unwrap_or_default();
        self.modal = ActiveModal::Bookmarks { items, selected: 0 };
    }

    fn open_context_menu_at(&mut self, col: u16, row: u16, regions: &LayoutRegions) {
        let mut items: Vec<ContextMenuItem> = Vec::new();

        if rect_contains(regions.search_bar, col, row) {
            items.push(ContextMenuItem {
                label: "Paste".to_string(),
                action: ContextAction::PasteSearch,
            });
            if !self.query.is_empty() {
                items.push(ContextMenuItem {
                    label: "Copy Query".to_string(),
                    action: ContextAction::CopyText {
                        label: "search query".to_string(),
                        text: self.query.clone(),
                    },
                });
                items.push(ContextMenuItem {
                    label: "Clear Search".to_string(),
                    action: ContextAction::ClearSearch,
                });
            }
        } else if self.screen == ScreenMode::Workspace
            && !self.reader_fullscreen
            && rect_contains(regions.web_live, col, row)
        {
            let inner_y = row.saturating_sub(regions.web_live.y.saturating_add(1)) as usize;
            let idx = regions.web_live_offset + (inner_y / 2);
            if let Some(live) = self.live_results.get(idx).cloned() {
                self.focus = FocusPane::WebLive;
                self.selected_live = idx;
                items.push(ContextMenuItem {
                    label: "Fetch & Open".to_string(),
                    action: ContextAction::OpenWebLive {
                        title: live.title.clone(),
                        url: live.url.clone(),
                    },
                });
                items.push(ContextMenuItem {
                    label: "Copy URL".to_string(),
                    action: ContextAction::CopyText {
                        label: "URL".to_string(),
                        text: live.url.clone(),
                    },
                });
                items.push(ContextMenuItem {
                    label: "Open in Browser".to_string(),
                    action: ContextAction::OpenUrl(live.url),
                });
            }
        } else if self.screen == ScreenMode::Workspace
            && !self.reader_fullscreen
            && rect_contains(regions.results, col, row)
        {
            let inner_y = row.saturating_sub(regions.results.y.saturating_add(1)) as usize;
            let idx = regions.results_offset + (inner_y / 2);
            if let Some(hit) = self.results.get(idx).cloned() {
                self.focus = FocusPane::Results;
                self.selected_result = idx;
                items.push(ContextMenuItem {
                    label: "Open Guide".to_string(),
                    action: ContextAction::OpenLocalDoc(hit.id),
                });
                items.push(ContextMenuItem {
                    label: "Copy Title".to_string(),
                    action: ContextAction::CopyText {
                        label: "title".to_string(),
                        text: hit.title,
                    },
                });
                items.push(ContextMenuItem {
                    label: "Toggle Bookmark".to_string(),
                    action: ContextAction::ToggleBookmark,
                });
            }
        } else if self.screen == ScreenMode::Workspace && rect_contains(regions.reader, col, row) {
            self.focus = FocusPane::Reader;
            if rect_contains(regions.reader_text, col, row) {
                let inner_y = row.saturating_sub(regions.reader_text.y) as usize;
                let doc_line = self.reader_scroll as usize + inner_y;

                if let Some(block) = self
                    .rendered_code_blocks
                    .iter()
                    .find(|b| doc_line >= b.start_line && doc_line <= b.end_line)
                    .cloned()
                {
                    let filled = inject_variables(&block.raw_code, &self.vars.vars);
                    items.push(ContextMenuItem {
                        label: format!("Copy [{}] Code", block.language),
                        action: ContextAction::CopyText {
                            label: format!("[{}] code", block.language),
                            text: filled,
                        },
                    });
                } else if let Some(link) = self
                    .rendered_links
                    .iter()
                    .find(|l| l.line == doc_line && l.kind == LinkKind::External)
                    .cloned()
                {
                    items.push(ContextMenuItem {
                        label: "Fetch In-App".to_string(),
                        action: ContextAction::FetchUrlInApp(link.url.clone()),
                    });
                    items.push(ContextMenuItem {
                        label: "Copy Link URL".to_string(),
                        action: ContextAction::CopyText {
                            label: "link URL".to_string(),
                            text: link.url.clone(),
                        },
                    });
                    items.push(ContextMenuItem {
                        label: "Open in Browser".to_string(),
                        action: ContextAction::OpenUrl(link.url),
                    });
                } else if let Some((img_idx, _)) = self
                    .rendered_images
                    .iter()
                    .enumerate()
                    .find(|(_, img)| doc_line >= img.start_line && doc_line <= img.end_line)
                {
                    items.push(ContextMenuItem {
                        label: "Zoom Image".to_string(),
                        action: ContextAction::OpenImage(img_idx),
                    });
                } else if let Some(doc) = &self.active_doc {
                    items.push(ContextMenuItem {
                        label: "Copy Markdown".to_string(),
                        action: ContextAction::CopyText {
                            label: "guide Markdown".to_string(),
                            text: doc.normalized.clone(),
                        },
                    });
                }
            }

            items.push(ContextMenuItem {
                label: if self.active_doc_bookmarked {
                    "Remove Bookmark".to_string()
                } else {
                    "Bookmark Guide".to_string()
                },
                action: ContextAction::ToggleBookmark,
            });
            items.push(ContextMenuItem {
                label: "Find in Doc".to_string(),
                action: ContextAction::FindInDoc,
            });
        } else {
            items.push(ContextMenuItem {
                label: "Paste to Search".to_string(),
                action: ContextAction::PasteSearch,
            });
        }

        if !items.is_empty() {
            self.modal = ActiveModal::ContextMenu {
                x: col,
                y: row,
                items,
                selected: 0,
            };
        }
    }

    fn execute_context_action(&mut self, action: ContextAction) {
        match action {
            ContextAction::PasteSearch => match read_from_clipboard() {
                Ok(text) => {
                    let clean = text
                        .replace(['\r', '\n'], " ")
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    if !clean.is_empty() {
                        self.query.push_str(&clean);
                        if self.screen == ScreenMode::Home {
                            let q = self.query.clone();
                            self.run_query_in_workspace(q);
                        } else {
                            self.focus = FocusPane::Search;
                            self.spawn_search();
                            self.schedule_inline_live_search();
                        }
                        self.status_message = "Pasted from clipboard".to_string();
                    }
                }
                Err(err) => {
                    self.status_message = format!("Paste error: {err}");
                }
            },
            ContextAction::CopyText { label, text } => match copy_to_clipboard(&text) {
                Ok(_) => {
                    self.status_message = format!("Copied {label} to clipboard");
                }
                Err(err) => {
                    self.status_message = format!("Clipboard error: {err}");
                }
            },
            ContextAction::ClearSearch => {
                self.query.clear();
                self.live_results.clear();
                self.focus = FocusPane::Search;
                self.spawn_search();
            }
            ContextAction::OpenUrl(url) => match open_url_in_browser(&url) {
                Ok(()) => self.status_message = format!("Opened: {url}"),
                Err(err) => self.status_message = format!("Open error: {err}"),
            },
            ContextAction::FetchUrlInApp(url) => {
                self.status_message = format!("Fetching & indexing {url}...");
                self.spawn_fetch_url(url, true);
            }
            ContextAction::OpenImage(idx) => self.open_image_viewer(idx),
            ContextAction::ToggleBookmark => self.toggle_active_bookmark(),
            ContextAction::FindInDoc => {
                self.in_doc_find_active = true;
                self.focus = FocusPane::Reader;
            }
            ContextAction::OpenLocalDoc(doc_id) => {
                self.spawn_load_document(doc_id);
                self.focus = FocusPane::Reader;
            }
            ContextAction::OpenWebLive { title, url } => {
                self.status_message = format!("Fetching & indexing {title}...");
                self.spawn_fetch_url(url, true);
            }
        }
    }

    fn execute_status_action(&mut self, action: StatusAction) {
        match action {
            StatusAction::Search => {
                self.reader_fullscreen = false;
                if self.screen == ScreenMode::Loading {
                    self.screen = ScreenMode::Home;
                }
                self.focus = FocusPane::Search;
            }
            StatusAction::Live => {
                if self.offline_mode {
                    self.status_message = "Live search disabled in --offline mode".to_string();
                    return;
                }
                let initial_query = self.query.trim().to_string();
                let auto_run = !initial_query.is_empty();
                self.modal = ActiveModal::LiveSearch {
                    query: initial_query.clone(),
                    editing_query: !auto_run,
                    loading: auto_run,
                    results: Vec::new(),
                    selected: 0,
                    error: None,
                };
                if auto_run {
                    self.spawn_live_search(initial_query);
                }
            }
            StatusAction::Fullscreen => {
                if self.screen == ScreenMode::Workspace {
                    self.reader_fullscreen = !self.reader_fullscreen;
                    if self.reader_fullscreen {
                        self.focus = FocusPane::Reader;
                    }
                }
            }
            StatusAction::Code => self.open_code_extractor(),
            StatusAction::Outline => self.open_outline_modal(),
            StatusAction::Refs => self.open_references_modal(),
            StatusAction::Theme => self.cycle_theme(),
            StatusAction::Help => {
                self.modal = ActiveModal::Help;
            }
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) {
        let col = mouse.column;
        let row = mouse.row;
        let regions = self.regions.borrow().clone();

        // Modal mouse controls (scroll + click-to-select/activate using exact scroll offset)
        if !matches!(self.modal, ActiveModal::None) {
            self.handle_modal_mouse(mouse, regions.modal_list, regions.modal_list_offset);
            return;
        }

        // Clicking anywhere during Loading splash jumps straight to Home
        if self.screen == ScreenMode::Loading {
            if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
                self.screen = ScreenMode::Home;
                self.focus = FocusPane::Search;
            }
            return;
        }

        // Left-click interactions
        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            // 1. Clickable status bar buttons
            for (rect, action) in &regions.status_buttons {
                if rect_contains(*rect, col, row) {
                    self.execute_status_action(*action);
                    return;
                }
            }

            // 2. Home screen clickable suggestion chips
            if self.screen == ScreenMode::Home {
                for (rect, chip_query) in &regions.home_chips {
                    if rect_contains(*rect, col, row) {
                        self.run_query_in_workspace(chip_query.clone());
                        return;
                    }
                }
                if rect_contains(regions.search_bar, col, row) {
                    self.focus = FocusPane::Search;
                }
                return;
            }

            // 3. Workspace panes
            if rect_contains(regions.search_bar, col, row) {
                self.reader_fullscreen = false;
                self.focus = FocusPane::Search;
                return;
            }

            if !self.reader_fullscreen && rect_contains(regions.categories, col, row) {
                self.focus = FocusPane::Categories;
                let inner_y = row.saturating_sub(regions.categories.y.saturating_add(1)) as usize;
                let clicked_idx = regions.categories_offset + inner_y;
                let total_cats = self.categories.len() + 1;
                if clicked_idx < total_cats {
                    self.selected_category = clicked_idx;
                    if clicked_idx == 0 {
                        self.active_category = None;
                    } else if let Some((cat, _)) = self.categories.get(clicked_idx - 1) {
                        self.active_category = Some(cat.clone());
                    }
                    self.spawn_search();
                }
                return;
            }

            if !self.reader_fullscreen && rect_contains(regions.results, col, row) {
                self.focus = FocusPane::Results;
                let inner_y = row.saturating_sub(regions.results.y.saturating_add(1)) as usize;
                let clicked_idx = regions.results_offset + (inner_y / 2);
                let has_separate_live = regions.web_live.height > 0;
                let total = if has_separate_live {
                    self.results.len()
                } else {
                    self.results.len() + self.live_results.len()
                };
                if clicked_idx < total {
                    let already_selected = clicked_idx == self.selected_result;
                    self.select_result_index(clicked_idx);
                    if already_selected && clicked_idx < self.results.len() {
                        self.focus = FocusPane::Reader;
                    }
                }
                return;
            }

            if !self.reader_fullscreen && rect_contains(regions.web_live, col, row) {
                self.focus = FocusPane::WebLive;
                let inner_y = row.saturating_sub(regions.web_live.y.saturating_add(1)) as usize;
                let clicked_idx = regions.web_live_offset + (inner_y / 2);
                if let Some(live) = self.live_results.get(clicked_idx).cloned() {
                    self.selected_live = clicked_idx;
                    self.push_doc_history();
                    self.status_message = format!("Fetching & indexing [{}] {}...", live.source, live.title);
                    self.spawn_fetch_url(live.url, true);
                }
                return;
            }

            for (btn_rect, action) in &regions.reader_buttons {
                if rect_contains(*btn_rect, col, row) {
                    self.execute_reader_action(*action);
                    return;
                }
            }

            if rect_contains(regions.reader_text, col, row) {
                self.focus = FocusPane::Reader;
                let inner_y = row.saturating_sub(regions.reader_text.y) as usize;
                let doc_line = self.reader_scroll as usize + inner_y;

                // 1. Exact visual-line hit test for clickable TOC anchors, relative guides & web links
                if let Some(link) = self
                    .rendered_links
                    .iter()
                    .find(|l| l.line == doc_line)
                    .cloned()
                {
                    self.activate_reader_link(link);
                    return;
                }

                // 2. Exact visual-line hit test for clickable inline images (opens Lightbox modal)
                if let Some((img_idx, _)) = self
                    .rendered_images
                    .iter()
                    .enumerate()
                    .find(|(_, img)| doc_line >= img.start_line && doc_line <= img.end_line)
                {
                    self.open_image_viewer(img_idx);
                    return;
                }

                // 3. Exact visual-line hit test for one-click command copy
                if let Some(block) = self
                    .rendered_code_blocks
                    .iter()
                    .find(|b| doc_line >= b.start_line && doc_line <= b.end_line)
                    .cloned()
                {
                    let rendered = inject_variables(&block.raw_code, &self.vars.vars);
                    match copy_to_clipboard(&rendered) {
                        Ok(_) => {
                            self.status_message =
                                format!("Copied [{}] command to clipboard", block.language);
                        }
                        Err(err) => {
                            self.status_message = format!("Clipboard error: {err}");
                        }
                    }
                }
                return;
            }
            if rect_contains(regions.reader, col, row) {
                self.focus = FocusPane::Reader;
                return;
            }
            return;
        }

        // Right-click opens a compact, context-aware floating menu (Copy, Paste, Bookmark, etc.)
        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Right)) {
            self.open_context_menu_at(col, row, &regions);
            return;
        }

        // Hover-aware mouse wheel scrolling
        if self.screen == ScreenMode::Workspace {
            match mouse.kind {
                MouseEventKind::ScrollDown => {
                    if !self.reader_fullscreen && rect_contains(regions.web_live, col, row) {
                        self.move_live_selection(1);
                    } else if !self.reader_fullscreen && rect_contains(regions.results, col, row) {
                        self.move_result_selection(1);
                    } else if !self.reader_fullscreen && rect_contains(regions.categories, col, row)
                    {
                        let total = self.categories.len() + 1;
                        if total > 0 {
                            self.selected_category = (self.selected_category + 1) % total;
                        }
                    } else {
                        self.reader_scroll = self.reader_scroll.saturating_add(3);
                    }
                }
                MouseEventKind::ScrollUp => {
                    if !self.reader_fullscreen && rect_contains(regions.web_live, col, row) {
                        self.move_live_selection(-1);
                    } else if !self.reader_fullscreen && rect_contains(regions.results, col, row) {
                        self.move_result_selection(-1);
                    } else if !self.reader_fullscreen && rect_contains(regions.categories, col, row)
                    {
                        let total = self.categories.len() + 1;
                        if total > 0 {
                            self.selected_category = (self.selected_category + total - 1) % total;
                        }
                    } else {
                        self.reader_scroll = self.reader_scroll.saturating_sub(3);
                    }
                }
                _ => {}
            }
        }
    }

    fn handle_modal_mouse(
        &mut self,
        mouse: MouseEvent,
        list_rect: Option<Rect>,
        list_offset: usize,
    ) {
        if matches!(self.modal, ActiveModal::Help | ActiveModal::ImageViewer { .. }) {
            if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
                self.modal = ActiveModal::None;
            }
            return;
        }
        let Some(rect) = list_rect else {
            return;
        };
        if !rect_contains(rect, mouse.column, mouse.row) {
            if matches!(self.modal, ActiveModal::ContextMenu { .. })
                && matches!(
                    mouse.kind,
                    MouseEventKind::Down(MouseButton::Left | MouseButton::Right)
                )
            {
                self.modal = ActiveModal::None;
                if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Right)) {
                    let regions = self.regions.borrow().clone();
                    self.open_context_menu_at(mouse.column, mouse.row, &regions);
                }
            }
            return;
        }
        let rel_y = mouse.row.saturating_sub(rect.y) as usize;
        if let ActiveModal::ContextMenu {
            items, selected, ..
        } = &mut self.modal
        {
            if items.is_empty() {
                self.modal = ActiveModal::None;
                return;
            }
            match mouse.kind {
                MouseEventKind::ScrollDown => {
                    *selected = (*selected + 1) % items.len();
                }
                MouseEventKind::ScrollUp => {
                    *selected = (*selected + items.len() - 1) % items.len();
                }
                MouseEventKind::Down(MouseButton::Left) if list_offset + rel_y < items.len() => {
                    let action = items[list_offset + rel_y].action.clone();
                    self.modal = ActiveModal::None;
                    self.execute_context_action(action);
                }
                _ => {}
            }
            return;
        }
        match &mut self.modal {
            ActiveModal::LiveSearch {
                results,
                selected,
                editing_query,
                ..
            } => {
                if results.is_empty() {
                    return;
                }
                match mouse.kind {
                    MouseEventKind::ScrollDown => {
                        *selected = (*selected + 1) % results.len();
                        *editing_query = false;
                    }
                    MouseEventKind::ScrollUp => {
                        *selected = (*selected + results.len() - 1) % results.len();
                        *editing_query = false;
                    }
                    MouseEventKind::Down(MouseButton::Left)
                        if list_offset + (rel_y / 2) < results.len() =>
                    {
                        let idx = list_offset + (rel_y / 2);
                        let url = results[idx].url.clone();
                        let was_selected = *selected == idx && !*editing_query;
                        *selected = idx;
                        *editing_query = false;
                        if was_selected {
                            self.status_message = format!("Fetching & indexing {url}...");
                            self.spawn_fetch_url(url, true);
                        }
                    }
                    _ => {}
                }
            }
            ActiveModal::CodeExtractor {
                blocks,
                selected,
                apply_vars,
            } => {
                if blocks.is_empty() {
                    return;
                }
                match mouse.kind {
                    MouseEventKind::ScrollDown => {
                        *selected = (*selected + 1) % blocks.len();
                    }
                    MouseEventKind::ScrollUp => {
                        *selected = (*selected + blocks.len() - 1) % blocks.len();
                    }
                    MouseEventKind::Down(MouseButton::Left)
                        if list_offset + rel_y < blocks.len() =>
                    {
                        let idx = list_offset + rel_y;
                        let was_selected = *selected == idx;
                        *selected = idx;
                        if was_selected {
                            let code = if *apply_vars {
                                inject_variables(&blocks[idx].raw_code, &self.vars.vars)
                            } else {
                                blocks[idx].raw_code.clone()
                            };
                            match copy_to_clipboard(&code) {
                                Ok(_) => {
                                    self.status_message =
                                        format!("Copied block #{} to clipboard", idx + 1);
                                    self.modal = ActiveModal::None;
                                }
                                Err(err) => {
                                    self.status_message = format!("Clipboard error: {err}");
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            ActiveModal::RuntimeVars {
                entries, selected, ..
            } => {
                if entries.is_empty() {
                    return;
                }
                match mouse.kind {
                    MouseEventKind::ScrollDown => {
                        *selected = (*selected + 1) % entries.len();
                    }
                    MouseEventKind::ScrollUp => {
                        *selected = (*selected + entries.len() - 1) % entries.len();
                    }
                    MouseEventKind::Down(MouseButton::Left)
                        if list_offset + rel_y < entries.len() =>
                    {
                        *selected = list_offset + rel_y;
                    }
                    _ => {}
                }
            }
            ActiveModal::References { links, selected } => {
                if links.is_empty() {
                    return;
                }
                match mouse.kind {
                    MouseEventKind::ScrollDown => {
                        *selected = (*selected + 1) % links.len();
                    }
                    MouseEventKind::ScrollUp => {
                        *selected = (*selected + links.len() - 1) % links.len();
                    }
                    MouseEventKind::Down(MouseButton::Left)
                        if list_offset + (rel_y / 2) < links.len() =>
                    {
                        let idx = list_offset + (rel_y / 2);
                        let link = links[idx].clone();
                        let was_selected = *selected == idx;
                        *selected = idx;
                        if was_selected {
                            self.modal = ActiveModal::None;
                            self.activate_reader_link(link);
                        }
                    }
                    MouseEventKind::Down(MouseButton::Right)
                        if list_offset + (rel_y / 2) < links.len() =>
                    {
                        let idx = list_offset + (rel_y / 2);
                        let url = links[idx].url.clone();
                        self.modal = ActiveModal::None;
                        match open_url_in_browser(&url) {
                            Ok(()) => {
                                self.status_message = format!("Opened in browser: {url}");
                            }
                            Err(err) => {
                                self.status_message = format!("Open error: {err}");
                            }
                        }
                    }
                    _ => {}
                }
            }
            ActiveModal::DirBrowser {
                repo,
                repo_root,
                entries,
                selected,
                ..
            } => {
                if entries.is_empty() {
                    return;
                }
                match mouse.kind {
                    MouseEventKind::ScrollDown => {
                        *selected = (*selected + 1) % entries.len();
                    }
                    MouseEventKind::ScrollUp => {
                        *selected = (*selected + entries.len() - 1) % entries.len();
                    }
                    MouseEventKind::Down(MouseButton::Left)
                        if list_offset + rel_y < entries.len() =>
                    {
                        let idx = list_offset + rel_y;
                        let entry = entries[idx].clone();
                        let repo_c = repo.clone();
                        let root_c = repo_root.clone();
                        self.open_dir_browser_entry(repo_c, root_c, entry);
                    }
                    _ => {}
                }
            }
            ActiveModal::Outline { headings, selected } => {
                if headings.is_empty() {
                    return;
                }
                match mouse.kind {
                    MouseEventKind::ScrollDown => {
                        *selected = (*selected + 1) % headings.len();
                    }
                    MouseEventKind::ScrollUp => {
                        *selected = (*selected + headings.len() - 1) % headings.len();
                    }
                    MouseEventKind::Down(MouseButton::Left)
                        if list_offset + rel_y < headings.len() =>
                    {
                        let idx = list_offset + rel_y;
                        let target_line = headings[idx].line;
                        self.reader_scroll = target_line.min(u16::MAX as usize) as u16;
                        self.modal = ActiveModal::None;
                        self.focus = FocusPane::Reader;
                    }
                    _ => {}
                }
            }
            ActiveModal::Bookmarks { items, selected } => {
                if items.is_empty() {
                    return;
                }
                match mouse.kind {
                    MouseEventKind::ScrollDown => {
                        *selected = (*selected + 1) % items.len();
                    }
                    MouseEventKind::ScrollUp => {
                        *selected = (*selected + items.len() - 1) % items.len();
                    }
                    MouseEventKind::Down(MouseButton::Left)
                        if list_offset + rel_y < items.len() =>
                    {
                        let idx = list_offset + rel_y;
                        let doc_id = items[idx].id;
                        self.modal = ActiveModal::None;
                        self.screen = ScreenMode::Workspace;
                        self.focus = FocusPane::Reader;
                        self.spawn_load_document(doc_id);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn handle_key(&mut self, key: KeyEvent) {
        // Always allow Ctrl+C to quit immediately
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }

        if !matches!(self.modal, ActiveModal::None) {
            self.handle_modal_key(key);
            return;
        }

        // Any key during Loading splash immediately enters Home (and forwards typed chars!)
        if self.screen == ScreenMode::Loading {
            self.screen = ScreenMode::Home;
            self.focus = FocusPane::Search;
            if let KeyCode::Char(c) = key.code {
                if !key.modifiers.contains(KeyModifiers::CONTROL) {
                    self.query.push(c);
                    self.screen = ScreenMode::Workspace;
                    self.spawn_search();
                    self.schedule_inline_live_search();
                }
            }
            return;
        }

        // Global Ctrl+G -> Dedicated Live Search modal (0xdf + Wikipedia + Google + DDG + GitHub)
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('g') {
            self.execute_status_action(StatusAction::Live);
            return;
        }

        // Global Ctrl+F -> In-document find inside the active guide
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && key.code == KeyCode::Char('f')
            && self.screen == ScreenMode::Workspace
        {
            self.in_doc_find_active = true;
            self.focus = FocusPane::Reader;
            return;
        }

        if self.in_doc_find_active && self.screen == ScreenMode::Workspace {
            self.handle_in_doc_find_key(key);
            return;
        }

        // Google-style centered Home screen key handling
        if self.screen == ScreenMode::Home {
            self.handle_home_key(key);
            return;
        }

        // Tab / BackTab cycles panes from anywhere (even Search)
        let has_web_live = self.regions.borrow().web_live.height > 0;
        if key.code == KeyCode::Tab {
            self.focus = self.focus.next(has_web_live);
            return;
        }
        if key.code == KeyCode::BackTab {
            self.focus = self.focus.prev(has_web_live);
            return;
        }

        if self.focus == FocusPane::Search {
            self.handle_search_key(key);
            return;
        }

        // Global non-typing keybindings
        match key.code {
            KeyCode::Char('q') => {
                self.should_quit = true;
                return;
            }
            KeyCode::Char('?') => {
                self.modal = ActiveModal::Help;
                return;
            }
            KeyCode::Char('/') => {
                self.reader_fullscreen = false;
                self.focus = FocusPane::Search;
                return;
            }
            KeyCode::Char('f') => {
                self.reader_fullscreen = !self.reader_fullscreen;
                if self.reader_fullscreen {
                    self.focus = FocusPane::Reader;
                }
                return;
            }
            KeyCode::Char('T') => {
                self.cycle_theme();
                return;
            }
            KeyCode::Char('H') => {
                self.enter_home();
                return;
            }
            KeyCode::Char('y') => {
                self.open_code_extractor();
                return;
            }
            KeyCode::Char('t') => {
                self.open_outline_modal();
                return;
            }
            KeyCode::Char('o') => {
                self.open_references_modal();
                return;
            }
            KeyCode::Char('i') => {
                self.open_image_viewer(0);
                return;
            }
            KeyCode::Char('I') => {
                self.toggle_inline_images();
                return;
            }
            KeyCode::Char('b') => {
                self.toggle_active_bookmark();
                return;
            }
            KeyCode::Char('B') => {
                self.open_bookmarks_modal();
                return;
            }
            KeyCode::Char('v') => {
                self.open_runtime_vars();
                return;
            }
            KeyCode::Char('w') => {
                self.modal = ActiveModal::UrlFetch {
                    input: String::new(),
                    loading: false,
                    preview: None,
                    error: None,
                };
                return;
            }
            KeyCode::Char('S') => {
                self.spawn_git_sync_and_index();
                return;
            }
            KeyCode::Char('C') => {
                self.spawn_feed_crawl_and_index();
                return;
            }
            _ => {}
        }

        match self.focus {
            FocusPane::Categories => self.handle_categories_key(key),
            FocusPane::Results => self.handle_results_key(key),
            FocusPane::WebLive => self.handle_web_live_key(key),
            FocusPane::Reader => self.handle_reader_key(key),
            FocusPane::Search => {}
        }
    }

    fn handle_in_doc_find_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.in_doc_find_active = false;
                self.in_doc_find_query.clear();
                self.find_matches.clear();
                self.find_match_idx = 0;
                self.rerender_active_document();
            }
            KeyCode::Enter => {
                self.jump_to_find_match(1);
            }
            KeyCode::Backspace => {
                self.in_doc_find_query.pop();
                self.find_match_idx = 0;
                self.rerender_active_document();
                if let Some(&first_line) = self.find_matches.first() {
                    self.reader_scroll = first_line.saturating_sub(2).min(u16::MAX as usize) as u16;
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.in_doc_find_query.push(c);
                self.find_match_idx = 0;
                self.rerender_active_document();
                if let Some(&first_line) = self.find_matches.first() {
                    self.reader_scroll = first_line.saturating_sub(2).min(u16::MAX as usize) as u16;
                }
            }
            _ => {}
        }
    }

    fn handle_home_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                if self.query.is_empty() {
                    self.should_quit = true;
                } else {
                    self.query.clear();
                }
            }
            KeyCode::Enter => {
                self.screen = ScreenMode::Workspace;
                self.focus = FocusPane::Results;
                self.spawn_search();
                self.schedule_inline_live_search();
            }
            KeyCode::Backspace => {
                self.query.pop();
            }
            KeyCode::Char('?') if self.query.is_empty() => {
                self.modal = ActiveModal::Help;
            }
            KeyCode::Char('B') if self.query.is_empty() => {
                self.open_bookmarks_modal();
            }
            KeyCode::Char('T') if self.query.is_empty() => {
                self.cycle_theme();
            }
            KeyCode::Char('S') if self.query.is_empty() => {
                self.spawn_git_sync_and_index();
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.query.push(c);
                self.screen = ScreenMode::Workspace;
                self.focus = FocusPane::Search;
                self.spawn_search();
                self.schedule_inline_live_search();
            }
            _ => {}
        }
    }

    fn handle_search_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                if self.query.trim().is_empty() {
                    self.enter_home();
                } else {
                    self.focus = FocusPane::Results;
                }
            }
            KeyCode::Enter => {
                self.focus = FocusPane::Results;
                let trimmed = self.query.trim().to_string();
                if trimmed.len() >= 2 && self.live_results.is_empty() && !self.live_searching {
                    self.live_debounce_deadline = None;
                    self.spawn_inline_live_search(trimmed);
                }
            }
            KeyCode::Down => {
                self.focus = FocusPane::Results;
            }
            KeyCode::Backspace => {
                if self.query.pop().is_some() {
                    self.spawn_search();
                    self.schedule_inline_live_search();
                }
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if !self.query.is_empty() {
                    self.query.clear();
                    self.spawn_search();
                    self.schedule_inline_live_search();
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.query.push(c);
                self.spawn_search();
                self.schedule_inline_live_search();
            }
            _ => {}
        }
    }

    fn handle_categories_key(&mut self, key: KeyEvent) {
        let total_items = self.categories.len() + 1;
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => {
                if total_items > 0 {
                    self.selected_category = (self.selected_category + 1) % total_items;
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if total_items > 0 {
                    self.selected_category =
                        (self.selected_category + total_items - 1) % total_items;
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                if self.selected_category == 0 {
                    self.active_category = None;
                } else if let Some((cat, _)) = self.categories.get(self.selected_category - 1) {
                    self.active_category = Some(cat.clone());
                }
                self.spawn_search();
                self.focus = FocusPane::Results;
            }
            _ => {}
        }
    }

    fn handle_results_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => self.move_result_selection(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_result_selection(-1),
            KeyCode::PageDown => self.move_result_selection(10),
            KeyCode::PageUp => self.move_result_selection(-10),
            KeyCode::Char('g') => {
                if self.results.len() + self.live_results.len() > 0 {
                    self.select_result_index(0);
                }
            }
            KeyCode::Char('G') => {
                let total = self.results.len() + self.live_results.len();
                if total > 0 {
                    self.select_result_index(total - 1);
                }
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                let idx = self.selected_result;
                if idx >= self.results.len() {
                    let live_idx = idx - self.results.len();
                    if let Some(live) = self.live_results.get(live_idx).cloned() {
                        self.status_message = format!("Fetching & indexing {}...", live.title);
                        self.spawn_fetch_url(live.url, true);
                        return;
                    }
                }
                self.focus = FocusPane::Reader;
            }
            _ => {}
        }
    }

    fn handle_web_live_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => self.move_live_selection(1),
            KeyCode::Up | KeyCode::Char('k') => {
                if self.selected_live == 0 && !self.results.is_empty() {
                    self.focus = FocusPane::Results;
                } else {
                    self.move_live_selection(-1);
                }
            }
            KeyCode::Char('g') => {
                if !self.live_results.is_empty() {
                    self.selected_live = 0;
                }
            }
            KeyCode::Char('G') => {
                if !self.live_results.is_empty() {
                    self.selected_live = self.live_results.len() - 1;
                }
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                if let Some(live) = self.live_results.get(self.selected_live).cloned() {
                    self.push_doc_history();
                    self.status_message =
                        format!("Fetching & indexing [{}] {}...", live.source, live.title);
                    self.spawn_fetch_url(live.url, true);
                }
            }
            _ => {}
        }
    }

    fn move_live_selection(&mut self, delta: isize) {
        let total = self.live_results.len();
        if total == 0 {
            return;
        }
        self.selected_live = (self.selected_live as isize + delta).clamp(0, total as isize - 1) as usize;
    }

    fn handle_reader_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => {
                self.reader_scroll = self.reader_scroll.saturating_add(1);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.reader_scroll = self.reader_scroll.saturating_sub(1);
            }
            KeyCode::PageDown | KeyCode::Char(' ') => {
                self.reader_scroll = self.reader_scroll.saturating_add(15);
            }
            KeyCode::PageUp | KeyCode::Char('b') => {
                self.reader_scroll = self.reader_scroll.saturating_sub(15);
            }
            KeyCode::Esc if self.reader_fullscreen => {
                self.reader_fullscreen = false;
            }
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.reader_scroll = self.reader_scroll.saturating_add(12);
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.reader_scroll = self.reader_scroll.saturating_sub(12);
            }
            KeyCode::Char('g') | KeyCode::Home => {
                self.reader_scroll = 0;
            }
            KeyCode::Char('G') | KeyCode::End => {
                let total = self.rendered_doc.lines.len();
                self.reader_scroll = total.saturating_sub(10).min(u16::MAX as usize) as u16;
            }
            KeyCode::Char('n') => {
                self.jump_to_find_match(1);
            }
            KeyCode::Char('N') => {
                self.jump_to_find_match(-1);
            }
            KeyCode::Backspace | KeyCode::Char('[') => {
                self.navigate_back();
            }
            KeyCode::Left if key.modifiers.contains(KeyModifiers::ALT) => {
                self.navigate_back();
            }
            KeyCode::Char(']') => {
                self.navigate_forward();
            }
            KeyCode::Right if key.modifiers.contains(KeyModifiers::ALT) => {
                self.navigate_forward();
            }
            KeyCode::Char('u') => {
                self.navigate_up_directory();
            }
            KeyCode::Char('d') => {
                self.open_directory_browser(false);
            }
            KeyCode::Left | KeyCode::Char('h') => {
                self.focus = FocusPane::Results;
            }
            _ => {}
        }
    }

    fn handle_modal_key(&mut self, key: KeyEvent) {
        let modal = std::mem::replace(&mut self.modal, ActiveModal::None);
        match modal {
            ActiveModal::None => {}
            ActiveModal::CodeExtractor {
                blocks,
                mut selected,
                mut apply_vars,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {}
                KeyCode::Down | KeyCode::Char('j') => {
                    if !blocks.is_empty() {
                        selected = (selected + 1) % blocks.len();
                    }
                    self.modal = ActiveModal::CodeExtractor {
                        blocks,
                        selected,
                        apply_vars,
                    };
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if !blocks.is_empty() {
                        selected = (selected + blocks.len() - 1) % blocks.len();
                    }
                    self.modal = ActiveModal::CodeExtractor {
                        blocks,
                        selected,
                        apply_vars,
                    };
                }
                KeyCode::Char('t') => {
                    apply_vars = !apply_vars;
                    self.modal = ActiveModal::CodeExtractor {
                        blocks,
                        selected,
                        apply_vars,
                    };
                }
                KeyCode::Enter | KeyCode::Char('y') => {
                    if let Some(block) = blocks.get(selected) {
                        let text = if apply_vars {
                            inject_variables(&block.raw_code, &self.vars.vars)
                        } else {
                            block.raw_code.clone()
                        };
                        match copy_to_clipboard(&text) {
                            Ok(backend) => {
                                self.status_message = format!(
                                    "Copied block #{} via {}",
                                    block.index + 1,
                                    backend.label()
                                );
                            }
                            Err(err) => {
                                self.status_message = format!("Clipboard error: {err}");
                            }
                        }
                    }
                }
                _ => {
                    self.modal = ActiveModal::CodeExtractor {
                        blocks,
                        selected,
                        apply_vars,
                    };
                }
            },
            ActiveModal::RuntimeVars {
                mut entries,
                mut selected,
                mut editing,
            } => {
                if let Some(mut edit) = editing.take() {
                    match key.code {
                        KeyCode::Esc => {
                            // Cancel edit
                        }
                        KeyCode::Tab => {
                            if edit.is_new {
                                edit.editing_key = !edit.editing_key;
                            }
                            editing = Some(edit);
                        }
                        KeyCode::Enter => {
                            let clean_key = edit.key.trim().to_string();
                            if !clean_key.is_empty() {
                                self.vars.vars.insert(clean_key, edit.value.clone());
                                if let Err(err) = self.paths.save_vars(&self.vars) {
                                    self.status_message = format!("Failed to save vars: {err}");
                                } else {
                                    self.status_message = "Saved vars.toml".to_string();
                                }
                                entries = self
                                    .vars
                                    .vars
                                    .iter()
                                    .map(|(k, v)| (k.clone(), v.clone()))
                                    .collect();
                                selected = selected.min(entries.len().saturating_sub(1));
                            }
                        }
                        KeyCode::Backspace => {
                            if edit.editing_key {
                                edit.key.pop();
                            } else {
                                edit.value.pop();
                            }
                            editing = Some(edit);
                        }
                        KeyCode::Char(c) => {
                            if edit.editing_key {
                                edit.key.push(c);
                            } else {
                                edit.value.push(c);
                            }
                            editing = Some(edit);
                        }
                        _ => {
                            editing = Some(edit);
                        }
                    }
                    self.modal = ActiveModal::RuntimeVars {
                        entries,
                        selected,
                        editing,
                    };
                } else {
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => {}
                        KeyCode::Down | KeyCode::Char('j') => {
                            if !entries.is_empty() {
                                selected = (selected + 1) % entries.len();
                            }
                            self.modal = ActiveModal::RuntimeVars {
                                entries,
                                selected,
                                editing: None,
                            };
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            if !entries.is_empty() {
                                selected = (selected + entries.len() - 1) % entries.len();
                            }
                            self.modal = ActiveModal::RuntimeVars {
                                entries,
                                selected,
                                editing: None,
                            };
                        }
                        KeyCode::Enter | KeyCode::Char('e') => {
                            let edit = entries.get(selected).map(|(k, v)| VarEditState {
                                is_new: false,
                                key: k.clone(),
                                value: v.clone(),
                                editing_key: false,
                            });
                            self.modal = ActiveModal::RuntimeVars {
                                entries,
                                selected,
                                editing: edit,
                            };
                        }
                        KeyCode::Char('a') => {
                            self.modal = ActiveModal::RuntimeVars {
                                entries,
                                selected,
                                editing: Some(VarEditState {
                                    is_new: true,
                                    key: String::new(),
                                    value: String::new(),
                                    editing_key: true,
                                }),
                            };
                        }
                        KeyCode::Char('d') => {
                            if let Some((k, _)) = entries.get(selected).cloned() {
                                self.vars.vars.remove(&k);
                                let _ = self.paths.save_vars(&self.vars);
                                entries = self
                                    .vars
                                    .vars
                                    .iter()
                                    .map(|(k, v)| (k.clone(), v.clone()))
                                    .collect();
                                selected = selected.min(entries.len().saturating_sub(1));
                                self.status_message = format!("Deleted var {k}");
                            }
                            self.modal = ActiveModal::RuntimeVars {
                                entries,
                                selected,
                                editing: None,
                            };
                        }
                        _ => {
                            self.modal = ActiveModal::RuntimeVars {
                                entries,
                                selected,
                                editing: None,
                            };
                        }
                    }
                }
            }
            ActiveModal::UrlFetch {
                mut input,
                mut loading,
                preview,
                mut error,
            } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if let Some(page) = preview {
                        self.spawn_save_page(page, "fetched".to_string(), "notes".to_string());
                    } else if !input.trim().is_empty() {
                        loading = true;
                        error = None;
                        self.spawn_fetch_url(input.trim().to_string(), true);
                        self.modal = ActiveModal::UrlFetch {
                            input,
                            loading,
                            preview: None,
                            error,
                        };
                    }
                }
                KeyCode::Enter => {
                    if !input.trim().is_empty() {
                        loading = true;
                        error = None;
                        self.spawn_fetch_url(input.trim().to_string(), false);
                    }
                    self.modal = ActiveModal::UrlFetch {
                        input,
                        loading,
                        preview,
                        error,
                    };
                }
                KeyCode::Backspace => {
                    input.pop();
                    self.modal = ActiveModal::UrlFetch {
                        input,
                        loading,
                        preview,
                        error,
                    };
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    input.push(c);
                    self.modal = ActiveModal::UrlFetch {
                        input,
                        loading,
                        preview,
                        error,
                    };
                }
                _ => {
                    self.modal = ActiveModal::UrlFetch {
                        input,
                        loading,
                        preview,
                        error,
                    };
                }
            },
            ActiveModal::LiveSearch {
                mut query,
                mut editing_query,
                mut loading,
                results,
                mut selected,
                mut error,
            } => {
                if editing_query {
                    match key.code {
                        KeyCode::Esc => {
                            if results.is_empty() {
                                return;
                            }
                            editing_query = false;
                        }
                        KeyCode::Enter => {
                            if !query.trim().is_empty() {
                                loading = true;
                                error = None;
                                editing_query = false;
                                self.spawn_live_search(query.trim().to_string());
                            }
                        }
                        KeyCode::Backspace => {
                            query.pop();
                        }
                        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                            query.push(c);
                        }
                        _ => {}
                    }
                    self.modal = ActiveModal::LiveSearch {
                        query,
                        editing_query,
                        loading,
                        results,
                        selected,
                        error,
                    };
                } else {
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => {}
                        KeyCode::Char('/') => {
                            self.modal = ActiveModal::LiveSearch {
                                query,
                                editing_query: true,
                                loading,
                                results,
                                selected,
                                error,
                            };
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            if !results.is_empty() {
                                selected = (selected + 1) % results.len();
                            }
                            self.modal = ActiveModal::LiveSearch {
                                query,
                                editing_query,
                                loading,
                                results,
                                selected,
                                error,
                            };
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            if !results.is_empty() {
                                selected = (selected + results.len() - 1) % results.len();
                            }
                            self.modal = ActiveModal::LiveSearch {
                                query,
                                editing_query,
                                loading,
                                results,
                                selected,
                                error,
                            };
                        }
                        KeyCode::Enter => {
                            if let Some(hit) = results.get(selected) {
                                self.status_message = format!("Fetching {}...", hit.url);
                                self.spawn_fetch_url(hit.url.clone(), false);
                            }
                        }
                        KeyCode::Char('s') => {
                            if let Some(hit) = results.get(selected) {
                                self.status_message = format!("Fetching & saving {}...", hit.url);
                                self.spawn_fetch_url(hit.url.clone(), true);
                            }
                        }
                        _ => {
                            self.modal = ActiveModal::LiveSearch {
                                query,
                                editing_query,
                                loading,
                                results,
                                selected,
                                error,
                            };
                        }
                    }
                }
            }
            ActiveModal::SyncStatus {
                title,
                running,
                logs,
            } => match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => {}
                _ => {
                    self.modal = ActiveModal::SyncStatus {
                        title,
                        running,
                        logs,
                    };
                }
            },
            ActiveModal::References {
                links,
                mut selected,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {}
                KeyCode::Down | KeyCode::Char('j') => {
                    if !links.is_empty() {
                        selected = (selected + 1) % links.len();
                    }
                    self.modal = ActiveModal::References { links, selected };
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if !links.is_empty() {
                        selected = (selected + links.len() - 1) % links.len();
                    }
                    self.modal = ActiveModal::References { links, selected };
                }
                KeyCode::Enter => {
                    if let Some(link) = links.get(selected).cloned() {
                        self.activate_reader_link(link);
                    }
                }
                KeyCode::Char('o') => {
                    if let Some(link) = links.get(selected) {
                        match open_url_in_browser(&link.url) {
                            Ok(()) => {
                                self.status_message = format!("Opened in browser: {}", link.url);
                            }
                            Err(err) => {
                                self.status_message = format!("Open error: {err}");
                            }
                        }
                    }
                }
                KeyCode::Char('f') => {
                    if let Some(link) = links.get(selected) {
                        self.push_doc_history();
                        self.status_message = format!("Fetching & indexing {}...", link.url);
                        self.spawn_fetch_url(link.url.clone(), true);
                    }
                }
                KeyCode::Char('c') | KeyCode::Char('y') => {
                    if let Some(link) = links.get(selected) {
                        match copy_to_clipboard(&link.url) {
                            Ok(_) => {
                                self.status_message = format!("Copied URL: {}", link.url);
                            }
                            Err(err) => {
                                self.status_message = format!("Clipboard error: {err}");
                            }
                        }
                    }
                }
                _ => {
                    self.modal = ActiveModal::References { links, selected };
                }
            },
            ActiveModal::DirBrowser {
                repo,
                repo_root,
                current_dir,
                entries,
                mut selected,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {}
                KeyCode::Down | KeyCode::Char('j') => {
                    if !entries.is_empty() {
                        selected = (selected + 1) % entries.len();
                    }
                    self.modal = ActiveModal::DirBrowser {
                        repo,
                        repo_root,
                        current_dir,
                        entries,
                        selected,
                    };
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if !entries.is_empty() {
                        selected = (selected + entries.len() - 1) % entries.len();
                    }
                    self.modal = ActiveModal::DirBrowser {
                        repo,
                        repo_root,
                        current_dir,
                        entries,
                        selected,
                    };
                }
                KeyCode::Char('g') | KeyCode::Home => {
                    self.modal = ActiveModal::DirBrowser {
                        repo,
                        repo_root,
                        current_dir,
                        entries,
                        selected: 0,
                    };
                }
                KeyCode::Char('G') | KeyCode::End => {
                    let last = entries.len().saturating_sub(1);
                    self.modal = ActiveModal::DirBrowser {
                        repo,
                        repo_root,
                        current_dir,
                        entries,
                        selected: last,
                    };
                }
                KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h') => {
                    if current_dir != repo_root {
                        if let Some(parent) = current_dir.parent() {
                            if parent.starts_with(&repo_root) {
                                let new_dir = parent.to_path_buf();
                                let new_entries = read_dir_entries(&new_dir, &repo_root);
                                self.modal = ActiveModal::DirBrowser {
                                    repo,
                                    repo_root,
                                    current_dir: new_dir,
                                    entries: new_entries,
                                    selected: 0,
                                };
                                return;
                            }
                        }
                    }
                    self.modal = ActiveModal::DirBrowser {
                        repo,
                        repo_root,
                        current_dir,
                        entries,
                        selected,
                    };
                }
                KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                    if let Some(entry) = entries.get(selected).cloned() {
                        self.open_dir_browser_entry(repo, repo_root, entry);
                    }
                }
                _ => {
                    self.modal = ActiveModal::DirBrowser {
                        repo,
                        repo_root,
                        current_dir,
                        entries,
                        selected,
                    };
                }
            },
            ActiveModal::Outline {
                headings,
                mut selected,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {}
                KeyCode::Down | KeyCode::Char('j') => {
                    if !headings.is_empty() {
                        selected = (selected + 1) % headings.len();
                    }
                    self.modal = ActiveModal::Outline { headings, selected };
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if !headings.is_empty() {
                        selected = (selected + headings.len() - 1) % headings.len();
                    }
                    self.modal = ActiveModal::Outline { headings, selected };
                }
                KeyCode::Enter => {
                    if let Some(h) = headings.get(selected) {
                        self.reader_scroll = h.line.min(u16::MAX as usize) as u16;
                        self.focus = FocusPane::Reader;
                    }
                }
                _ => {
                    self.modal = ActiveModal::Outline { headings, selected };
                }
            },
            ActiveModal::Bookmarks {
                mut items,
                mut selected,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {}
                KeyCode::Down | KeyCode::Char('j') => {
                    if !items.is_empty() {
                        selected = (selected + 1) % items.len();
                    }
                    self.modal = ActiveModal::Bookmarks { items, selected };
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if !items.is_empty() {
                        selected = (selected + items.len() - 1) % items.len();
                    }
                    self.modal = ActiveModal::Bookmarks { items, selected };
                }
                KeyCode::Enter => {
                    if let Some(hit) = items.get(selected) {
                        let doc_id = hit.id;
                        self.screen = ScreenMode::Workspace;
                        self.focus = FocusPane::Reader;
                        self.spawn_load_document(doc_id);
                    }
                }
                KeyCode::Char('d') => {
                    if let Some(hit) = items.get(selected) {
                        let doc_id = hit.id;
                        if let Ok(conn) = open_db(&self.paths.db_path) {
                            let _ = toggle_bookmark(&conn, doc_id);
                        }
                        self.bookmarked_ids.remove(&doc_id);
                        if self.active_doc.as_ref().is_some_and(|d| d.id == doc_id) {
                            self.active_doc_bookmarked = false;
                        }
                        items.remove(selected);
                        if selected >= items.len() && !items.is_empty() {
                            selected = items.len() - 1;
                        }
                    }
                    self.modal = ActiveModal::Bookmarks { items, selected };
                }
                _ => {
                    self.modal = ActiveModal::Bookmarks { items, selected };
                }
            },
            ActiveModal::ImageViewer {
                images,
                mut selected,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {}
                KeyCode::Right | KeyCode::Down | KeyCode::Char('j') | KeyCode::Char('n') => {
                    if !images.is_empty() {
                        selected = (selected + 1) % images.len();
                    }
                    self.open_image_viewer(selected);
                }
                KeyCode::Left | KeyCode::Up | KeyCode::Char('k') | KeyCode::Char('p') => {
                    if !images.is_empty() {
                        selected = (selected + images.len() - 1) % images.len();
                    }
                    self.open_image_viewer(selected);
                }
                KeyCode::Char('o') | KeyCode::Enter => {
                    if let Some(img) = images.get(selected) {
                        let ctx = self.active_image_context();
                        match open_image_externally(&img.src, &ctx) {
                            Ok(opened) => {
                                self.status_message = format!("Opened image: {opened}");
                            }
                            Err(err) => {
                                self.status_message = format!("Open image error: {err}");
                            }
                        }
                    }
                    self.modal = ActiveModal::ImageViewer { images, selected };
                }
                _ => {
                    self.modal = ActiveModal::ImageViewer { images, selected };
                }
            },
            ActiveModal::ContextMenu {
                x,
                y,
                items,
                mut selected,
            } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {}
                KeyCode::Down | KeyCode::Char('j') => {
                    if !items.is_empty() {
                        selected = (selected + 1) % items.len();
                    }
                    self.modal = ActiveModal::ContextMenu {
                        x,
                        y,
                        items,
                        selected,
                    };
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    if !items.is_empty() {
                        selected = (selected + items.len() - 1) % items.len();
                    }
                    self.modal = ActiveModal::ContextMenu {
                        x,
                        y,
                        items,
                        selected,
                    };
                }
                KeyCode::Enter => {
                    if let Some(item) = items.get(selected) {
                        let action = item.action.clone();
                        self.execute_context_action(action);
                    }
                }
                _ => {}
            },
            ActiveModal::Help => match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') | KeyCode::Char('?') => {}
                _ => {
                    self.modal = ActiveModal::Help;
                }
            },
        }
    }

    fn move_result_selection(&mut self, delta: isize) {
        let has_separate_live = self.regions.borrow().web_live.height > 0;
        let total = if has_separate_live {
            self.results.len()
        } else {
            self.results.len() + self.live_results.len()
        };
        if total == 0 {
            if has_separate_live && !self.live_results.is_empty() {
                self.focus = FocusPane::WebLive;
            }
            return;
        }
        // Moving down past the last local match naturally flows into the Web Live pane below
        if has_separate_live
            && delta > 0
            && self.selected_result + 1 >= total
            && !self.live_results.is_empty()
        {
            self.focus = FocusPane::WebLive;
            self.selected_live = 0;
            return;
        }
        let next = (self.selected_result as isize + delta).clamp(0, total as isize - 1) as usize;
        if next != self.selected_result {
            self.selected_result = next;
            if let Some(hit) = self.results.get(next) {
                self.spawn_load_document(hit.id);
            }
        }
    }

    fn select_result_index(&mut self, idx: usize) {
        let total = self.results.len() + self.live_results.len();
        if idx >= total {
            return;
        }
        self.selected_result = idx;
        if let Some(hit) = self.results.get(idx) {
            self.spawn_load_document(hit.id);
        } else {
            let live_idx = idx - self.results.len();
            if let Some(live) = self.live_results.get(live_idx).cloned() {
                self.status_message = format!("Fetching & indexing {}...", live.title);
                self.spawn_fetch_url(live.url, true);
            }
        }
    }

    fn open_code_extractor(&mut self) {
        let blocks = self
            .active_doc
            .as_ref()
            .map(|d| extract_code_blocks(&d.normalized))
            .unwrap_or_default();
        self.modal = ActiveModal::CodeExtractor {
            blocks,
            selected: 0,
            apply_vars: true,
        };
    }

    fn open_runtime_vars(&mut self) {
        let entries = self
            .vars
            .vars
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        self.modal = ActiveModal::RuntimeVars {
            entries,
            selected: 0,
            editing: None,
        };
    }

    fn spawn_load_stats(&self) {
        let db_path = self.paths.db_path.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let res = tokio::task::spawn_blocking(move || -> Result<(usize, Vec<(String, usize)>)> {
                let conn = open_db(&db_path)?;
                let total = count_documents(&conn)?;
                let cats = list_categories(&conn)?;
                Ok((total, cats))
            })
            .await;

            if let Ok(Ok((total_docs, categories))) = res {
                let _ = tx
                    .send(AppMessage::StatsLoaded {
                        total_docs,
                        categories,
                    })
                    .await;
            }
        });
    }

    fn spawn_search(&mut self) {
        self.search_seq = self.search_seq.wrapping_add(1);
        let seq = self.search_seq;
        let query = self.query.clone();
        let category = self.active_category.clone();
        let db_path = self.paths.db_path.clone();
        let tx = self.tx.clone();

        tokio::spawn(async move {
            let res = tokio::task::spawn_blocking(move || -> Result<Vec<SearchHit>> {
                let conn = open_db(&db_path)?;
                search_documents(&conn, &query, category.as_deref(), 300)
            })
            .await;

            if let Ok(Ok(hits)) = res {
                let _ = tx.send(AppMessage::SearchCompleted { seq, hits }).await;
            }
        });
    }

    fn spawn_load_document(&self, id: i64) {
        let db_path = self.paths.db_path.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let res = tokio::task::spawn_blocking(move || -> Result<Option<Document>> {
                let conn = open_db(&db_path)?;
                get_document_by_id(&conn, id)
            })
            .await;

            if let Ok(Ok(Some(doc))) = res {
                let _ = tx.send(AppMessage::DocumentLoaded(doc)).await;
            }
        });
    }

    fn spawn_live_search(&self, query: String) {
        let client = self.http_client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let outcome = live_web_search(&client, &query, 40)
                .await
                .map_err(|e| e.to_string());
            let _ = tx.send(AppMessage::LiveSearchCompleted(outcome)).await;
        });
    }

    fn spawn_inline_live_search(&mut self, query: String) {
        self.live_seq = self.live_seq.wrapping_add(1);
        let seq = self.live_seq;
        self.live_searching = true;
        let client = self.http_client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = live_web_search(&client, &query, 30)
                .await
                .map_err(|e| e.to_string());
            let _ = tx
                .send(AppMessage::InlineLiveSearchCompleted { seq, result })
                .await;
        });
    }

    /// Run Git repo sync + incremental FTS5 reindex quietly in the background on TUI startup.
    fn spawn_silent_background_sync(&self) {
        let paths = Arc::new(self.paths.clone());
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let manifest = match paths.load_repos() {
                Ok(m) => m,
                Err(_) => {
                    let _ = tx
                        .send(AppMessage::SilentSyncFinished("Ready".to_string()))
                        .await;
                    return;
                }
            };

            let (ev_tx, mut ev_rx) = mpsc::channel::<SyncEvent>(64);
            let fwd_tx = tx.clone();
            let total_repos = manifest.repos.len();
            let forwarder = tokio::spawn(async move {
                let mut done_count = 0usize;
                while let Some(ev) = ev_rx.recv().await {
                    let msg = match ev {
                        SyncEvent::Started { label, .. } => label,
                        SyncEvent::Progress { item, message } => format!("{item}: {message}"),
                        SyncEvent::ItemDone { item, .. } => {
                            done_count += 1;
                            format!("Synced {done_count}/{total_repos} ({item})")
                        }
                        SyncEvent::ItemFailed { item, .. } => {
                            done_count += 1;
                            format!("Checked {done_count}/{total_repos} ({item} skipped)")
                        }
                        SyncEvent::IndexStats(stats) => {
                            format!("Indexed {} docs", stats.scanned)
                        }
                    };
                    let _ = fwd_tx.send(AppMessage::SilentSyncProgress(msg)).await;
                }
            });

            let summary = sync_repos(&paths, &manifest.repos, false, Some(ev_tx.clone())).await;
            let paths_for_idx = Arc::clone(&paths);
            let repos_for_idx = manifest.repos.clone();
            let local_for_idx = manifest.local.clone();
            let idx_res = tokio::task::spawn_blocking(move || {
                reindex_all(&paths_for_idx, &repos_for_idx, &local_for_idx)
            })
            .await;

            if let Ok(Ok(stats)) = idx_res {
                let _ = ev_tx.send(SyncEvent::IndexStats(stats)).await;
            }
            drop(ev_tx);
            let _ = forwarder.await;

            let done_msg = match summary {
                Ok(s) if s.updated.is_empty() && s.failed.is_empty() => {
                    paths.record_sync_now();
                    format!("All {} sources up to date", s.up_to_date.len())
                }
                Ok(s) => {
                    if s.failed.is_empty() {
                        paths.record_sync_now();
                    }
                    format!(
                        "Synced: {} updated, {} up to date",
                        s.updated.len(),
                        s.up_to_date.len()
                    )
                }
                Err(_) => "Offline mode ready".to_string(),
            };
            let _ = tx.send(AppMessage::SilentSyncFinished(done_msg)).await;
        });
    }

    fn spawn_fetch_url(&self, url: String, auto_save: bool) {
        let client = self.http_client.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = fetch_url(&client, &url).await.map_err(|e| e.to_string());
            let _ = tx
                .send(AppMessage::UrlFetched { result, auto_save })
                .await;
        });
    }

    fn spawn_save_page(&self, page: FetchedPage, source_name: String, category: String) {
        let paths = self.paths.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let title = page.title.clone();
            let res = tokio::task::spawn_blocking(move || -> Result<(String, i64)> {
                let saved_path = save_fetched_page(&paths, &page, &source_name, &category)?;
                let conn = open_db(&paths.db_path)?;
                let id: i64 = conn.query_row(
                    "SELECT id FROM documents WHERE filepath = ?1",
                    [saved_path.to_string_lossy().as_ref()],
                    |r| r.get(0),
                )?;
                Ok((title, id))
            })
            .await;

            let msg = match res {
                Ok(Ok(val)) => Ok(val),
                Ok(Err(err)) => Err(err.to_string()),
                Err(join_err) => Err(join_err.to_string()),
            };
            let _ = tx.send(AppMessage::PageSaved(msg)).await;
        });
    }

    fn spawn_git_sync_and_index(&mut self) {
        if self.offline_mode {
            self.status_message = "Sync disabled in --offline mode".to_string();
            return;
        }
        if self.bg_sync_running {
            self.status_message = "Background sync already in progress...".to_string();
            return;
        }
        self.bg_sync_running = true;
        self.modal = ActiveModal::SyncStatus {
            title: "Git Repository Sync & FTS5 Index".to_string(),
            running: true,
            logs: vec!["[START] Loading repos.toml...".to_string()],
        };

        let paths = Arc::new(self.paths.clone());
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let manifest = match paths.load_repos() {
                Ok(m) => m,
                Err(err) => {
                    let _ = tx
                        .send(AppMessage::BackgroundFinished(format!(
                            "Failed to read repos.toml: {err}"
                        )))
                        .await;
                    return;
                }
            };

            let (ev_tx, mut ev_rx) = mpsc::channel::<SyncEvent>(64);
            let fwd_tx = tx.clone();
            let forwarder = tokio::spawn(async move {
                while let Some(ev) = ev_rx.recv().await {
                    let _ = fwd_tx.send(AppMessage::SyncProgress(ev)).await;
                }
            });

            let summary = sync_repos(&paths, &manifest.repos, false, Some(ev_tx.clone())).await;
            let paths_for_idx = Arc::clone(&paths);
            let repos_for_idx = manifest.repos.clone();
            let local_for_idx = manifest.local.clone();
            let idx_res = tokio::task::spawn_blocking(move || {
                reindex_all(&paths_for_idx, &repos_for_idx, &local_for_idx)
            })
            .await;

            if let Ok(Ok(stats)) = idx_res {
                let _ = ev_tx.send(SyncEvent::IndexStats(stats)).await;
            }
            drop(ev_tx);
            let _ = forwarder.await;

            let final_msg = match summary {
                Ok(s) => {
                    if s.failed.is_empty() {
                        paths.record_sync_now();
                    }
                    format!(
                        "Sync complete: {} up to date, {} updated, {} failed",
                        s.up_to_date.len(),
                        s.updated.len(),
                        s.failed.len()
                    )
                }
                Err(err) => format!("Sync error: {err}"),
            };
            let _ = tx.send(AppMessage::SilentSyncFinished(final_msg.clone())).await;
            let _ = tx.send(AppMessage::BackgroundFinished(final_msg)).await;
        });
    }

    fn spawn_feed_crawl_and_index(&mut self) {
        self.modal = ActiveModal::SyncStatus {
            title: "Sitemap & RSS Feed Crawl".to_string(),
            running: true,
            logs: vec!["[START] Loading feeds.toml...".to_string()],
        };

        let paths = Arc::new(self.paths.clone());
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let feeds = match paths.load_feeds() {
                Ok(f) => f,
                Err(err) => {
                    let _ = tx
                        .send(AppMessage::BackgroundFinished(format!(
                            "Failed to read feeds.toml: {err}"
                        )))
                        .await;
                    return;
                }
            };

            let (ev_tx, mut ev_rx) = mpsc::channel::<SyncEvent>(64);
            let fwd_tx = tx.clone();
            let forwarder = tokio::spawn(async move {
                while let Some(ev) = ev_rx.recv().await {
                    let _ = fwd_tx.send(AppMessage::SyncProgress(ev)).await;
                }
            });

            let summary = crawl_feeds(&paths, &feeds.sources, None, Some(ev_tx.clone())).await;
            drop(ev_tx);
            let _ = forwarder.await;

            let final_msg = match summary {
                Ok(s) => format!(
                    "Crawl complete: {} pages saved, {} errors",
                    s.pages_saved,
                    s.errors.len()
                ),
                Err(err) => format!("Crawl error: {err}"),
            };
            let _ = tx.send(AppMessage::BackgroundFinished(final_msg)).await;
        });
    }
}

fn rect_contains(rect: Rect, x: u16, y: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && x >= rect.x
        && x < rect.x.saturating_add(rect.width)
        && y >= rect.y
        && y < rect.y.saturating_add(rect.height)
}

/// List sorted directory entries (parent `..`, folders first, then Markdown, then other files)
/// inside a local repository or notes folder for the interactive Directory Browser modal.
fn read_dir_entries(dir: &std::path::Path, repo_root: &std::path::Path) -> Vec<DirEntryItem> {
    let mut out = Vec::new();
    if dir != repo_root {
        if let Some(parent) = dir.parent() {
            if parent.starts_with(repo_root) {
                out.push(DirEntryItem {
                    name: ".. (Parent folder)".to_string(),
                    path: parent.to_path_buf(),
                    is_dir: true,
                    is_parent: true,
                });
            }
        }
    }

    let mut children: Vec<DirEntryItem> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let is_dir = path.is_dir();
            children.push(DirEntryItem {
                name,
                path,
                is_dir,
                is_parent: false,
            });
        }
    }

    children.sort_by(|a, b| {
        let rank = |it: &DirEntryItem| -> u8 {
            if it.is_dir {
                0
            } else if it.name.to_ascii_lowercase().ends_with(".md") {
                1
            } else {
                2
            }
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });

    out.extend(children);
    out
}

/// Compute the parent folder URL for GitHub/GitLab/hierarchical web URLs (for Reader `⬆ Up`).
fn compute_parent_web_url(raw_url: &str) -> Option<String> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let segs: Vec<&str> = parsed
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();

    if (host == "github.com" || host == "www.github.com") && segs.len() >= 4 {
        let owner = segs[0];
        let repo = segs[1];
        if matches!(segs[2], "blob" | "tree" | "raw") {
            let branch = segs[3];
            if segs.len() <= 5 {
                return Some(format!("https://github.com/{owner}/{repo}"));
            }
            let parent_path = segs[4..segs.len() - 1].join("/");
            return Some(format!(
                "https://github.com/{owner}/{repo}/tree/{branch}/{parent_path}"
            ));
        }
        return Some(format!("https://github.com/{owner}/{repo}"));
    }

    if (host == "gitlab.com" || host == "www.gitlab.com") && segs.len() >= 5 {
        let owner = segs[0];
        let repo = segs[1];
        if segs[2] == "-" && matches!(segs[3], "blob" | "tree" | "raw") {
            let branch = segs[4];
            if segs.len() <= 6 {
                return Some(format!("https://gitlab.com/{owner}/{repo}"));
            }
            let parent_path = segs[5..segs.len() - 1].join("/");
            return Some(format!(
                "https://gitlab.com/{owner}/{repo}/-/tree/{branch}/{parent_path}"
            ));
        }
    }

    // Generic hierarchical URL (GitBook, HackTricks, docs sites): strip last path segment
    if segs.len() >= 2 {
        let parent_path = segs[..segs.len() - 1].join("/");
        return Some(format!("{}://{host}/{parent_path}/", parsed.scheme()));
    }
    None
}

/// Compute the containing GitHub/GitLab directory tree URL for a file blob (for Reader `📁 Tree`).
fn compute_web_tree_url(raw_url: &str) -> Option<String> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let segs: Vec<&str> = parsed
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();

    if host == "github.com" || host == "www.github.com" {
        if segs.len() == 2 {
            return Some(raw_url.to_string());
        }
        if segs.len() >= 4 && segs[2] == "tree" {
            return Some(raw_url.to_string());
        }
        if segs.len() >= 5 && matches!(segs[2], "blob" | "raw") {
            let owner = segs[0];
            let repo = segs[1];
            let branch = segs[3];
            if segs.len() == 5 {
                return Some(format!("https://github.com/{owner}/{repo}"));
            }
            let dir_path = segs[4..segs.len() - 1].join("/");
            return Some(format!(
                "https://github.com/{owner}/{repo}/tree/{branch}/{dir_path}"
            ));
        }
    }
    None
}

fn guess_fence_lang_from_name(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower == "dockerfile" {
        return "dockerfile";
    }
    if lower == "makefile" {
        return "makefile";
    }
    match lower.rsplit('.').next().unwrap_or("") {
        "py" => "python",
        "rs" => "rust",
        "go" => "go",
        "c" | "h" => "c",
        "cpp" | "cc" | "hpp" => "cpp",
        "js" => "javascript",
        "ts" => "typescript",
        "sh" | "bash" | "zsh" => "bash",
        "ps1" => "powershell",
        "rb" => "ruby",
        "php" => "php",
        "java" => "java",
        "sql" => "sql",
        "yml" | "yaml" => "yaml",
        "json" => "json",
        "toml" => "toml",
        "xml" | "html" => "html",
        "css" => "css",
        _ => "text",
    }
}

/// Decide whether clicking an external link in the Reader should fetch & render it inside `chtsht`
/// (e.g. GitHub repos/folders/files, HackMD, GitBook, CTFtime, security blogs, or same-host links)
/// rather than launching an external browser.
fn should_fetch_link_in_app(raw_url: &str, current_source_url: Option<&str>) -> bool {
    let Ok(parsed) = url::Url::parse(raw_url.trim()) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let path_lower = parsed.path().to_ascii_lowercase();
    for binary_ext in [
        ".zip", ".tar", ".gz", ".tgz", ".bz2", ".xz", ".7z", ".rar", ".pdf", ".pcap", ".pcapng",
        ".exe", ".msi", ".dmg", ".apk", ".ipa", ".iso", ".mp4", ".webm", ".mov", ".mp3", ".wav",
    ] {
        if path_lower.ends_with(binary_ext) {
            return false;
        }
    }
    let Some(host) = parsed.host_str().map(|h| h.to_ascii_lowercase()) else {
        return false;
    };
    if matches!(
        host.as_str(),
        "youtube.com"
            | "www.youtube.com"
            | "youtu.be"
            | "vimeo.com"
            | "discord.gg"
            | "discord.com"
            | "t.me"
    ) {
        return false;
    }
    if let Some(cur) = current_source_url.and_then(|s| url::Url::parse(s).ok()) {
        if cur
            .host_str()
            .is_some_and(|ch| ch.eq_ignore_ascii_case(&host))
        {
            return true;
        }
    }
    let known_hosts = [
        "hackerone.com",
        "reports.fortisec.co.uk",
        "github.com",
        "raw.githubusercontent.com",
        "gist.github.com",
        "gitlab.com",
        "hackmd.io",
        "gitbook.io",
        "gitbook.site",
        "ctftime.org",
        "0xdf.gitlab.io",
        "hacktricks.wiki",
        "hacktricks.xyz",
        "dev.to",
        "substack.com",
        "medium.com",
        "infosecwriteups.com",
        "thedfirreport.com",
        "specterops.io",
        "portswigger.net",
        "en.wikipedia.org",
        "reddit.com",
        "x.com",
        "twitter.com",
        "pastebin.com",
        "rentry.co",
        "rentry.org",
        "trailofbits.com",
        "synacktiv.com",
        "googleprojectzero.blogspot.com",
        "owasp.org",
        "thehacker.recipes",
        "ired.team",
    ];
    known_hosts
        .iter()
        .any(|kh| host == *kh || host.ends_with(&format!(".{kh}")))
        || host.starts_with("codimd.")
        || host.starts_with("hedgedoc.")
        || host.contains("github.io")
        || host.contains("gitlab.io")
}

/// Safely open an external `http://` or `https://` reference in the system browser.
/// Rejects non-HTTP schemes (`file://`, `javascript:`, etc.) and option-like strings (`-`).
fn open_url_in_browser(raw_url: &str) -> std::io::Result<()> {
    use std::process::{Command, Stdio};

    let trimmed = raw_url.trim();
    if trimmed.starts_with('-') || trimmed.chars().any(char::is_control) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Unsafe URL rejected",
        ));
    }
    let parsed = url::Url::parse(trimmed).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "Invalid URL syntax")
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("Blocked non-HTTP URL scheme '{}'", parsed.scheme()),
        ));
    }
    let safe_url = parsed.as_str();

    #[cfg(target_os = "macos")]
    let opener = "open";
    #[cfg(target_os = "windows")]
    let opener = "cmd";
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let opener = "xdg-open";

    let mut cmd = Command::new(opener);
    #[cfg(target_os = "windows")]
    cmd.args(["/C", "start", "", safe_url]);
    #[cfg(not(target_os = "windows"))]
    cmd.arg(safe_url);

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

/// Build exact filepath candidates and repo-relative suffix candidates for clickable relative
/// Markdown links (handles `%20`, `../`, trailing slashes, missing `.md`, and `README.md`).
fn build_relative_doc_candidates(
    doc_filepath: &str,
    repo_dir: Option<&std::path::Path>,
    raw_rel: &str,
) -> (Vec<String>, Vec<String>) {
    use std::path::{Component, Path, PathBuf};

    let decoded = raw_rel
        .replace("%20", " ")
        .replace("%28", "(")
        .replace("%29", ")")
        .replace('\\', "/");
    let clean = decoded.trim().trim_end_matches('/');
    if clean.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let normalize_abs = |base: &Path, rel: &str| -> PathBuf {
        let mut stack = PathBuf::new();
        for comp in base.join(rel).components() {
            match comp {
                Component::CurDir => {}
                Component::ParentDir => {
                    stack.pop();
                }
                other => stack.push(other.as_os_str()),
            }
        }
        stack
    };

    let mut exact = Vec::new();
    let mut push_variants = |p: PathBuf| {
        let s = p.to_string_lossy().into_owned();
        if !exact.contains(&s) {
            exact.push(s.clone());
        }
        if !s.ends_with(".md") {
            let md = format!("{s}.md");
            if !exact.contains(&md) {
                exact.push(md);
            }
            let readme = format!("{s}/README.md");
            if !exact.contains(&readme) {
                exact.push(readme);
            }
            let index_md = format!("{s}/index.md");
            if !exact.contains(&index_md) {
                exact.push(index_md);
            }
        }
    };

    if let Some(root_rel) = clean.strip_prefix('/') {
        if let Some(rd) = repo_dir {
            push_variants(normalize_abs(rd, root_rel));
            for prefix in ["src", "docs", "docs/src"] {
                push_variants(normalize_abs(&rd.join(prefix), root_rel));
            }
        }
    } else if let Some(parent) = Path::new(doc_filepath).parent() {
        push_variants(normalize_abs(parent, clean.trim_start_matches("./")));
    }

    let suffix_clean = clean
        .trim_start_matches("./")
        .trim_start_matches("../")
        .trim_start_matches('/')
        .to_string();
    let mut suffixes = Vec::new();
    if !suffix_clean.is_empty() {
        suffixes.push(suffix_clean.clone());
        if !suffix_clean.ends_with(".md") {
            suffixes.push(format!("{suffix_clean}.md"));
            suffixes.push(format!("{suffix_clean}/README.md"));
        }
    }

    (exact, suffixes)
}

/// Produce a collision-free cache key for an image reference within a document context.
fn canonical_image_key(src: &str, ctx: &ImageContext) -> String {
    match resolve_image_source(src, ctx) {
        ResolvedImageSource::RemoteUrls(urls) if !urls.is_empty() => urls[0].clone(),
        ResolvedImageSource::LocalFile(path) => path.to_string_lossy().into_owned(),
        _ => format!("{}::{}", ctx.doc_filepath.as_deref().unwrap_or(""), src),
    }
}

/// Safely open a resolved remote image URL or existing local image file in the system viewer.
fn open_image_externally(src: &str, ctx: &ImageContext) -> std::io::Result<String> {
    use std::process::{Command, Stdio};

    match resolve_image_source(src, ctx) {
        ResolvedImageSource::RemoteUrls(urls) => {
            let Some(url) = urls.first() else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "No image URL to open",
                ));
            };
            open_url_in_browser(url)?;
            Ok(url.clone())
        }
        ResolvedImageSource::LocalFile(path) => {
            if !path.exists() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("Image not found on disk: {}", path.display()),
                ));
            }
            let path_str = path.to_string_lossy().to_string();
            if path_str.starts_with('-') || path_str.chars().any(char::is_control) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Unsafe local image path rejected",
                ));
            }

            #[cfg(target_os = "macos")]
            let opener = "open";
            #[cfg(target_os = "windows")]
            let opener = "cmd";
            #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
            let opener = "xdg-open";

            let mut cmd = Command::new(opener);
            #[cfg(target_os = "windows")]
            cmd.args(["/C", "start", "", &path_str]);
            #[cfg(not(target_os = "windows"))]
            cmd.arg(&path_str);

            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            Ok(path_str)
        }
        ResolvedImageSource::Unsupported(reason) => {
            if src.starts_with("http://") || src.starts_with("https://") {
                open_url_in_browser(src)?;
                Ok(src.to_string())
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    reason,
                ))
            }
        }
    }
}
