use image::imageops::FilterType;
use image::DynamicImage;
use ratatui::layout::Rect;
use ratatui::Frame;
use ratatui_image::picker::{Picker, ProtocolType};
use ratatui_image::protocol::Protocol;
use ratatui_image::{Image, Resize};
use reqwest::Client;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

/// Maximum image payload size to fetch/decode (10 MiB) to keep the TUI fast and memory-safe.
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// Maximum decoded dimension kept in RAM (1400px is sharper than any terminal pane and saves 4x RAM/CPU).
const MAX_CACHED_IMAGE_DIM: u32 = 1400;
/// Maximum number of decoded images kept hot in RAM at once.
const MAX_RAM_IMAGES: usize = 32;
/// Bounded concurrency for simultaneous image network downloads & decodes.
pub const MAX_CONCURRENT_IMAGE_JOBS: usize = 6;

/// Document-level context used to resolve relative local, GitHub/GitLab raw, and web image URLs.
#[derive(Debug, Clone, Default)]
pub struct ImageContext {
    pub doc_filepath: Option<String>,
    pub repo_dir: Option<PathBuf>,
    pub repo_url: Option<String>,
    pub repo_head_sha: Option<String>,
    pub page_source_url: Option<String>,
}

/// How an image reference inside a Markdown document resolves to bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedImageSource {
    LocalFile(PathBuf),
    RemoteUrls(Vec<String>),
    Unsupported(String),
}

/// Fully decoded & pre-encoded image produced on a background worker thread (zero UI-thread work).
pub struct PreparedImage {
    pub raw: Arc<DynamicImage>,
    pub dimensions: (u32, u32),
    pub inline_size: (u16, u16),
    pub inline_proto: Option<Protocol>,
}

impl std::fmt::Debug for PreparedImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedImage")
            .field("dimensions", &self.dimensions)
            .field("inline_size", &self.inline_size)
            .field("has_inline_proto", &self.inline_proto.is_some())
            .finish()
    }
}

/// Kind of off-thread protocol re-encode requested during `draw()`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EncodeKind {
    Inline {
        width: u16,
        height: u16,
    },
    Clip {
        width: u16,
        height: u16,
        clip_top: usize,
        total_rows: usize,
        clip_bottom: usize,
    },
    Modal {
        width: u16,
        height: u16,
    },
}

/// A queued non-blocking encode job drained right after `terminal.draw()`.
#[derive(Debug, Clone)]
pub struct PendingEncodeJob {
    pub key: String,
    pub kind: EncodeKind,
    pub raw: Arc<DynamicImage>,
}

/// Result delivered back from a background encode job.
pub struct EncodedProtocolResult {
    pub key: String,
    pub kind: EncodeKind,
    pub protocol: Protocol,
}

impl std::fmt::Debug for EncodedProtocolResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EncodedProtocolResult")
            .field("key", &self.key)
            .field("kind", &self.kind)
            .finish()
    }
}

struct ClipCache {
    key: (u16, u16, usize, usize),
    protocol: Protocol,
}

struct ModalCache {
    img_key: String,
    size: (u16, u16),
    protocol: Protocol,
}

enum ImageEntry {
    Loading,
    Ready {
        raw: Arc<DynamicImage>,
        dimensions: (u32, u32),
        inline_size: (u16, u16),
        inline_proto: Option<Box<Protocol>>,
        clipped: Option<Box<ClipCache>>,
    },
    Failed(String),
}

/// Manages terminal graphics protocol detection, non-blocking image cache, and stateless rendering.
pub struct ImageManager {
    picker: Picker,
    pub inline_enabled: bool,
    entries: HashMap<String, ImageEntry>,
    insertion_order: Vec<String>,
    modal_cache: Option<Box<ModalCache>>,
    pending_jobs: Vec<PendingEncodeJob>,
    inflight_encodes: HashSet<(String, EncodeKind)>,
}

