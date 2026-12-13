use image::DynamicImage;
use ratatui::layout::Rect;
use ratatui::Frame;
use ratatui_image::picker::{Picker, ProtocolType};
use ratatui_image::protocol::{Protocol, StatefulProtocol};
use ratatui_image::{Image, Resize, StatefulImage};
use reqwest::Client;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Maximum image payload size to fetch/decode (10 MiB) to keep the TUI fast and memory-safe.
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// Maximum number of decoded images kept hot in RAM at once.
const MAX_RAM_IMAGES: usize = 24;

/// How an image reference inside a Markdown document resolves to bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedImageSource {
    LocalFile(PathBuf),
    RemoteUrl(String),
    Unsupported(String),
}

struct ClipCache {
    key: (u16, u16, usize, usize),
    protocol: Protocol,
}

enum ImageEntry {
    Loading,
    Ready {
        raw: Arc<DynamicImage>,
        protocol: Box<StatefulProtocol>,
        clipped: Option<Box<ClipCache>>,
        dimensions: (u32, u32),
    },
    Failed(String),
}

/// Manages terminal graphics protocol detection, async image cache, and Ratatui rendering.
pub struct ImageManager {
    picker: Picker,
    pub inline_enabled: bool,
    entries: HashMap<String, ImageEntry>,
    insertion_order: Vec<String>,
    modal_cache: Option<(String, StatefulProtocol)>,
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
        }
    }

    /// Construct a fallback halfblock manager (used in headless environments or tests).
    #[allow(dead_code)]
    pub fn fallback() -> Self {
        Self {
            picker: Picker::from_fontsize((8, 16)),
            inline_enabled: true,
            entries: HashMap::new(),
            insertion_order: Vec::new(),
            modal_cache: None,
        }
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

    /// Store a decoded image (or error) returned from the background loader task.
    pub fn insert_result(&mut self, key: String, result: std::result::Result<Arc<DynamicImage>, String>) {
        self.evict_if_needed();
        match result {
            Ok(raw) => {
                let dimensions = (raw.width(), raw.height());
                let protocol = Box::new(self.picker.new_resize_protocol((*raw).clone()));
                self.entries.insert(
                    key.clone(),
                    ImageEntry::Ready {
                        raw,
                        protocol,
                        clipped: None,
                        dimensions,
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

    /// Return a short status string for displaying on the image frame header/caption.
    pub fn status_text(&self, key: &str) -> String {
        match self.entries.get(key) {
            None | Some(ImageEntry::Loading) => "loading...".to_string(),
            Some(ImageEntry::Ready { dimensions: (w, h), .. }) => {
                format!("{w}x{h} · {}", self.protocol_label())
            }
            Some(ImageEntry::Failed(err)) => err.clone(),
        }
    }

    /// Render an inline image into `area`. When scrolled partially off the top/bottom of the
    /// viewport, crops the source proportionally so graphics never bleed over borders.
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
            protocol,
            clipped,
            ..
        }) = self.entries.get_mut(key)
        else {
            return false;
        };

        if clip_top_rows == 0 && clip_bottom_rows == 0 {
            let widget = StatefulImage::default().resize(Resize::Fit(None));
            frame.render_stateful_widget(widget, area, protocol.as_mut());
            return true;
        }

        let visible_rows = total_rows
            .saturating_sub(clip_top_rows)
            .saturating_sub(clip_bottom_rows);
        if visible_rows == 0 {
            return false;
        }

        let cache_key = (area.width, area.height, clip_top_rows, clip_bottom_rows);
        let needs_rebuild = clipped
            .as_ref()
            .map(|c| c.key != cache_key)
            .unwrap_or(true);

        if needs_rebuild {
            let img_w = raw.width().max(1);
            let img_h = raw.height().max(1);
            let y0 = ((img_h as u64 * clip_top_rows as u64) / total_rows as u64) as u32;
            let y1 = ((img_h as u64 * (total_rows - clip_bottom_rows) as u64) / total_rows as u64)
                .max(y0 as u64 + 1)
                .min(img_h as u64) as u32;
            let crop_h = y1.saturating_sub(y0).max(1);
            let cropped = raw.crop_imm(0, y0, img_w, crop_h);
            if let Ok(proto) = self.picker.new_protocol(cropped, area, Resize::Fit(None)) {
                *clipped = Some(Box::new(ClipCache {
                    key: cache_key,
                    protocol: proto,
                }));
            } else {
                return false;
            }
        }

        if let Some(cache) = clipped.as_ref() {
            let widget = Image::new(&cache.protocol);
            frame.render_widget(widget, area);
            true
        } else {
            false
        }
    }

    /// Render the selected image at full available resolution inside the Image Lightbox modal.
    pub fn render_modal(&mut self, frame: &mut Frame, area: Rect, key: &str) -> bool {
        if area.width < 4 || area.height < 2 {
            return false;
        }
        let raw_opt = match self.entries.get(key) {
            Some(ImageEntry::Ready { raw, .. }) => Some(Arc::clone(raw)),
            _ => None,
        };
        let Some(raw) = raw_opt else {
            return false;
        };

        let needs_new = self
            .modal_cache
            .as_ref()
            .map(|(cached_key, _)| cached_key != key)
            .unwrap_or(true);
        if needs_new {
            let proto = self.picker.new_resize_protocol((*raw).clone());
            self.modal_cache = Some((key.to_string(), proto));
        }

        if let Some((_, proto)) = self.modal_cache.as_mut() {
            let widget = StatefulImage::default().resize(Resize::Fit(None));
            frame.render_stateful_widget(widget, area, proto);
            true
        } else {
            false
        }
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

/// Resolve a Markdown/HTML image `src` relative to the active document filepath or URL.
pub fn resolve_image_source(src: &str, doc_filepath: Option<&str>) -> ResolvedImageSource {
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

    if lower.starts_with("https://") || lower.starts_with("http://") {
        return ResolvedImageSource::RemoteUrl(trimmed.to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("//") {
        return ResolvedImageSource::RemoteUrl(format!("https://{rest}"));
    }

    // Relative path against a fetched web URL
    if let Some(doc_fp) = doc_filepath {
        if doc_fp.starts_with("http://") || doc_fp.starts_with("https://") {
            if let Ok(base) = url::Url::parse(doc_fp) {
                if let Ok(joined) = base.join(trimmed) {
                    return ResolvedImageSource::RemoteUrl(joined.to_string());
                }
            }
        }
    }

    // Local absolute or ~ path
    if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return ResolvedImageSource::LocalFile(home.join(rest));
        }
    }
    let direct = PathBuf::from(trimmed);
    if direct.is_absolute() && direct.exists() {
        return ResolvedImageSource::LocalFile(direct);
    }

    // Relative local path resolved against the document's parent directory
    if let Some(doc_fp) = doc_filepath {
        let doc_path = Path::new(doc_fp);
        if let Some(parent) = doc_path.parent() {
            let candidate = parent.join(trimmed.trim_start_matches("./"));
            if candidate.exists() {
                return ResolvedImageSource::LocalFile(candidate);
            }
            // Fallback: strip leading `/` for repo-root-relative Markdown paths (e.g. `/assets/foo.png`)
            if let Some(root_rel) = trimmed.strip_prefix('/') {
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
            return ResolvedImageSource::LocalFile(candidate);
        }
    }

    ResolvedImageSource::Unsupported("unresolved relative image".to_string())
}

/// Load & decode an image from local disk, offline disk cache, or remote HTTP(S).
pub async fn load_image_async(
    client: Client,
    cache_dir: PathBuf,
    source: ResolvedImageSource,
    offline_mode: bool,
) -> std::result::Result<Arc<DynamicImage>, String> {
    let bytes: Vec<u8> = match source {
        ResolvedImageSource::Unsupported(reason) => return Err(reason),
        ResolvedImageSource::LocalFile(path) => {
            if !path.exists() {
                return Err("local image not found (blobless clone)".to_string());
            }
            let meta = tokio::fs::metadata(&path)
                .await
                .map_err(|e| format!("read error: {e}"))?;
            if meta.len() as usize > MAX_IMAGE_BYTES {
                return Err("image exceeds 10 MiB limit".to_string());
            }
            tokio::fs::read(&path)
                .await
                .map_err(|e| format!("read error: {e}"))?
        }
        ResolvedImageSource::RemoteUrl(url) => {
            let cache_path = cache_file_for_url(&cache_dir, &url);
            if cache_path.exists() {
                tokio::fs::read(&cache_path)
                    .await
                    .map_err(|e| format!("cache read error: {e}"))?
            } else {
                if offline_mode {
                    return Err("offline mode (not cached)".to_string());
                }
                let resp = client
                    .get(&url)
                    .timeout(Duration::from_secs(12))
                    .send()
                    .await
                    .map_err(|e| format!("network error: {e}"))?;
                if !resp.status().is_success() {
                    return Err(format!("HTTP {}", resp.status().as_u16()));
                }
                if let Some(ct) = resp
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                {
                    if ct.to_ascii_lowercase().contains("svg") {
                        return Err("SVG vector (press o to open)".to_string());
                    }
                }
                if let Some(len) = resp.content_length() {
                    if len as usize > MAX_IMAGE_BYTES {
                        return Err("image exceeds 10 MiB limit".to_string());
                    }
                }
                let data = resp
                    .bytes()
                    .await
                    .map_err(|e| format!("download error: {e}"))?;
                if data.len() > MAX_IMAGE_BYTES {
                    return Err("image exceeds 10 MiB limit".to_string());
                }
                let vec = data.to_vec();
                let _ = tokio::fs::create_dir_all(&cache_dir).await;
                let _ = tokio::fs::write(&cache_path, &vec).await;
                vec
            }
        }
    };

    tokio::task::spawn_blocking(move || {
        let decoded = image::load_from_memory(&bytes)
            .map_err(|e| format!("decode error: {e}"))?;
        Ok(Arc::new(decoded))
    })
    .await
    .map_err(|e| format!("decoder task panicked: {e}"))?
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
    fn resolves_remote_relative_and_svg_sources() {
        assert_eq!(
            resolve_image_source("https://example.com/img.png", None),
            ResolvedImageSource::RemoteUrl("https://example.com/img.png".to_string())
        );
        assert_eq!(
            resolve_image_source("//cdn.example.com/pic.jpg", None),
            ResolvedImageSource::RemoteUrl("https://cdn.example.com/pic.jpg".to_string())
        );
        assert_eq!(
            resolve_image_source("assets/flow.png", Some("https://0xdf.gitlab.io/2024/box/")),
            ResolvedImageSource::RemoteUrl(
                "https://0xdf.gitlab.io/2024/box/assets/flow.png".to_string()
            )
        );
        assert!(matches!(
            resolve_image_source("https://img.shields.io/badge/test.svg", None),
            ResolvedImageSource::Unsupported(_)
        ));
    }
}