impl ImageManager {
    /// Detect terminal graphics capabilities (Kitty, Sixel, iTerm2, or Halfblocks fallback).
    /// Must be called after entering alternate screen and before reading terminal events.
    pub fn detect() -> Self {
        let picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::from_fontsize((8, 16)));
        Self {
            picker,
            inline_enabled: true,
            entries: HashMap::new(),
            insertion_order: Vec::new(),
            modal_cache: None,
            pending_jobs: Vec::new(),
            inflight_encodes: HashSet::new(),
        }
    }

    pub fn picker_clone(&self) -> Picker {
        self.picker.clone()
    }

    pub fn protocol_label(&self) -> &'static str {
        match self.picker.protocol_type() {
            ProtocolType::Kitty => "Kitty",
            ProtocolType::Sixel => "Sixel",
            ProtocolType::Iterm2 => "iTerm2",
            ProtocolType::Halfblocks => "Halfblocks",
        }
    }

    pub fn is_high_res(&self) -> bool {
        !matches!(self.picker.protocol_type(), ProtocolType::Halfblocks)
    }

    /// Returns true if this image key has never been requested yet and marks it as `Loading`.
    pub fn mark_loading_if_new(&mut self, key: &str) -> bool {
        if self.entries.contains_key(key) {
            return false;
        }
        self.evict_if_needed();
        self.entries.insert(key.to_string(), ImageEntry::Loading);
        self.insertion_order.push(key.to_string());
        true
    }

    /// Remove a `Loading` placeholder if a stale generation cancelled its fetch before completion,
    /// so returning to the document later will fetch it cleanly.
    pub fn clear_if_loading(&mut self, key: &str) {
        if matches!(self.entries.get(key), Some(ImageEntry::Loading)) {
            self.entries.remove(key);
            self.insertion_order.retain(|k| k != key);
        }
    }

    /// Store a decoded + pre-encoded image (or error) returned from the background worker.
    pub fn insert_result(
        &mut self,
        key: String,
        result: std::result::Result<PreparedImage, String>,
    ) {
        self.evict_if_needed();
        match result {
            Ok(prep) => {
                self.entries.insert(
                    key.clone(),
                    ImageEntry::Ready {
                        raw: prep.raw,
                        dimensions: prep.dimensions,
                        inline_size: prep.inline_size,
                        inline_proto: prep.inline_proto.map(Box::new),
                        clipped: None,
                    },
                );
            }
            Err(err) => {
                self.entries.insert(key.clone(), ImageEntry::Failed(err));
            }
        }
        if !self.insertion_order.iter().any(|k| k == &key) {
            self.insertion_order.push(key);
        }
    }

    /// Apply a finished off-thread resize/crop/modal encode result.
    pub fn insert_encoded(&mut self, encoded: EncodedProtocolResult) {
        self.inflight_encodes
            .remove(&(encoded.key.clone(), encoded.kind.clone()));
        match encoded.kind {
            EncodeKind::Inline { width, height } => {
                if let Some(ImageEntry::Ready {
                    inline_size,
                    inline_proto,
                    ..
                }) = self.entries.get_mut(&encoded.key)
                {
                    *inline_size = (width, height);
                    *inline_proto = Some(Box::new(encoded.protocol));
                }
            }
            EncodeKind::Clip {
                width,
                height,
                clip_top,
                clip_bottom,
                ..
            } => {
                if let Some(ImageEntry::Ready { clipped, .. }) = self.entries.get_mut(&encoded.key)
                {
                    *clipped = Some(Box::new(ClipCache {
                        key: (width, height, clip_top, clip_bottom),
                        protocol: encoded.protocol,
                    }));
                }
            }
            EncodeKind::Modal { width, height } => {
                self.modal_cache = Some(Box::new(ModalCache {
                    img_key: encoded.key,
                    size: (width, height),
                    protocol: encoded.protocol,
                }));
            }
        }
    }

    /// Drain all non-blocking encode jobs queued during the latest `draw()` frame.
    pub fn drain_pending_encodes(&mut self) -> Vec<PendingEncodeJob> {
        std::mem::take(&mut self.pending_jobs)
    }

    /// Return a short status string for displaying on the image frame header/caption.
    pub fn status_text(&self, key: &str) -> String {
        match self.entries.get(key) {
            None | Some(ImageEntry::Loading) => "loading...".to_string(),
            Some(ImageEntry::Ready {
                dimensions: (w, h), ..
            }) => {
                format!("{w}x{h} · {}", self.protocol_label())
            }
            Some(ImageEntry::Failed(err)) => err.clone(),
        }
    }

    /// Render an inline image into `area` with **zero blocking and zero scroll flicker**.
    /// Native pixel protocols (Kitty/Sixel/iTerm2) only blit when the image slot is fully inside
    /// the viewport so scrolling never churns image IDs or flashes dimmed/blank frames.
    pub fn render_inline(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        key: &str,
        clip_top_rows: usize,
        total_rows: usize,
        clip_bottom_rows: usize,
    ) -> bool {
        if !self.inline_enabled || area.width < 4 || area.height < 2 || total_rows == 0 {
            return false;
        }

        let Some(ImageEntry::Ready {
            raw,
            inline_size,
            inline_proto,
            clipped,
            ..
        }) = self.entries.get(key)
        else {
            return false;
        };

        if clip_top_rows == 0 && clip_bottom_rows == 0 {
            let mut drawn = false;
            if let Some(proto) = inline_proto.as_deref() {
                let p_rect = proto.area();
                if p_rect.width <= area.width && p_rect.height <= area.height {
                    frame.render_widget(Image::new(proto), area);
                    drawn = true;
                }
            }
            // Only re-encode when the pane width actually changed (e.g. resize / Zen toggle)
            if inline_size.0.abs_diff(area.width) >= 4 || inline_size.1 != area.height || !drawn {
                let raw_clone = Arc::clone(raw);
                self.queue_encode(
                    key,
                    EncodeKind::Inline {
                        width: area.width,
                        height: area.height,
                    },
                    raw_clone,
                );
            }
            return drawn;
        }

        // For pixel protocols (Kitty/Sixel/iTerm2), avoid re-transmitting new cropped image IDs
        // on every scroll row (which causes dimming/flashing). Return false so the caller renders
        // a steady, flicker-free framed placeholder until the image scrolls cleanly into view.
        if self.is_high_res() {
            return false;
        }

        // For pure Unicode Halfblocks (ordinary text cells), cropped rendering is flicker-free.
        let visible_rows = total_rows
            .saturating_sub(clip_top_rows)
            .saturating_sub(clip_bottom_rows);
        if visible_rows == 0 {
            return false;
        }

        let cache_key = (area.width, area.height, clip_top_rows, clip_bottom_rows);
        if let Some(cache) = clipped.as_deref() {
            if cache.key == cache_key {
                frame.render_widget(Image::new(&cache.protocol), area);
                return true;
            }
        }

        let raw_clone = Arc::clone(raw);
        self.queue_encode(
            key,
            EncodeKind::Clip {
                width: area.width,
                height: area.height,
                clip_top: clip_top_rows,
                total_rows,
                clip_bottom: clip_bottom_rows,
            },
            raw_clone,
        );
        false
    }

    /// Render the selected image inside the Image Lightbox modal without blocking the UI thread.
    pub fn render_modal(&mut self, frame: &mut Frame, area: Rect, key: &str) -> bool {
        if area.width < 4 || area.height < 2 {
            return false;
        }

        if let Some(cache) = self.modal_cache.as_deref() {
            if cache.img_key == key && cache.size == (area.width, area.height) {
                frame.render_widget(Image::new(&cache.protocol), area);
                return true;
            }
        }

        let Some(ImageEntry::Ready {
            raw, inline_proto, ..
        }) = self.entries.get(key)
        else {
            return false;
        };

        // Immediately draw the pre-encoded inline preview while the full-HD modal image encodes (~8ms)
        let mut drawn_fallback = false;
        if let Some(proto) = inline_proto.as_deref() {
            let p_rect = proto.area();
            if p_rect.width <= area.width && p_rect.height <= area.height {
                frame.render_widget(Image::new(proto), area);
                drawn_fallback = true;
            }
        }

        let raw_clone = Arc::clone(raw);
        self.queue_encode(
            key,
            EncodeKind::Modal {
                width: area.width,
                height: area.height,
            },
            raw_clone,
        );

        drawn_fallback
    }

    fn queue_encode(&mut self, key: &str, kind: EncodeKind, raw: Arc<DynamicImage>) {
        let dedup = (key.to_string(), kind.clone());
        if self.inflight_encodes.contains(&dedup) {
            return;
        }
        // Coalesce multiple clip jobs for the same image in a single frame
        if matches!(kind, EncodeKind::Clip { .. }) {
            self.pending_jobs
                .retain(|j| !(j.key == key && matches!(j.kind, EncodeKind::Clip { .. })));
        }
        self.inflight_encodes.insert(dedup);
        self.pending_jobs.push(PendingEncodeJob {
            key: key.to_string(),
            kind,
            raw,
        });
    }

    fn evict_if_needed(&mut self) {
        while self.entries.len() >= MAX_RAM_IMAGES {
            if let Some(oldest) = self.insertion_order.first().cloned() {
                self.insertion_order.remove(0);
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
    }
}

/// Extract upstream web URL embedded in crawled/fetched Markdown (`> Source: https://...`).
pub fn extract_source_url_from_markdown(markdown: &str) -> Option<String> {
    for line in markdown.lines().take(24) {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("> Source:")
            .or_else(|| trimmed.strip_prefix("Source:"))
        {
            let url = rest.trim().trim_matches(|c| c == '<' || c == '>');
            if url.starts_with("http://") || url.starts_with("https://") {
                return Some(url.to_string());
            }
        }
        if let Some(rest) = trimmed.strip_prefix("source_url:") {
            let url = rest.trim().trim_matches(|c| c == '"' || c == '\'');
            if url.starts_with("http://") || url.starts_with("https://") {
                return Some(url.to_string());
            }
        }
    }
    None
}

/// Resolve a Markdown/HTML image `src` using local paths, GitHub/GitLab raw repo sources,
/// and web page `Source:` URLs so blobless clones and crawled pages load images cleanly.
pub fn resolve_image_source(src: &str, ctx: &ImageContext) -> ResolvedImageSource {
    let trimmed = src.trim();
    if trimmed.is_empty() {
        return ResolvedImageSource::Unsupported("empty image URL".to_string());
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("data:") {
        return ResolvedImageSource::Unsupported("inline data URI".to_string());
    }
    let path_part = lower.split(['?', '#']).next().unwrap_or(&lower);
    if path_part.ends_with(".svg") || path_part.ends_with(".svgz") {
        return ResolvedImageSource::Unsupported("SVG vector (press o to open)".to_string());
    }

    // 1. Direct remote URL (with automatic GitHub/GitLab `/blob/` -> raw rewrite)
    if lower.starts_with("https://") || lower.starts_with("http://") {
        return ResolvedImageSource::RemoteUrls(vec![rewrite_git_blob_to_raw(trimmed)]);
    }
    if let Some(rest) = trimmed.strip_prefix("//") {
        return ResolvedImageSource::RemoteUrls(vec![rewrite_git_blob_to_raw(&format!(
            "https://{rest}"
        ))]);
    }

    // 2. Relative URL on a web preview or crawled/fetched page (`> Source: https://...`)
    if let Some(base_str) = ctx.page_source_url.as_deref().or_else(|| {
        ctx.doc_filepath
            .as_deref()
            .filter(|fp| fp.starts_with("http://") || fp.starts_with("https://"))
    }) {
        if let Ok(base) = url::Url::parse(base_str) {
            if let Ok(joined) = base.join(trimmed) {
                return ResolvedImageSource::RemoteUrls(vec![rewrite_git_blob_to_raw(
                    joined.as_str(),
                )]);
            }
        }
    }

    // 3. Local filesystem paths (existing files take instant priority — 0ms!)
    if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            let p = home.join(rest);
            if p.exists() {
                return ResolvedImageSource::LocalFile(p);
            }
        }
    }
    let direct = PathBuf::from(trimmed);
    if direct.is_absolute() && direct.exists() {
        return ResolvedImageSource::LocalFile(direct);
    }

    if let Some(doc_fp) = ctx.doc_filepath.as_deref() {
        let doc_path = Path::new(doc_fp);
        if let Some(parent) = doc_path.parent() {
            let candidate = parent.join(trimmed.trim_start_matches("./"));
            if candidate.exists() {
                return ResolvedImageSource::LocalFile(candidate);
            }
            if let Some(root_rel) = trimmed.strip_prefix('/') {
                if let Some(repo_dir) = ctx.repo_dir.as_deref() {
                    let at_root = repo_dir.join(root_rel);
                    if at_root.exists() {
                        return ResolvedImageSource::LocalFile(at_root);
                    }
                }
                let mut cur = Some(parent);
                while let Some(dir) = cur {
                    let try_path = dir.join(root_rel);
                    if try_path.exists() {
                        return ResolvedImageSource::LocalFile(try_path);
                    }
                    if dir.join(".git").exists() {
                        break;
                    }
                    cur = dir.parent();
                }
            }
        }
    }

    // 4. Blobless Git clone fallback: resolve relative image to upstream GitHub/GitLab raw URL!
    if let Some(urls) = resolve_git_repo_raw_urls(trimmed, ctx) {
        if !urls.is_empty() {
            return ResolvedImageSource::RemoteUrls(urls);
        }
    }

    // 5. Final local fallback for non-repo local notes
    if let Some(doc_fp) = ctx.doc_filepath.as_deref() {
        if let Some(parent) = Path::new(doc_fp).parent() {
            return ResolvedImageSource::LocalFile(parent.join(trimmed.trim_start_matches("./")));
        }
    }

    ResolvedImageSource::Unsupported("unresolved relative image".to_string())
}

/// Rewrite `github.com/<owner>/<repo>/blob/<ref>/<path>` (and GitLab `/-/blob/`) to raw URLs
/// so we download actual image bytes instead of an HTML wrapper page.
fn rewrite_git_blob_to_raw(url_str: &str) -> String {
    if let Ok(parsed) = url::Url::parse(url_str) {
        if let Some(host) = parsed.host_str() {
            let segs: Vec<&str> = parsed
                .path_segments()
                .map(|s| s.collect())
                .unwrap_or_default();
            if host.eq_ignore_ascii_case("github.com") && segs.len() >= 5 && segs[2] == "blob" {
                let owner = segs[0];
                let repo = segs[1];
                let rest = segs[3..].join("/");
                return format!("https://raw.githubusercontent.com/{owner}/{repo}/{rest}");
            }
            if host.eq_ignore_ascii_case("gitlab.com")
                && segs.len() >= 6
                && segs[2] == "-"
                && segs[3] == "blob"
            {
                let owner = segs[0];
                let repo = segs[1];
                let rest = segs[4..].join("/");
                return format!("https://gitlab.com/{owner}/{repo}/-/raw/{rest}");
            }
        }
    }
    url_str.to_string()
}

/// Build ordered upstream raw URL candidates for an image inside a blobless Git repository.
fn resolve_git_repo_raw_urls(img_src: &str, ctx: &ImageContext) -> Option<Vec<String>> {
    let repo_url = ctx.repo_url.as_deref()?;
    let raw_base = git_raw_base_url(repo_url, ctx.repo_head_sha.as_deref())?;

    // Strip query/fragment from relative markdown paths (e.g. `img.png?raw=true`)
    let clean_src = img_src
        .split(['?', '#'])
        .next()
        .unwrap_or(img_src)
        .trim()
        .replace('\\', "/");
    if clean_src.is_empty() {
        return None;
    }

    let mut rel_candidates: Vec<String> = Vec::new();

    if let Some(stripped) = clean_src.strip_prefix('/') {
        // Root-relative Markdown path (e.g. `/assets/foo.png` or `/.gitbook/assets/foo.png`)
        if let Some(norm) = normalize_rel_path(Path::new(stripped)) {
            rel_candidates.push(norm.clone());
            // GitBook / MkDocs / Docusaurus repos often root docs under `src/`, `docs/`, or `docs/src/`
            for prefix in ["src", "docs", "docs/src"] {
                rel_candidates.push(format!("{prefix}/{norm}"));
            }
        }
    } else if let (Some(doc_fp), Some(repo_dir)) = (ctx.doc_filepath.as_deref(), ctx.repo_dir.as_deref())
    {
        if let Ok(doc_rel) = Path::new(doc_fp).strip_prefix(repo_dir) {
            let doc_parent = doc_rel.parent().unwrap_or_else(|| Path::new(""));
            if let Some(joined) = normalize_rel_path(&doc_parent.join(&clean_src)) {
                rel_candidates.push(joined);
            }
            // GitBook often writes `../.gitbook/assets/x.png` with too many/few `../`
            if let Some(gb_idx) = clean_src.find(".gitbook/assets/") {
                let tail = &clean_src[gb_idx..];
                rel_candidates.push(tail.to_string());
                rel_candidates.push(format!("src/{tail}"));
                rel_candidates.push(format!("docs/{tail}"));
            }
        }
    }

    // Deduplicate while preserving priority order
    let mut seen = HashSet::new();
    let mut urls = Vec::new();
    for rel in rel_candidates {
        if !rel.is_empty() && seen.insert(rel.clone()) {
            let encoded = encode_url_path(&rel);
            urls.push(format!("{raw_base}/{encoded}"));
        }
    }
    Some(urls)
}

/// Convert a Git clone URL (GitHub/GitLab) into its raw content base URL at `head_sha` (or `HEAD`).
fn git_raw_base_url(repo_url: &str, head_sha: Option<&str>) -> Option<String> {
    let trimmed = repo_url.trim().trim_end_matches('/').trim_end_matches(".git");
    let parsed = url::Url::parse(trimmed).ok()?;
    let host = parsed.host_str()?;
    let segs: Vec<&str> = parsed
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    if segs.len() < 2 {
        return None;
    }
    let owner = segs[0];
    let repo = segs[1];
    let git_ref = head_sha.filter(|s| !s.is_empty()).unwrap_or("HEAD");

    if host.eq_ignore_ascii_case("github.com") {
        Some(format!(
            "https://raw.githubusercontent.com/{owner}/{repo}/{git_ref}"
        ))
    } else if host.eq_ignore_ascii_case("gitlab.com") {
        Some(format!(
            "https://gitlab.com/{owner}/{repo}/-/raw/{git_ref}"
        ))
    } else {
        None
    }
}

/// Normalize a relative path lexically (resolving `.` and `..` without touching the filesystem).
fn normalize_rel_path(path: &Path) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            Component::Normal(os) => {
                let s = os.to_string_lossy();
                if !s.is_empty() {
                    parts.push(s.into_owned());
                }
            }
            Component::RootDir | Component::Prefix(_) => {}
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

/// Percent-encode path segments while keeping `/` separators and already-encoded `%XX` sequences intact.
fn encode_url_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 8);
    let bytes = path.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%'
            && i + 2 < bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
        {
            out.push('%');
            out.push(bytes[i + 1] as char);
            out.push(bytes[i + 2] as char);
            i += 3;
        } else if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
            i += 1;
        } else {
            out.push_str(&format!("%{b:02X}"));
            i += 1;
        }
    }
    out
}

/// Background worker: fetch/read image bytes, decode, downscale with fast Triangle filter, and
/// pre-encode the inline `Protocol` completely off the UI thread.
#[allow(clippy::too_many_arguments)]
pub async fn load_and_prepare_image_async(
    client: Client,
    cache_dir: PathBuf,
    source: ResolvedImageSource,
    offline_mode: bool,
    picker: Picker,
    inline_rect: Rect,
    semaphore: Arc<Semaphore>,
    doc_generation: u64,
    active_generation: Arc<AtomicU64>,
) -> std::result::Result<PreparedImage, Option<String>> {
    // Check cancellation before waiting on semaphore
    if active_generation.load(Ordering::Relaxed) != doc_generation {
        return Err(None);
    }

    let _permit = semaphore
        .acquire_owned()
        .await
        .map_err(|_| Some("image worker closed".to_string()))?;

    if active_generation.load(Ordering::Relaxed) != doc_generation {
        return Err(None);
    }

    let bytes: Vec<u8> = match source {
        ResolvedImageSource::Unsupported(reason) => return Err(Some(reason)),
        ResolvedImageSource::LocalFile(path) => {
            if !path.exists() {
                return Err(Some("image file not found".to_string()));
            }
            let meta = tokio::fs::metadata(&path)
                .await
                .map_err(|e| Some(format!("read error: {e}")))?;
            if meta.len() as usize > MAX_IMAGE_BYTES {
                return Err(Some("image exceeds 10 MiB limit".to_string()));
            }
            tokio::fs::read(&path)
                .await
                .map_err(|e| Some(format!("read error: {e}")))?
        }
        ResolvedImageSource::RemoteUrls(urls) => {
            fetch_first_valid_image(&client, &cache_dir, &urls, offline_mode)
                .await
                .map_err(Some)?
        }
    };

    if active_generation.load(Ordering::Relaxed) != doc_generation {
        return Err(None);
    }

    // Decode + fast downscale + inline protocol encode completely off the UI thread!
    tokio::task::spawn_blocking(move || {
        let mut decoded =
            image::load_from_memory(&bytes).map_err(|e| Some(format!("decode error: {e}")))?;
        let orig_dims = (decoded.width(), decoded.height());

        // Cap massive 4K screenshots to 1400px with fast Triangle filter (5-8x faster than Lanczos3)
        if decoded.width() > MAX_CACHED_IMAGE_DIM || decoded.height() > MAX_CACHED_IMAGE_DIM {
            decoded = decoded.resize(
                MAX_CACHED_IMAGE_DIM,
                MAX_CACHED_IMAGE_DIM,
                FilterType::Triangle,
            );
        }

        let inline_proto = if inline_rect.width >= 4 && inline_rect.height >= 2 {
            picker
                .new_protocol(
                    decoded.clone(),
                    inline_rect,
                    Resize::Fit(Some(FilterType::Triangle)),
                )
                .ok()
        } else {
            None
        };

        Ok(PreparedImage {
            raw: Arc::new(decoded),
            dimensions: orig_dims,
            inline_size: (inline_rect.width, inline_rect.height),
            inline_proto,
        })
    })
    .await
    .map_err(|e| Some(format!("decoder task panicked: {e}")))?
}

/// Encode an inline resize, scroll-clipped slice, or full-HD modal `Protocol` off the UI thread.
pub fn encode_protocol_blocking(picker: &Picker, job: PendingEncodeJob) -> Option<EncodedProtocolResult> {
    let proto = match job.kind {
        EncodeKind::Inline { width, height } => {
            let area = Rect::new(0, 0, width, height);
            picker
                .new_protocol(
                    (*job.raw).clone(),
                    area,
                    Resize::Fit(Some(FilterType::Triangle)),
                )
                .ok()?
        }
        EncodeKind::Modal { width, height } => {
            let area = Rect::new(0, 0, width, height);
            picker
                .new_protocol(
                    (*job.raw).clone(),
                    area,
                    Resize::Fit(Some(FilterType::Triangle)),
                )
                .ok()?
        }
        EncodeKind::Clip {
            width,
            height,
            clip_top,
            total_rows,
            clip_bottom,
        } => {
            if total_rows == 0 {
                return None;
            }
            let img_w = job.raw.width().max(1);
            let img_h = job.raw.height().max(1);
            let y0 = ((img_h as u64 * clip_top as u64) / total_rows as u64) as u32;
            let y1 = ((img_h as u64 * total_rows.saturating_sub(clip_bottom) as u64)
                / total_rows as u64)
                .max(y0 as u64 + 1)
                .min(img_h as u64) as u32;
            let crop_h = y1.saturating_sub(y0).max(1);
            let cropped = job.raw.crop_imm(0, y0, img_w, crop_h);
            let area = Rect::new(0, 0, width, height);
            picker
                .new_protocol(cropped, area, Resize::Fit(Some(FilterType::Triangle)))
                .ok()?
        }
    };

    Some(EncodedProtocolResult {
        key: job.key,
        kind: job.kind,
        protocol: proto,
    })
}

/// Check disk cache first across all candidate URLs, then fetch sequentially on cache miss.
async fn fetch_first_valid_image(
    client: &Client,
    cache_dir: &Path,
    urls: &[String],
    offline_mode: bool,
) -> std::result::Result<Vec<u8>, String> {
    if urls.is_empty() {
        return Err("no image URLs".to_string());
    }

    // 1. Instant disk cache hit across any candidate URL (0 network cost, offline-first)
    for url in urls {
        let cache_path = cache_file_for_url(cache_dir, url);
        if cache_path.exists() {
            if let Ok(bytes) = tokio::fs::read(&cache_path).await {
                if !bytes.is_empty() {
                    return Ok(bytes);
                }
            }
        }
    }

    if offline_mode {
        return Err("offline mode (not cached)".to_string());
    }

    // 2. Fetch candidates in priority order
    let mut last_err = "image fetch failed".to_string();
    for url in urls {
        let resp = match client
            .get(url)
            .timeout(Duration::from_secs(8))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last_err = format!("network error: {e}");
                continue;
            }
        };

        if !resp.status().is_success() {
            last_err = format!("HTTP {}", resp.status().as_u16());
            continue;
        }

        if let Some(ct) = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
        {
            let lower_ct = ct.to_ascii_lowercase();
            if lower_ct.contains("svg") {
                return Err("SVG vector (press o to open)".to_string());
            }
            if lower_ct.contains("text/html") {
                last_err = "URL returned HTML instead of image".to_string();
                continue;
            }
        }

        if let Some(len) = resp.content_length() {
            if len as usize > MAX_IMAGE_BYTES {
                return Err("image exceeds 10 MiB limit".to_string());
            }
        }

        let data = match resp.bytes().await {
            Ok(b) => b,
            Err(e) => {
                last_err = format!("download error: {e}");
                continue;
            }
        };
        if data.is_empty() {
            last_err = "empty image response".to_string();
            continue;
        }
        if data.len() > MAX_IMAGE_BYTES {
            return Err("image exceeds 10 MiB limit".to_string());
        }

        let vec = data.to_vec();
        // Atomic write into disk cache
        let cache_path = cache_file_for_url(cache_dir, url);
        let _ = tokio::fs::create_dir_all(cache_dir).await;
        let tmp_path = cache_path.with_extension("tmp");
        if tokio::fs::write(&tmp_path, &vec).await.is_ok() {
            let _ = tokio::fs::rename(&tmp_path, &cache_path).await;
        }
        return Ok(vec);
    }

    Err(last_err)
}

fn cache_file_for_url(cache_dir: &Path, url: &str) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(url.as_bytes());
    let hash = hex::encode(hasher.finalize());
    cache_dir.join(format!("{hash}.img"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_remote_blob_rewrites_and_web_relative_sources() {
        let empty = ImageContext::default();
        assert_eq!(
            resolve_image_source("https://example.com/img.png", &empty),
            ResolvedImageSource::RemoteUrls(vec!["https://example.com/img.png".to_string()])
        );
        assert_eq!(
            resolve_image_source(
                "https://github.com/HackTricks-wiki/hacktricks/blob/master/src/img.png",
                &empty
            ),
            ResolvedImageSource::RemoteUrls(vec![
                "https://raw.githubusercontent.com/HackTricks-wiki/hacktricks/master/src/img.png"
                    .to_string()
            ])
        );

        let web_ctx = ImageContext {
            page_source_url: Some("https://0xdf.gitlab.io/2024/01/01/htb-box.html".to_string()),
            ..ImageContext::default()
        };
        assert_eq!(
            resolve_image_source("/assets/images/shell.png", &web_ctx),
            ResolvedImageSource::RemoteUrls(vec![
                "https://0xdf.gitlab.io/assets/images/shell.png".to_string()
            ])
        );

        assert!(matches!(
            resolve_image_source("https://img.shields.io/badge/test.svg", &empty),
            ResolvedImageSource::Unsupported(_)
        ));
    }

    #[test]
    fn resolves_blobless_git_repo_relative_images_to_github_raw() {
        let ctx = ImageContext {
            doc_filepath: Some(
                "/tmp/nonexistent/repos/hacktricks/src/pentesting-web/sql-injection/README.md"
                    .to_string(),
            ),
            repo_dir: Some(PathBuf::from("/tmp/nonexistent/repos/hacktricks")),
            repo_url: Some("https://github.com/HackTricks-wiki/hacktricks.git".to_string()),
            repo_head_sha: Some("deadbeef".to_string()),
            page_source_url: None,
        };

        let resolved = resolve_image_source("../../.gitbook/assets/sqli flow.png", &ctx);
        match resolved {
            ResolvedImageSource::RemoteUrls(urls) => {
                assert_eq!(
                    urls[0],
                    "https://raw.githubusercontent.com/HackTricks-wiki/hacktricks/deadbeef/src/.gitbook/assets/sqli%20flow.png"
                );
                assert!(urls.iter().any(|u| u.ends_with("/.gitbook/assets/sqli%20flow.png")));
            }
            other => panic!("expected RemoteUrls, got {other:?}"),
        }
    }

    #[test]
    fn extracts_source_url_from_crawled_markdown() {
        let md = "# HTB Writeup\n\n> Source: https://0xdf.gitlab.io/2025/box\n\nHello!";
        assert_eq!(
            extract_source_url_from_markdown(md).as_deref(),
            Some("https://0xdf.gitlab.io/2025/box")
        );
    }
}
