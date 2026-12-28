//! Media download, validation, disk budgeting and file_id caching.
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use feed_rs::model::Entry;
use jiff::Timestamp;
use sha2::{Digest, Sha256};
use tracing::{debug, warn};

use crate::fetcher;
use crate::fetcher::{RE_IMG as RE_IMG_TAG, RE_VIDEO_BLOCK};
use crate::state::AppState;
static RE_SOURCE_SRC: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"(?is)<source\b[^>]*?src\s*=\s*["']([^"']+)["']"#).unwrap()
});
static RE_VIDEO_SRC: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"(?is)<video\b[^>]*?\bsrc\s*=\s*["']([^"']+)["']"#).unwrap()
});
static RE_VIDEO_POSTER: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"(?is)<video\b[^>]*?\bposter\s*=\s*["']([^"']+)["']"#).unwrap()
});
static RE_ANCHOR_BLOCK: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"(?is)<a\b[^>]*?href\s*=\s*["']([^"']*)["'][^>]*>.*?</a>"#).unwrap()
});
static RE_URL_ICON_SPAN: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"(?is)<span\s[^>]*class\s*=\s*["']?url-icon["']?[^>]*>.*?</span>"#).unwrap()
});
static RE_IMG_SRC: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"(?is)<img\b[^>]*?(?:src|data-src)\s*=\s*["']([^"']+)["']"#).unwrap()
});
static RE_IMG_DATA_SRC: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"(?is)<img\b[^>]*?\bdata-src\s*=\s*["']([^"']+)["']"#).unwrap()
});
static RE_SVG_DIM: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"(?i)\s(width|height)\s*=\s*["']\s*([0-9]+(?:\.[0-9]+)?)\s*(?:px)?\s*["']"#)
        .unwrap()
});
static RE_SVG_VIEWBOX: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r#"(?i)\sviewBox\s*=\s*["']\s*[-+]?(?:[0-9]+(?:\.[0-9]+)?|\.[0-9]+)\s*[,\s]\s*[-+]?(?:[0-9]+(?:\.[0-9]+)?|\.[0-9]+)\s*[,\s]\s*([0-9]+(?:\.[0-9]+)?)\s*[,\s]\s*([0-9]+(?:\.[0-9]+)?)\s*["']"#,
    )
    .unwrap()
});

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MediaItem {
    pub path: PathBuf,
    pub kind: MediaKind,
    pub width: u32,
    pub height: u32,
    pub size: u64,
    pub is_gif: bool,
    pub thumb_path: Option<PathBuf>,
    pub duration_secs: Option<u32>,
    pub content_hash: String,
    #[serde(default)]
    pub is_retweet: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum MediaKind {
    Image,
    Video,
    Other,
}

pub const MAX_PHOTO_BYTES: u64 = 10 * 1024 * 1024;
pub const MAX_VIDEO_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_MEDIA_PER_ENTRY: usize = 30;
const MAX_MEDIA_BYTES_PER_ENTRY: u64 = 200 * 1024 * 1024;
const MIN_MEDIA_FREE_BYTES: u64 = 1024 * 1024;
const MAX_THUMB_BYTES: u64 = 190 * 1024;
const MEDIA_BUDGET_REFRESH: std::time::Duration = std::time::Duration::from_secs(30);

pub struct MediaBudget {
    used: std::sync::Mutex<u64>,
    commit_epoch: std::sync::atomic::AtomicU64,
    reserved: std::sync::atomic::AtomicU64,
    initialized: std::sync::atomic::AtomicBool,
    scan_failed: std::sync::atomic::AtomicBool,
    refresh_lock: tokio::sync::Mutex<()>,
    last_refresh: std::sync::Mutex<Option<std::time::Instant>>,
}

impl MediaBudget {
    pub fn new() -> Self {
        Self {
            used: std::sync::Mutex::new(0),
            commit_epoch: std::sync::atomic::AtomicU64::new(0),
            reserved: std::sync::atomic::AtomicU64::new(0),
            initialized: std::sync::atomic::AtomicBool::new(false),
            scan_failed: std::sync::atomic::AtomicBool::new(false),
            refresh_lock: tokio::sync::Mutex::new(()),
            last_refresh: std::sync::Mutex::new(None),
        }
    }

    fn used_units(&self) -> u64 {
        *self.used.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn invalidate(&self) {
        self.initialized
            .store(false, std::sync::atomic::Ordering::Release);
        *self.last_refresh.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    pub fn scan_failed(&self) -> bool {
        self.scan_failed.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn release_committed(&self, units: u64) {
        let mut used = self.used.lock().unwrap_or_else(|p| p.into_inner());
        self.commit_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        *used = used.saturating_sub(units);
    }

    fn release_reserved(&self, units: u64) {
        let _ = self.reserved.try_update(
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
            |v| Some(v.saturating_sub(units)),
        );
    }

    pub async fn reserve(
        &self,
        media_dir: &Path,
        cap: u64,
        want: u64,
    ) -> Option<MediaReservation<'_>> {
        if want == 0 {
            return None;
        }
        let _guard = self.refresh_lock.lock().await;
        let need_refresh = !self.initialized.load(std::sync::atomic::Ordering::Acquire)
            || self
                .used_units()
                .saturating_add(self.reserved.load(std::sync::atomic::Ordering::Acquire))
                .saturating_add(want)
                > cap;
        if need_refresh {
            let stale = self
                .last_refresh
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .map(|t| t.elapsed() >= MEDIA_BUDGET_REFRESH)
                .unwrap_or(true);
            if stale || !self.initialized.load(std::sync::atomic::Ordering::Acquire) {
                let epoch_before = self.commit_epoch.load(std::sync::atomic::Ordering::SeqCst);
                match crate::fsutil::dir_size(media_dir).await {
                    Ok(size) => {
                        let mut used = self.used.lock().unwrap_or_else(|p| p.into_inner());
                        // A scan that overlapped a commit cannot be trusted: drop it and rescan later.
                        if self.commit_epoch.load(std::sync::atomic::Ordering::SeqCst)
                            == epoch_before
                        {
                            *used = size;
                            self.scan_failed
                                .store(false, std::sync::atomic::Ordering::Release);
                            self.initialized
                                .store(true, std::sync::atomic::Ordering::Release);
                            *self.last_refresh.lock().unwrap_or_else(|p| p.into_inner()) =
                                Some(std::time::Instant::now());
                        }
                    }
                    Err(e) => {
                        warn!(
                            media_dir = %media_dir.display(),
                            error = %e,
                            "media budget: directory scan failed; failing closed for new downloads"
                        );
                        // Unknown disk usage must not authorize writes; fail the reservation closed.
                        let mut used = self.used.lock().unwrap_or_else(|p| p.into_inner());
                        *used = cap;
                        self.scan_failed
                            .store(true, std::sync::atomic::Ordering::Release);
                        self.initialized
                            .store(true, std::sync::atomic::Ordering::Release);
                        *self.last_refresh.lock().unwrap_or_else(|p| p.into_inner()) =
                            Some(std::time::Instant::now());
                    }
                }
            }
        }
        let used = self.used_units();
        let reserved = self.reserved.load(std::sync::atomic::Ordering::Acquire);
        let free = cap.saturating_sub(used.saturating_add(reserved));
        if free < MIN_MEDIA_FREE_BYTES {
            debug!(
                used,
                reserved, cap, "media budget exhausted, skipping download"
            );
            return None;
        }
        let granted = want.min(free);
        if granted < MIN_MEDIA_FREE_BYTES {
            return None;
        }
        self.reserved
            .fetch_add(granted, std::sync::atomic::Ordering::AcqRel);
        Some(MediaReservation {
            budget: self,
            granted,
            committed: false,
        })
    }
}

pub struct MediaReservation<'a> {
    budget: &'a MediaBudget,
    granted: u64,
    committed: bool,
}

impl MediaReservation<'_> {
    pub fn granted(&self) -> u64 {
        self.granted
    }

    pub fn commit(&mut self, actual: u64) {
        self.budget.release_reserved(self.granted);
        let mut used = self.budget.used.lock().unwrap_or_else(|p| p.into_inner());
        self.budget
            .commit_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        *used = used.saturating_add(actual);
        self.committed = true;
    }
}

impl Drop for MediaReservation<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.budget.release_reserved(self.granted);
        }
    }
}

const STORAGE_SUFFIX: &str = ".tgsr";

impl MediaKind {
    fn from_mime_or_ext(mime: &str, url: &str) -> Self {
        if mime.starts_with("image/") {
            return Self::Image;
        }
        if mime.starts_with("video/") {
            return Self::Video;
        }
        let lower = url.to_lowercase();
        let path_part = lower.split(['?', '#']).next().unwrap_or(&lower);
        const IMG: [&str; 12] = [
            ".jpg", ".jpeg", ".png", ".gif", ".webp", ".bmp", ".svg", ".avif", ".heic", ".heif",
            ".tif", ".tiff",
        ];
        const VID: [&str; 6] = [".mp4", ".mov", ".avi", ".mkv", ".webm", ".m4v"];
        if IMG.iter().any(|e| path_part.ends_with(e)) {
            Self::Image
        } else if VID.iter().any(|e| path_part.ends_with(e)) {
            Self::Video
        } else {
            Self::Other
        }
    }

    fn ext(&self, mime: &str, url: &str) -> String {
        let lower = url.to_lowercase();
        let path_part = lower.split(['?', '#']).next().unwrap_or(&lower);
        if let Some(dot) = path_part.rfind('.') {
            let ext: String = path_part[dot + 1..].chars().take(5).collect();
            if ext.chars().all(|c| c.is_ascii_alphanumeric()) && !ext.is_empty() {
                return ext;
            }
        }
        let mime = mime
            .split(';')
            .next()
            .unwrap_or(mime)
            .trim()
            .to_ascii_lowercase();
        match mime.as_str() {
            "image/jpeg" | "image/jpg" => "jpg",
            "image/png" => "png",
            "image/gif" => "gif",
            "image/webp" => "webp",
            "image/bmp" => "bmp",
            "image/avif" => "avif",
            "image/svg+xml" => "svg",
            "image/heic" | "image/heif" => "heic",
            "image/tiff" => "tiff",
            "video/mp4" => "mp4",
            "video/webm" => "webm",
            "video/quicktime" => "mov",
            "application/pdf" => "pdf",
            "application/zip" => "zip",
            "application/json" => "json",
            "text/plain" => "txt",
            "audio/mpeg" | "audio/mp3" => "mp3",
            "audio/mp4" | "audio/x-m4a" | "audio/m4a" => "m4a",
            "audio/ogg" => "ogg",
            "audio/opus" => "opus",
            "audio/wav" | "audio/x-wav" => "wav",
            "audio/aac" => "aac",
            "audio/flac" | "audio/x-flac" => "flac",
            "audio/amr" => "amr",
            _ => match self {
                MediaKind::Image => "jpg",
                MediaKind::Video => "mp4",
                MediaKind::Other => "bin",
            },
        }
        .to_string()
    }
}

async fn file_starts_like_html(path: &std::path::Path) -> bool {
    use tokio::io::AsyncReadExt;
    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return false;
    };
    let mut head = [0u8; 512];
    match file.read(&mut head).await {
        Ok(n) => looks_like_html_head(&head[..n]),
        Err(_) => false,
    }
}

fn looks_like_html_head(head: &[u8]) -> bool {
    let head = head.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(head);
    let text = String::from_utf8_lossy(head)
        .trim_start()
        .to_ascii_lowercase();
    ["<!doctype html", "<html", "<head", "<body"]
        .iter()
        .any(|prefix| text.starts_with(prefix))
}

fn is_placeholder_image(url: &str) -> bool {
    let lower = url.to_lowercase();
    let path_part = lower.split(['?', '#']).next().unwrap_or(&lower);
    let file = path_part.rsplit('/').next().unwrap_or(path_part);
    ["placeholder", "default_pic", "default_cover"]
        .iter()
        .any(|token| file.contains(token))
}

fn media_enrich_for(url: &str) -> Option<&'static crate::platforms::MediaEnrich> {
    crate::platforms::PLATFORMS
        .iter()
        .filter_map(|p| p.media_enrich)
        .find(|e| (e.matches_url)(url))
}

fn referer_for(url: &str) -> Option<&'static str> {
    media_enrich_for(url).and_then(|e| e.referer)
}

fn upgrade_image_url(url: &str) -> String {
    match media_enrich_for(url) {
        Some(e) => (e.upgrade_image_url)(url),
        None => url.to_string(),
    }
}

async fn enrich_video_url(state: &AppState, owner_mid: Option<&str>, url: &str) -> String {
    match media_enrich_for(url) {
        Some(e) => (e.enrich_video_url)(state, owner_mid, url).await,
        None => url.to_string(),
    }
}

fn media_accept(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Image => "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8",
        MediaKind::Video => {
            "video/webm,video/ogg,video/*;q=0.9,application/ogg;q=0.7,audio/*;q=0.6,*/*;q=0.5"
        }
        MediaKind::Other => "*/*",
    }
}

fn sniff_gif(path: &std::path::Path) -> bool {
    use std::io::Read;
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let mut magic = [0u8; 6];
    match f.read_exact(&mut magic) {
        Ok(()) => &magic[..] == b"GIF87a" || &magic[..] == b"GIF89a",
        Err(_) => false,
    }
}

fn detect_image_ext(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("jpg");
    }
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("png");
    }
    if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        return Some("gif");
    }
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        return Some("webp");
    }
    if head.len() >= 26 && head.starts_with(b"BM") {
        let dib_size = u32::from_le_bytes([head[14], head[15], head[16], head[17]]);
        if (12..=124).contains(&dib_size) {
            return Some("bmp");
        }
    }
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        return match &head[8..12] {
            b"avif" | b"avis" => Some("avif"),
            b"heic" | b"heix" | b"hevc" | b"hevx" | b"heim" | b"heis" | b"hevm" | b"hevs"
            | b"mif1" | b"msf1" => Some("heic"),
            _ => None,
        };
    }
    if head.starts_with(b"II*\0") || head.starts_with(b"MM\0*") {
        return Some("tiff");
    }
    let start = head
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(head.len());
    let trimmed = &head[start..];
    if trimmed.starts_with(b"<svg") {
        return Some("svg");
    }
    if trimmed.starts_with(b"<?xml") {
        let decl_end = find_subslice(trimmed, b"?>")?;
        let mut rest = &trimmed[decl_end + 2..];
        loop {
            let skip = rest
                .iter()
                .position(|b| !b.is_ascii_whitespace())
                .unwrap_or(rest.len());
            rest = &rest[skip..];
            if rest.starts_with(b"<!--") {
                let end = find_subslice(rest, b"-->")?;
                rest = &rest[end + 3..];
            } else {
                break;
            }
        }
        if rest.starts_with(b"<svg") {
            return Some("svg");
        }
    }
    None
}

// Extended WebP starts with a VP8X chunk whose flags byte (offset 20) carries the animation bit.
fn webp_is_animated(head: &[u8]) -> bool {
    head.len() >= 21 && &head[12..16] == b"VP8X" && (head[20] & 0x02) != 0
}

fn ftyp_has_brand(head: &[u8], brand: &[u8; 4]) -> bool {
    if head.len() < 16 || &head[4..8] != b"ftyp" {
        return false;
    }
    let box_len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let end = box_len.min(head.len());
    if &head[8..12] == brand {
        return true;
    }
    let mut off = 16;
    while off + 4 <= end {
        if &head[off..off + 4] == brand {
            return true;
        }
        off += 4;
    }
    false
}

fn image_is_animated(ext: &str, head: &[u8]) -> bool {
    match ext {
        "webp" => webp_is_animated(head),
        "avif" => ftyp_has_brand(head, b"avis"),
        "heic" => ftyp_has_brand(head, b"msf1") || ftyp_has_brand(head, b"avis"),
        _ => false,
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

// Sniff container bytes before ffmpeg; returns the ffmpeg demuxer name so the input can be pinned with `-f`.
fn detect_video_container(head: &[u8]) -> Option<&'static str> {
    if head.len() >= 8 {
        let box_type = &head[4..8];
        if box_type == b"ftyp" {
            if head.len() >= 12 {
                let brand = &head[8..12];
                let image_brand = matches!(
                    brand,
                    b"avif"
                        | b"avis"
                        | b"heic"
                        | b"heix"
                        | b"hevc"
                        | b"hevx"
                        | b"heim"
                        | b"heis"
                        | b"hevm"
                        | b"hevs"
                        | b"mif1"
                        | b"msf1"
                );
                if image_brand {
                    return None;
                }
            }
            return Some("mp4");
        }
        if box_type == b"moov"
            || box_type == b"mdat"
            || box_type == b"wide"
            || box_type == b"free"
            || box_type == b"skip"
        {
            return Some("mp4");
        }
    }
    if head.starts_with(b"\x1A\x45\xDF\xA3") {
        return Some("matroska");
    }
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"AVI " {
        return Some("avi");
    }
    if head.starts_with(b"FLV") {
        return Some("flv");
    }
    if head.starts_with(&[0x00, 0x00, 0x01, 0xBA]) {
        return Some("mpeg");
    }
    if head.starts_with(b"OggS") {
        return Some("ogg");
    }
    if head.len() >= 189 && head[0] == 0x47 && head[188] == 0x47 {
        return Some("mpegts");
    }
    None
}

fn sniff_video_container(path: &std::path::Path) -> Option<&'static str> {
    use std::io::Read;
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => {
            debug!(path = %path.display(), error = %e, "video sniff: open failed");
            return None;
        }
    };
    let mut head = [0u8; 512];
    let n = match f.read(&mut head) {
        Ok(n) => n,
        Err(e) => {
            debug!(path = %path.display(), error = %e, "video sniff: read failed");
            return None;
        }
    };
    detect_video_container(&head[..n])
}

fn sniff_image_ext(path: &std::path::Path) -> Option<&'static str> {
    use std::io::Read;
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => {
            tracing::debug!(path = %path.display(), error = %e, "image sniff: open failed; keeping URL/MIME extension");
            return None;
        }
    };
    let mut head = [0u8; 512];
    let n = match f.read(&mut head) {
        Ok(n) => n,
        Err(e) => {
            tracing::debug!(path = %path.display(), error = %e, "image sniff: read failed; keeping URL/MIME extension");
            return None;
        }
    };
    detect_image_ext(&head[..n])
}

fn sniff_image_animated(path: &std::path::Path, ext: &str) -> bool {
    use std::io::Read;
    if !matches!(ext, "webp" | "avif" | "heic") {
        return false;
    }
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let mut head = [0u8; 128];
    let n = f.read(&mut head).unwrap_or(0);
    image_is_animated(ext, &head[..n])
}

fn looks_like_gif(mime: &str, url: &str) -> bool {
    mime == "image/gif"
        || url
            .to_lowercase()
            .split(['?', '#'])
            .next()
            .map(|p| p.ends_with(".gif"))
            .unwrap_or(false)
}

fn single_mode_skips(kind: &MediaKind, mime: &str, url: &str) -> bool {
    *kind == MediaKind::Other || (*kind == MediaKind::Image && looks_like_gif(mime, url))
}

#[derive(Debug, Clone)]
pub struct OversizedVideo {
    pub size: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct MediaWarning {
    pub text: String,
    pub oversized_skip: bool,
}

impl MediaWarning {
    fn plain(text: String) -> Self {
        Self {
            text,
            oversized_skip: false,
        }
    }

    fn oversized(text: String) -> Self {
        Self {
            text,
            oversized_skip: true,
        }
    }
}

#[derive(Debug, Default)]
pub struct PreparedMedia {
    pub items: Vec<MediaItem>,
    pub warnings: Vec<MediaWarning>,
    pub oversized_videos: Vec<OversizedVideo>,
    // If the media directory cannot be created, defer the entry; never mark it sent with no media.
    pub setup_failed: bool,
    pub download_failed: bool,
}

impl PreparedMedia {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn notify_warnings(&self, include_oversized: bool) -> Vec<String> {
        self.warnings
            .iter()
            .filter(|w| include_oversized || !w.oversized_skip)
            .map(|w| w.text.clone())
            .collect()
    }
}

fn ensure_outbound_dir(media_dir: &std::path::Path) -> std::io::Result<PathBuf> {
    let date_dir = Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .strftime("%Y-%m-%d")
        .to_string();
    let outbound = media_dir.join("outbound").join(date_dir);
    std::fs::create_dir_all(&outbound)?;
    Ok(outbound)
}

enum DownloadOutcome {
    Item(MediaItem),
    Oversized { size: Option<u64> },
    Empty,
    InvalidContent,
    QuotaSkipped,
}

enum RawOutcome {
    File {
        path: PathBuf,
        size: u64,
        content_hash: String,
    },
    Oversized {
        size: Option<u64>,
    },
    QuotaSkipped,
    Empty,
}

fn kind_label(lang: crate::i18n::Lang, kind: &MediaKind) -> &'static str {
    use crate::i18n;
    match kind {
        MediaKind::Image => i18n::t(lang, "media_image"),
        MediaKind::Video => i18n::t(lang, "media_video"),
        MediaKind::Other => i18n::t(lang, "media_file"),
    }
}

fn absolutize_media_url(entry: &Entry, raw: &str) -> String {
    if url::Url::parse(raw).is_ok() {
        return raw.to_string();
    }
    let Some(base) = entry.links.first().map(|l| l.href.as_str()) else {
        return raw.to_string();
    };
    url::Url::parse(base)
        .ok()
        .and_then(|b| b.join(raw).ok())
        .map(|u| u.to_string())
        .unwrap_or_else(|| raw.to_string())
}

fn is_http_scheme(url: &str) -> bool {
    let bytes = url.as_bytes();
    (bytes.len() >= 7 && bytes[..7].eq_ignore_ascii_case(b"http://"))
        || (bytes.len() >= 8 && bytes[..8].eq_ignore_ascii_case(b"https://"))
}

type MediaCandidate = (String, MediaKind, String, bool, Option<String>);

fn extract_media_and_posters(
    entry: &Entry,
    meta: Option<&crate::entrymeta::EntryMeta>,
) -> (Vec<MediaCandidate>, Vec<(String, String)>) {
    let mut out: Vec<MediaCandidate> = Vec::new();
    let mut posters: Vec<(String, String)> = Vec::new();
    let mut push = |url: String, mime: String, is_rt: bool, owner_mid: Option<String>| {
        let url = absolutize_media_url(entry, &url);
        if url.is_empty()
            || !is_http_scheme(&url)
            || out.iter().any(|(u, _, _, _, _)| *u == url)
            || out.len() >= MAX_MEDIA_PER_ENTRY
        {
            return;
        }
        if is_placeholder_image(&url) {
            return;
        }
        let kind = MediaKind::from_mime_or_ext(&mime, &url);
        out.push((url, kind, mime, is_rt, owner_mid));
    };

    for media in &entry.media {
        for content in &media.content {
            if let Some(u) = &content.url {
                let mime = content
                    .content_type
                    .as_ref()
                    .map(|t| t.to_string())
                    .unwrap_or_default();
                push(u.to_string(), mime, false, None);
            }
        }
    }

    let body = crate::fetcher::entry_body_source(entry);
    if !body.is_empty() {
        for caps in RE_VIDEO_BLOCK.captures_iter(body) {
            let block = caps.get(0).unwrap().as_str();
            let src = RE_SOURCE_SRC
                .captures(block)
                .or_else(|| RE_VIDEO_SRC.captures(block))
                .map(|c| crate::htmltext::unescape_html(&c[1]));
            if let Some(poster_caps) = RE_VIDEO_POSTER.captures(block) {
                if let Some(src) = src.as_deref() {
                    let poster = crate::htmltext::unescape_html(&poster_caps[1]);
                    if !poster.is_empty() && !src.is_empty() {
                        posters.push((
                            absolutize_media_url(entry, src),
                            absolutize_media_url(entry, &poster),
                        ));
                    }
                }
            }
            if let Some(url) = src {
                let abs = absolutize_media_url(entry, &url);
                let owner_mid = media_enrich_for(&abs)
                    .and_then(|e| e.video_owner_mid)
                    .and_then(|f| f(block));
                push(url, "video/unknown".to_string(), false, owner_mid);
            }
        }
        let mut remaining = RE_VIDEO_BLOCK.replace_all(body, "").to_string();

        remaining = RE_ANCHOR_BLOCK
            .replace_all(&remaining, |caps: &regex::Captures| {
                let href = crate::htmltext::unescape_html(&caps[1]);
                if fetcher::is_video_href(&href) {
                    String::new()
                } else {
                    caps.get(0).unwrap().as_str().to_string()
                }
            })
            .to_string();

        remaining = RE_URL_ICON_SPAN.replace_all(&remaining, "").to_string();

        for caps in RE_IMG_TAG.captures_iter(&remaining) {
            let tag = caps.get(0).unwrap().as_str();
            let Some(src_caps) = RE_IMG_DATA_SRC
                .captures(tag)
                .or_else(|| RE_IMG_SRC.captures(tag))
            else {
                continue;
            };
            let url = crate::htmltext::unescape_html(&src_caps[1]);
            push(url, "image/unknown".to_string(), false, None);
        }
    }

    if let Some(m) = meta {
        for url in &m.retweet_images {
            push(url.clone(), "image/unknown".to_string(), true, None);
        }
        let dropped = m
            .retweet_images
            .iter()
            .filter(|u| !out.iter().any(|(o, _, _, _, _)| o == *u))
            .count();
        if dropped > 0 {
            warn!(
                entry_id = %fetcher::entry_id(entry),
                dropped = dropped,
                limit = MAX_MEDIA_PER_ENTRY,
                "retweet_images truncated by MAX_MEDIA_PER_ENTRY, images dropped"
            );
        }
    }

    (out, posters)
}

#[cfg(test)]
fn extract_media_urls(
    entry: &Entry,
    meta: Option<&crate::entrymeta::EntryMeta>,
) -> Vec<MediaCandidate> {
    extract_media_and_posters(entry, meta).0
}

#[cfg(test)]
fn extract_video_posters(entry: &Entry) -> Vec<(String, String)> {
    extract_media_and_posters(entry, None).1
}

#[allow(clippy::too_many_arguments)]
async fn download_cover_fallback(
    state: &AppState,
    poster_map: &std::collections::HashMap<String, String>,
    raw_url: &str,
    outbound: &std::path::Path,
    feed_url: &str,
    allow_trusted_private: bool,
    max_bytes: u64,
    out: &mut PreparedMedia,
) -> Option<u64> {
    let Some(cover) = poster_map.get(raw_url).cloned() else {
        warn!(video_url = %raw_url, "no poster for failed video, entry stays text-only");
        return None;
    };
    let direct_cover = upgrade_image_url(&cover);
    let cover_resolved = fetcher::resolve_url(state, &direct_cover);
    let via_relay = cover_resolved != direct_cover;
    let mut cover_result = download_one(
        state,
        &cover_resolved,
        &MediaKind::Image,
        "image/unknown",
        outbound,
        allow_trusted_private,
        Some(feed_url),
        max_bytes,
    )
    .await;
    if via_relay
        && matches!(
            &cover_result,
            Ok(DownloadOutcome::Empty) | Ok(DownloadOutcome::InvalidContent) | Err(_)
        )
    {
        warn!(relay_url = %cover_resolved, direct_url = %direct_cover, "cover relay download failed, retrying direct");
        cover_result = download_one(
            state,
            &direct_cover,
            &MediaKind::Image,
            "image/unknown",
            outbound,
            allow_trusted_private,
            Some(feed_url),
            max_bytes,
        )
        .await;
    }
    match cover_result {
        Ok(DownloadOutcome::Item(item)) => {
            let size = item.size;
            out.items.push(item);
            out.download_failed = false;
            return Some(size);
        }
        Ok(DownloadOutcome::InvalidContent) => {
            warn!(cover_url = %cover, "cover image content invalid, entry stays text-only");
        }
        Ok(DownloadOutcome::QuotaSkipped) => {
            debug!(cover_url = %cover, "cover image skipped: media budget exhausted");
        }
        Err(e) => {
            warn!(cover_url = %cover, error = format!("{:#}", e), "cover image download failed, entry stays text-only");
        }
        _ => {
            warn!(cover_url = %cover, "cover image download failed (empty/oversized), entry stays text-only");
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub async fn prepare_entry_media(
    state: &AppState,
    entry: &Entry,
    meta: Option<&crate::entrymeta::EntryMeta>,
    lang: crate::i18n::Lang,
    feed_url: &str,
    single_media: bool,
    allow_trusted_private: bool,
) -> PreparedMedia {
    let mut out = PreparedMedia::default();
    let (candidates, posters) = extract_media_and_posters(entry, meta);
    if candidates.is_empty() {
        return out;
    }

    let poster_map: std::collections::HashMap<String, String> = posters.into_iter().collect();

    // Media archive dirs and cleanup cutoffs must use UTC; mixed clocks leak or delete the wrong files.
    let outbound = match ensure_outbound_dir(&state.config.media_dir) {
        Ok(dir) => dir,
        Err(e) => {
            warn!(media_dir = %state.config.media_dir.display(), error = %e, "cannot create outbound dir");
            out.setup_failed = true;
            return out;
        }
    };

    let base_cap = MAX_VIDEO_FILE_BYTES.min(state.config.max_media_download_mb * 1024 * 1024);
    let mut entry_bytes: u64 = 0;
    for (raw_url, kind, mime, is_retweet, owner_mid) in candidates {
        if single_media && single_mode_skips(&kind, &mime, &raw_url) {
            debug!(url = %raw_url, "single-media mode: candidate skipped (not image/video)");
            continue;
        }
        let entry_remaining = MAX_MEDIA_BYTES_PER_ENTRY.saturating_sub(entry_bytes);
        if entry_remaining < MIN_MEDIA_FREE_BYTES {
            warn!(entry_id = %fetcher::entry_id(entry), "per-entry media byte cap reached, skipping remaining candidates");
            out.warnings.push(MediaWarning::plain(
                crate::i18n::t(lang, "media_entry_cap_skip").to_string(),
            ));
            break;
        }
        let download_cap = base_cap.min(entry_remaining);

        let _permit = match state.download_semaphore.acquire().await {
            Ok(p) => p,
            Err(_) => break,
        };

        let mut url = upgrade_image_url(&raw_url);
        if kind == MediaKind::Video {
            url = enrich_video_url(state, owner_mid.as_deref(), &url).await;
        }
        let direct_url = url.clone();
        let url = fetcher::resolve_url(state, &url);
        let via_relay = url != direct_url;

        let (result, relay_err) = match download_one(
            state,
            &url,
            &kind,
            &mime,
            &outbound,
            allow_trusted_private,
            Some(feed_url),
            download_cap,
        )
        .await
        {
            Ok(DownloadOutcome::Empty) if via_relay => {
                warn!(relay_url = %url, direct_url = %direct_url, "relay returned an empty response, retrying direct");
                let r = download_one(
                    state,
                    &direct_url,
                    &kind,
                    &mime,
                    &outbound,
                    allow_trusted_private,
                    Some(feed_url),
                    download_cap,
                )
                .await;
                (r, Some("relay returned an empty response".to_string()))
            }
            Ok(DownloadOutcome::InvalidContent) if via_relay => {
                warn!(relay_url = %url, direct_url = %direct_url, "relay returned invalid content, retrying direct");
                let r = download_one(
                    state,
                    &direct_url,
                    &kind,
                    &mime,
                    &outbound,
                    allow_trusted_private,
                    Some(feed_url),
                    download_cap,
                )
                .await;
                (r, Some("relay returned invalid content".to_string()))
            }
            Err(e) if via_relay => {
                warn!(relay_url = %url, direct_url = %direct_url, error = format!("{:#}", e), "relay download failed, retrying direct");
                let r = download_one(
                    state,
                    &direct_url,
                    &kind,
                    &mime,
                    &outbound,
                    allow_trusted_private,
                    Some(feed_url),
                    download_cap,
                )
                .await;
                (r, Some(format!("{:#}", e)))
            }
            other => (other, None),
        };

        let mut video_needs_cover = false;
        match result {
            Ok(DownloadOutcome::Item(mut item)) => {
                if single_media && item.is_gif {
                    debug!(url = %url, "single-media mode: GIF dropped after sniffing, trying next");
                    state.media_budget.release_committed(item.size);
                    let _ = tokio::fs::remove_file(&item.path).await;
                    continue;
                }
                item.is_retweet = is_retweet;
                entry_bytes = entry_bytes.saturating_add(item.size);
                out.items.push(item);
                if single_media {
                    out.download_failed = false;
                }
            }
            Ok(DownloadOutcome::Oversized { size }) => {
                if kind == MediaKind::Video {
                    warn!(entry_id = %fetcher::entry_id(entry), url = %url, size = ?size, "video too large, skipping push");
                    out.oversized_videos.push(OversizedVideo { size });
                    video_needs_cover = true;
                } else {
                    out.warnings.push(MediaWarning::oversized(
                        crate::i18n::t(lang, "media_oversized_skip").replacen(
                            "{}",
                            kind_label(lang, &kind),
                            1,
                        ),
                    ));
                    debug!(url = %url, "media skipped (size limit)");
                }
            }
            Ok(DownloadOutcome::Empty) => {
                let msg = crate::i18n::t(lang, "media_dl_empty").replacen(
                    "{}",
                    kind_label(lang, &kind),
                    1,
                );
                debug!(url = %url, "media skipped (empty response)");
                out.warnings.push(MediaWarning::plain(msg));
                out.download_failed = true;
                if kind == MediaKind::Video {
                    video_needs_cover = true;
                }
            }
            Ok(DownloadOutcome::InvalidContent) => {
                let msg = crate::i18n::t(lang, "media_invalid_content").replacen(
                    "{}",
                    kind_label(lang, &kind),
                    1,
                );
                out.warnings.push(MediaWarning::plain(msg));
                out.download_failed = true;
                if kind == MediaKind::Video {
                    video_needs_cover = true;
                }
            }
            Ok(DownloadOutcome::QuotaSkipped) => {
                warn!(entry_id = %fetcher::entry_id(entry), "media byte budget exhausted, skipping media");
                out.warnings.push(MediaWarning::plain(
                    crate::i18n::t(lang, "media_quota_skip").to_string(),
                ));
                break;
            }
            Err(e) => {
                let msg = crate::i18n::t(lang, "media_dl_failed").replacen(
                    "{}",
                    kind_label(lang, &kind),
                    1,
                );
                if let Some(re) = &relay_err {
                    warn!(entry_id = %fetcher::entry_id(entry), url = %direct_url, relay_error = %re, direct_error = format!("{:#}", e), "media download failed (relay + direct)");
                } else {
                    warn!(entry_id = %fetcher::entry_id(entry), url = %url, error = format!("{:#}", e), "media download failed");
                }
                out.warnings.push(MediaWarning::plain(msg));
                out.download_failed = true;
                if kind == MediaKind::Video {
                    video_needs_cover = true;
                }
            }
        }
        if video_needs_cover {
            let cover_cap = base_cap.min(MAX_MEDIA_BYTES_PER_ENTRY.saturating_sub(entry_bytes));
            if let Some(size) = download_cover_fallback(
                state,
                &poster_map,
                &raw_url,
                &outbound,
                feed_url,
                allow_trusted_private,
                cover_cap,
                &mut out,
            )
            .await
            {
                entry_bytes = entry_bytes.saturating_add(size);
            }
        }
        if single_media {
            match out.items.last().map(|m| m.is_gif) {
                Some(true) => {
                    if let Some(gif) = out.items.pop() {
                        debug!(path = %gif.path.display(), "single-media mode: GIF cover dropped, trying next candidate");
                        entry_bytes = entry_bytes.saturating_sub(gif.size);
                        state.media_budget.release_committed(gif.size);
                        let _ = tokio::fs::remove_file(&gif.path).await;
                    }
                }
                Some(false) => break,
                None => {}
            }
        }
        if out.items.len() >= MAX_MEDIA_PER_ENTRY {
            break;
        }
    }

    let max_thumbs = (MAX_MEDIA_PER_ENTRY as u64).saturating_add(1);
    let mut thumb_reservation = state
        .media_budget
        .reserve(
            &state.config.media_dir,
            state.config.media_max_bytes(),
            MAX_THUMB_BYTES.saturating_mul(max_thumbs),
        )
        .await;
    let allow_thumb = thumb_reservation
        .as_ref()
        .is_some_and(|r| r.granted() >= MAX_THUMB_BYTES.saturating_mul(max_thumbs));
    if !allow_thumb {
        thumb_reservation = None;
    }
    for item in &mut out.items {
        if item.kind == MediaKind::Video {
            let (thumb, dur) = probe_video_meta(&item.path, allow_thumb).await;
            item.thumb_path = thumb;
            item.duration_secs = dur;
        } else if item.kind == MediaKind::Image
            && !item.is_gif
            && image_sends_as_document(item, crate::config::LONG_IMAGE_ASPECT_RATIO)
        {
            if !thumb_pixels_allowed(item.width, item.height) {
                warn!(
                    path = %item.path.display(),
                    width = item.width,
                    height = item.height,
                    "image too large for a safe thumbnail decode; sending document without preview"
                );
                item.thumb_path = None;
            } else {
                item.thumb_path = make_image_thumb(&item.path, allow_thumb).await;
            }
        }
    }
    if let Some(reservation) = thumb_reservation.as_mut() {
        let actual: u64 = out
            .items
            .iter()
            .filter_map(|item| item.thumb_path.as_ref())
            .filter_map(|path| std::fs::metadata(path).ok())
            .map(|meta| meta.len())
            .sum();
        reservation.commit(actual);
    }

    out
}

#[allow(clippy::too_many_arguments)]
async fn download_one(
    state: &AppState,
    url: &str,
    kind: &MediaKind,
    mime: &str,
    outbound: &std::path::Path,
    allow_trusted_private: bool,
    trusted_origin: Option<&str>,
    download_cap: u64,
) -> anyhow::Result<DownloadOutcome> {
    let host_sem = state.host_download_semaphore(url).await;
    let _host_permit = match host_sem.acquire().await {
        Ok(p) => p,
        Err(_) => anyhow::bail!("host download semaphore closed"),
    };

    let mut reservation = match state
        .media_budget
        .reserve(
            &state.config.media_dir,
            state.config.media_max_bytes(),
            download_cap,
        )
        .await
    {
        Some(r) => r,
        None if state.media_budget.scan_failed() => {
            anyhow::bail!("media budget scan failed; deferring download");
        }
        None => return Ok(DownloadOutcome::QuotaSkipped),
    };
    let cap = reservation.granted();

    const ATTEMPTS: u32 = 3;
    let mut result: anyhow::Result<RawOutcome> = Err(anyhow::anyhow!("download not attempted"));
    for attempt in 0..ATTEMPTS {
        let tmp_path = outbound.join(format!(".tmp_{}", uuid::Uuid::new_v4()));
        let tmp = tmp_path.clone();
        result = async {
            let mut resp = crate::httpfollow::get_follow_redirects(
                state,
                url,
                crate::httpfollow::HopPolicy::Trusted {
                    allow: allow_trusted_private,
                    origin: trusted_origin,
                },
                "media",
                crate::httpfollow::RedirectPolicy::Follow(crate::httpfollow::MAX_REDIRECTS),
                |client, cur_url, _hop| {
                    let mut req = client
                        .get(cur_url)
                        .timeout(std::time::Duration::from_secs(300))
                        .header(reqwest::header::ACCEPT, media_accept(*kind));
                    if let Some(referer) = referer_for(url) {
                        req = req.header("Referer", referer);
                    }
                    req
                },
            )
            .await?;
            if !resp.status().is_success() {
                anyhow::bail!("HTTP {}", resp.status());
            }
            let partial_grant = cap < download_cap;
            if let Some(len) = resp.content_length() {
                if len > download_cap {
                    return Ok(RawOutcome::Oversized { size: Some(len) });
                }
                if partial_grant && len > cap {
                    return Ok(RawOutcome::QuotaSkipped);
                }
            }
            use tokio::io::AsyncWriteExt;
            let mut file = tokio::fs::File::create(&tmp).await?;
            let mut hasher = Sha256::new();
            let mut written: u64 = 0;
            while let Some(chunk) = resp.chunk().await? {
                hasher.update(&chunk);
                file.write_all(&chunk).await?;
                written += chunk.len() as u64;
                if written > cap {
                    drop(file);
                    let _ = tokio::fs::remove_file(&tmp).await;
                    if partial_grant {
                        return Ok(RawOutcome::QuotaSkipped);
                    }
                    return Ok(RawOutcome::Oversized { size: None });
                }
            }
            if written == 0 {
                drop(file);
                let _ = tokio::fs::remove_file(&tmp).await;
                return Ok(RawOutcome::Empty);
            }
            file.flush().await?;
            drop(file);
            let content_hash = hasher
                .finalize()
                .iter()
                .map(|b| format!("{:02x}", b))
                .collect::<String>();
            Ok(RawOutcome::File {
                path: tmp,
                size: written,
                content_hash,
            })
        }
        .await;

        match &result {
            Ok(_) => break,
            Err(e) => {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                let es = format!("{:#}", e);
                let is_http_5xx = es.starts_with("HTTP 5");
                let typed_transient = e
                    .chain()
                    .find_map(|cause| cause.downcast_ref::<reqwest::Error>())
                    .map(|re| re.is_timeout() || re.is_connect() || re.is_body() || re.is_decode())
                    .unwrap_or(false);
                let is_dns_blip = es.contains("dns resolve failed");
                let transient = is_http_5xx || typed_transient || is_dns_blip;
                if !transient || attempt + 1 == ATTEMPTS {
                    break;
                }
                tracing::debug!(url = %url, attempt = attempt, error = %es, "media download transient error, retrying");
                let delay = if is_http_5xx { 5 } else { 2 };
                tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
            }
        }
    }
    let (mut tmp_path, mut size, content_hash) = match result? {
        RawOutcome::File {
            path,
            size,
            content_hash,
        } => (path, size, content_hash),
        RawOutcome::Oversized { size } => return Ok(DownloadOutcome::Oversized { size }),
        RawOutcome::QuotaSkipped => return Ok(DownloadOutcome::QuotaSkipped),
        RawOutcome::Empty => return Ok(DownloadOutcome::Empty),
    };

    let mut ext = kind.ext(mime, url);
    if *kind == MediaKind::Image {
        let Some(detected) = sniff_image_ext(&tmp_path) else {
            warn!(url = %url, "image content is not a recognized image format, dropping");
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Ok(DownloadOutcome::InvalidContent);
        };
        if detected != ext.as_str() {
            tracing::debug!(
                url = %url,
                url_ext = %ext,
                sniffed_ext = detected,
                "image extension overridden by magic-byte sniff"
            );
        }
        ext = detected.to_string();
    } else if *kind == MediaKind::Video && sniff_video_container(&tmp_path).is_none() {
        warn!(url = %url, "video content is not a recognized container, dropping");
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Ok(DownloadOutcome::InvalidContent);
    } else if *kind == MediaKind::Other && file_starts_like_html(&tmp_path).await {
        warn!(url = %url, "document/audio content looks like an HTML page, dropping");
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Ok(DownloadOutcome::InvalidContent);
    }
    if *kind == MediaKind::Image {
        if let Some((png_path, png_size)) =
            convert_image_to_png(&tmp_path, &ext, cap, outbound).await
        {
            tmp_path = png_path;
            ext = "png".to_string();
            size = png_size;
        }
    }
    let name = format!(
        "{}_{}.{}{}",
        Timestamp::now()
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .strftime("%H%M%S%N"),
        uuid::Uuid::new_v4(),
        ext,
        STORAGE_SUFFIX
    );
    let path = outbound.join(&name);
    if let Err(e) = std::fs::rename(&tmp_path, &path) {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(e.into());
    }
    reservation.commit(size);

    let (width, height) = if *kind == MediaKind::Image {
        match imagesize::size(&path) {
            Ok(dim) => (dim.width as u32, dim.height as u32),
            Err(e) => {
                warn!(
                    file = %path.file_name().unwrap_or_default().to_string_lossy(),
                    error = %e,
                    "image probe failed; dimension-based photo/document rules and thumbnails are skipped"
                );
                (0, 0)
            }
        }
    } else {
        (0, 0)
    };

    let is_gif = *kind == MediaKind::Image && sniff_gif(&path);

    Ok(DownloadOutcome::Item(MediaItem {
        path,
        kind: *kind,
        width,
        height,
        size,
        is_gif,
        thumb_path: None,
        duration_secs: None,
        content_hash,
        is_retweet: false,
    }))
}

pub fn logical_file_name(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    name.strip_suffix(STORAGE_SUFFIX)
        .unwrap_or(name)
        .to_string()
}

fn logical_extension(path: &Path) -> Option<String> {
    let name = logical_file_name(path);
    Path::new(&name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
}

// sendPhoto rejects .webp/.bmp with PHOTO_EXT_INVALID; those formats must use the document path.
pub fn photo_format_compatible(path: &std::path::Path) -> bool {
    matches!(
        logical_extension(path).as_deref(),
        Some("jpg") | Some("jpeg") | Some("png")
    )
}

// Telegram rejects WebP documents in rich <tg-document> blocks (400 RICH_MESSAGE_DOCUMENT_INVALID,
// sticker classification); only photo-compatible image formats may enter the rich media array.
pub fn rich_image_doc_eligible(path: &std::path::Path) -> bool {
    photo_format_compatible(path)
}

fn image_transcode_demuxer(ext: &str) -> Option<&'static str> {
    match ext {
        "webp" => Some("webp_pipe"),
        "bmp" => Some("bmp_pipe"),
        "tiff" => Some("tiff_pipe"),
        "svg" => Some("svg_pipe"),
        "avif" | "heic" => Some("mov"),
        _ => None,
    }
}

fn image_photo_convertible(
    ext: &str,
    animated: bool,
    width: u32,
    height: u32,
    aspect_threshold: f64,
) -> bool {
    image_transcode_demuxer(ext).is_some()
        && !animated
        && width > 0
        && height > 0
        && !image_goes_to_doc(0, width, height, aspect_threshold)
}

fn find_svg_root_tag(text: &str) -> Option<&str> {
    let mut search = 0;
    while let Some(rel) = text[search..].find("<svg") {
        let start = search + rel;
        let rest = &text[start..];
        let after = rest[4..].chars().next();
        if matches!(after, Some(c) if c.is_whitespace() || c == '>') {
            let mut quote: Option<char> = None;
            for (i, c) in rest.char_indices() {
                match quote {
                    Some(q) => {
                        if c == q {
                            quote = None;
                        }
                    }
                    None => match c {
                        '"' | '\'' => quote = Some(c),
                        '>' => return Some(&rest[..=i]),
                        _ => {}
                    },
                }
            }
            return None;
        }
        search = start + 4;
    }
    None
}

fn svg_tag_size(tag: &str) -> Option<(u32, u32)> {
    let mut width: Option<f64> = None;
    let mut height: Option<f64> = None;
    for caps in RE_SVG_DIM.captures_iter(tag) {
        let value: f64 = caps[2].parse().ok()?;
        if caps[1].eq_ignore_ascii_case("width") {
            if width.is_none() {
                width = Some(value);
            }
        } else if height.is_none() {
            height = Some(value);
        }
    }
    let (w, h) = match (width, height) {
        (Some(w), Some(h)) => (w, h),
        _ => {
            let caps = RE_SVG_VIEWBOX.captures(tag)?;
            (caps[1].parse::<f64>().ok()?, caps[2].parse::<f64>().ok()?)
        }
    };
    if !(w > 0.0 && h > 0.0) {
        return None;
    }
    let (w, h) = (w.ceil() as u32, h.ceil() as u32);
    if w == 0 || h == 0 {
        return None;
    }
    Some((w, h))
}

fn svg_intrinsic_size(path: &std::path::Path) -> Option<(u32, u32)> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 16384];
    let n = f.read(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf[..n]);
    svg_tag_size(find_svg_root_tag(&text)?)
}

async fn convert_image_to_png(
    path: &std::path::Path,
    ext: &str,
    cap: u64,
    outbound: &std::path::Path,
) -> Option<(PathBuf, u64)> {
    let demuxer = image_transcode_demuxer(ext)?;
    let animated = sniff_image_animated(path, ext);
    let (width, height) = if ext == "svg" {
        svg_intrinsic_size(path).unwrap_or((0, 0))
    } else {
        match imagesize::size(path) {
            Ok(dim) => (dim.width as u32, dim.height as u32),
            Err(_) => (0, 0),
        }
    };
    if !image_photo_convertible(
        ext,
        animated,
        width,
        height,
        crate::config::LONG_IMAGE_ASPECT_RATIO,
    ) {
        return None;
    }
    let tmp = outbound.join(format!(".tmp_{}.png", uuid::Uuid::new_v4()));
    let mut cmd = tokio::process::Command::new("ffmpeg");
    cmd.arg("-y")
        .args(["-nostdin", "-v", "error"])
        .args(["-protocol_whitelist", "pipe,file"]);
    if ext == "svg" {
        let width = width.to_string();
        let height = height.to_string();
        cmd.args(["-width", &width, "-height", &height, "-keep_ar", "0"]);
    }
    cmd.args(["-f", demuxer, "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-c:v", "png", "-f", "image2"])
        .arg(&tmp);
    let ok = run_tool_with_timeout("ffmpeg", cmd)
        .await
        .map(|o| o.status.success())
        .unwrap_or(false);
    let png_size = match tokio::fs::metadata(&tmp).await {
        Ok(meta) if ok && meta.len() > 0 && meta.len() <= MAX_PHOTO_BYTES && meta.len() <= cap => {
            meta.len()
        }
        _ => {
            let _ = tokio::fs::remove_file(&tmp).await;
            return None;
        }
    };
    if let Err(e) = tokio::fs::remove_file(path).await {
        debug!(path = %path.display(), error = %e, "image conversion source cleanup failed; keeping original");
        let _ = tokio::fs::remove_file(&tmp).await;
        return None;
    }
    Some((tmp, png_size))
}

// vaegram names a photo upload from the path basename, so photos travel as bytes under the logical name.
pub async fn read_photo_upload(path: &std::path::Path) -> std::io::Result<(String, Vec<u8>)> {
    let name = logical_file_name(path);
    let bytes = tokio::fs::read(path).await?;
    Ok((name, bytes))
}

pub const MAX_THUMB_PIXELS: u64 = 40_000_000;

pub fn thumb_pixels_allowed(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && (width as u64).saturating_mul(height as u64) <= MAX_THUMB_PIXELS
}

pub fn clamp_duration(secs: u32) -> i32 {
    secs.min(65535) as i32
}

pub fn image_goes_to_doc(size: u64, width: u32, height: u32, aspect_threshold: f64) -> bool {
    if size > MAX_PHOTO_BYTES {
        return true;
    }
    if width.saturating_add(height) > 10000 {
        return true;
    }
    if width > 0 && height > 0 {
        let ratio = (height as f64) / (width as f64);
        if ratio > aspect_threshold {
            return true;
        }
        let longest = width.max(height);
        if longest > 1280 && !(0.25..=4.0).contains(&ratio) {
            return true;
        }
    }
    false
}

// Single source for the document decision; gif-specific routing stays in the callers.
pub fn image_sends_as_document(item: &MediaItem, aspect_threshold: f64) -> bool {
    item.kind == MediaKind::Image
        && ((!item.is_gif && !photo_format_compatible(&item.path))
            || image_goes_to_doc(item.size, item.width, item.height, aspect_threshold))
}

async fn wait_tool_output(
    tool: &str,
    child: tokio::process::Child,
) -> Option<std::process::Output> {
    let result =
        tokio::time::timeout(std::time::Duration::from_secs(30), child.wait_with_output()).await;
    match result {
        Ok(Ok(o)) => Some(o),
        Ok(Err(e)) => {
            tracing::warn!(tool = tool, error = %e, "media tool wait failed");
            None
        }
        Err(_) => {
            tracing::warn!(tool = tool, "media tool timed out after 30s");
            None
        }
    }
}

async fn run_tool_with_timeout(
    tool: &str,
    mut cmd: tokio::process::Command,
) -> Option<std::process::Output> {
    cmd.kill_on_drop(true);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            tracing::warn!(tool = tool, error = %e, "media tool spawn failed (missing binary?)");
            return None;
        }
    };
    wait_tool_output(tool, child).await
}

async fn run_tool_with_stdin_timeout(
    tool: &str,
    mut cmd: tokio::process::Command,
    input: &Path,
) -> Option<std::process::Output> {
    cmd.kill_on_drop(true);
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            tracing::warn!(tool = tool, error = %e, "media tool spawn failed (missing binary?)");
            return None;
        }
    };
    let mut stdin = child.stdin.take()?;
    let input = input.to_path_buf();
    let writer = tokio::spawn(async move {
        let mut file = tokio::fs::File::open(&input).await?;
        tokio::io::copy(&mut file, &mut stdin).await?;
        Ok::<(), std::io::Error>(())
    });
    let out = wait_tool_output(tool, child).await;
    let _ = writer.await;
    out
}

fn stored_thumb_path(path: &Path) -> PathBuf {
    let thumb = path.with_extension("thumb.jpg");
    let mut name = thumb
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(STORAGE_SUFFIX);
    thumb.with_file_name(name)
}

async fn grab_thumb(
    path: &std::path::Path,
    ss: Option<&str>,
    thumb: &std::path::Path,
    input_format: &str,
) -> bool {
    const ATTEMPTS: [(&str, &str); 2] = [
        ("scale=320:320:force_original_aspect_ratio=decrease", "4"),
        ("scale=256:256:force_original_aspect_ratio=decrease", "8"),
    ];
    for (scale, quality) in ATTEMPTS {
        let mut cmd = tokio::process::Command::new("ffmpeg");
        cmd.arg("-y")
            .args(["-nostdin", "-v", "error"])
            .args(["-protocol_whitelist", "pipe"])
            .args(["-f", input_format]);
        if let Some(s) = ss {
            cmd.args(["-ss", s]);
        }
        cmd.arg("-i")
            .arg("pipe:0")
            .args(["-frames:v", "1", "-q:v", quality, "-vf", scale])
            .args(["-f", "image2", "-c:v", "mjpeg"])
            .arg(thumb);
        let ok = run_tool_with_stdin_timeout("ffmpeg", cmd, path)
            .await
            .map(|o| o.status.success())
            .unwrap_or(false);
        if ok {
            if let Ok(meta) = std::fs::metadata(thumb) {
                if meta.len() > 0 && meta.len() <= MAX_THUMB_BYTES {
                    return true;
                }
            }
        }
        let _ = tokio::fs::remove_file(thumb).await;
    }
    false
}

async fn make_image_thumb(path: &std::path::Path, allow_thumb: bool) -> Option<PathBuf> {
    if !allow_thumb {
        return None;
    }
    let thumb = stored_thumb_path(path);
    if grab_thumb(path, None, &thumb, "image2pipe").await {
        Some(thumb)
    } else {
        None
    }
}

async fn probe_video_meta(
    path: &std::path::Path,
    allow_thumb: bool,
) -> (Option<PathBuf>, Option<u32>) {
    // ffmpeg/ffprobe get data on stdin with a pinned demuxer; never expose the file protocol.
    let Some(input_format) = sniff_video_container(path) else {
        return (None, None);
    };
    let mut probe_cmd = tokio::process::Command::new("ffprobe");
    probe_cmd
        .args(["-v", "error"])
        .args(["-protocol_whitelist", "pipe"])
        .args(["-f", input_format])
        .args(["-show_entries", "format=duration", "-of", "csv=p=0"])
        .arg("pipe:0");
    let duration_secs = run_tool_with_stdin_timeout("ffprobe", probe_cmd, path)
        .await
        .filter(|o| o.status.success())
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .parse::<f64>()
                .ok()
        })
        .map(|d| d.round() as u32);

    if !allow_thumb {
        return (None, duration_secs);
    }
    let thumb = stored_thumb_path(path);
    let mut made = false;
    for ss in ["1", "0"] {
        if grab_thumb(path, Some(ss), &thumb, input_format).await {
            made = true;
            break;
        }
    }

    (if made { Some(thumb) } else { None }, duration_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry_with_body(body_html: &str) -> Entry {
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>t</title>
<item><title>t</title><link>https://weibo.com/1/abc</link>
<description><![CDATA[{}]]></description>
</item></channel></rss>"#,
            body_html
        );
        let feed = feed_rs::parser::parse(xml.as_bytes()).unwrap();
        feed.entries.into_iter().next().unwrap()
    }

    #[test]
    fn url_icon_img_not_extracted_as_media() {
        let body = r#"正文<img src="https://tvax1.sinaimg.cn/large/abc.jpg" referrerpolicy="no-referrer"><a href="https://card.weibo.com/article/m/show/id/12345"><span class="url-icon"><img src="https://h5.sinaimg.cn/upload/article_icon.png"></span><span class="surl-text">文章标题</span></a>"#;
        let entry = entry_with_body(body);
        let urls = extract_media_urls(&entry, None);
        assert_eq!(
            urls.len(),
            1,
            "expected only the real photo, got: {:?}",
            urls
        );
        assert!(urls[0].0.contains("tvax1.sinaimg.cn"));
    }

    #[test]
    fn video_card_icon_not_extracted() {
        let body = r#"文字<a href="https://video.weibo.com/show?fid=1034:1"><span class="url-icon"><img src="https://h5.sinaimg.cn/video_icon.png"></span><span class="surl-text">微博视频</span></a><img src="https://tvax2.sinaimg.cn/large/real.jpg">"#;
        let entry = entry_with_body(body);
        let urls = extract_media_urls(&entry, None);
        assert_eq!(
            urls.len(),
            1,
            "expected only the real photo, got: {:?}",
            urls
        );
        assert!(urls[0].0.contains("tvax2.sinaimg.cn"));
    }

    #[test]
    fn video_posters_follow_source_priority_and_preserve_order() {
        let body = concat!(
            r#"<video src="https://cdn.example.com/a.mp4" poster="https://cdn.example.com/p1.jpg"></video>"#,
            r#"<video src="https://cdn.example.com/a.mp4" poster="https://cdn.example.com/p2.jpg"></video>"#,
            r#"<video src="https://cdn.example.com/a.mp4"></video>"#,
            r#"<video poster="https://cdn.example.com/p3.jpg"><source src="https://cdn.example.com/b.mp4"></video>"#,
        );
        let entry = entry_with_body(body);
        let posters = extract_video_posters(&entry);
        assert_eq!(
            posters,
            vec![
                (
                    "https://cdn.example.com/a.mp4".into(),
                    "https://cdn.example.com/p1.jpg".into()
                ),
                (
                    "https://cdn.example.com/a.mp4".into(),
                    "https://cdn.example.com/p2.jpg".into()
                ),
                (
                    "https://cdn.example.com/b.mp4".into(),
                    "https://cdn.example.com/p3.jpg".into()
                ),
            ]
        );
        let map: std::collections::HashMap<_, _> = posters.into_iter().collect();
        assert_eq!(
            map.get("https://cdn.example.com/a.mp4").map(String::as_str),
            Some("https://cdn.example.com/p2.jpg")
        );
    }

    #[test]
    fn non_video_redirect_anchor_keeps_inner_image() {
        let body = r#"<a href="https://example.com/redirect?u=https://weibo.com/tv/show/1034:1"><img src="https://cdn.example.com/real.jpg"></a>"#;
        let entry = entry_with_body(body);
        let urls = extract_media_urls(&entry, None);
        assert_eq!(urls.len(), 1, "expected wrapped image, got: {:?}", urls);
        assert_eq!(urls[0].0, "https://cdn.example.com/real.jpg");
    }

    #[test]
    fn image_anchor_keeps_inner_img() {
        let body = r#"<a href="https://cdn.example.com/full.jpg"><img src="https://cdn.example.com/thumb.jpg"></a>"#;
        let entry = entry_with_body(body);
        let urls = extract_media_urls(&entry, None);
        assert_eq!(
            urls.len(),
            1,
            "expected the thumbnail image, got: {:?}",
            urls
        );
        assert_eq!(urls[0].0, "https://cdn.example.com/thumb.jpg");
    }

    #[test]
    fn image_anchor_without_img_produces_no_media() {
        let body = r#"<a href="https://cdn.example.com/full.jpg">查看图片</a>"#;
        let entry = entry_with_body(body);
        let urls = extract_media_urls(&entry, None);
        assert!(urls.is_empty(), "got: {:?}", urls);
    }

    #[test]
    fn duplicate_img_in_anchor_is_deduped() {
        let body = r#"<a href="https://cdn.example.com/full.jpg"><img src="https://cdn.example.com/pic.jpg"></a><img src="https://cdn.example.com/pic.jpg">"#;
        let entry = entry_with_body(body);
        let urls = extract_media_urls(&entry, None);
        assert_eq!(
            urls.len(),
            1,
            "same URL must be extracted once, got: {:?}",
            urls
        );
    }

    #[test]
    fn normal_images_still_extracted() {
        let body = r#"<img src="https://tvax1.sinaimg.cn/large/a.jpg"><img src="https://tvax2.sinaimg.cn/large/b.jpg">"#;
        let entry = entry_with_body(body);
        let urls = extract_media_urls(&entry, None);
        assert_eq!(urls.len(), 2);
    }

    #[test]
    fn uppercase_media_tags_and_attributes_are_extracted() {
        let body = concat!(
            r#"<VIDEO POSTER="https://cdn.example.com/p.jpg"><SOURCE SRC="https://cdn.example.com/v.mp4"></VIDEO>"#,
            r#"<IMG DATA-SRC="https://cdn.example.com/d.jpg">"#,
            r#"<IMG SRC="https://cdn.example.com/s.jpg">"#,
        );
        let entry = entry_with_body(body);
        let urls: Vec<String> = extract_media_urls(&entry, None)
            .into_iter()
            .map(|candidate| candidate.0)
            .collect();
        assert_eq!(
            urls,
            vec![
                "https://cdn.example.com/v.mp4",
                "https://cdn.example.com/d.jpg",
                "https://cdn.example.com/s.jpg",
            ]
        );
        assert_eq!(
            extract_video_posters(&entry),
            vec![(
                "https://cdn.example.com/v.mp4".to_string(),
                "https://cdn.example.com/p.jpg".to_string(),
            )]
        );
    }

    #[test]
    fn data_uri_placeholder_does_not_become_media_candidate() {
        let body = r#"<img src="data:image/svg+xml,%3Csvg%3E" data-src="https://tvax1.sinaimg.cn/large/real.jpg">"#;
        let entry = entry_with_body(body);
        let urls = extract_media_urls(&entry, None);
        assert_eq!(urls.len(), 1);
        assert!(urls[0].0.contains("tvax1.sinaimg.cn/large/real.jpg"));

        let only_data = entry_with_body(r#"<img src="data:image/png;base64,AAAA">"#);
        assert!(extract_media_urls(&only_data, None).is_empty());
    }

    #[test]
    fn placeholder_default_pic_in_file_name_skipped() {
        let body = r#"<figure><img src="https://img.huxiucdn.com/article/article_default_picpath_v1.png?imageView2/1/w/1440/h/810/|imageMogr2/strip/interlace/1/quality/85/format/png"></figure><img src="https://img.huxiucdn.com/article/content/26-12-18/be0d2d53.png"><img src="https://cdn.example.com/placeholder.png"><img src="https://cdn.example.com/default_cover.jpg">"#;
        let entry = entry_with_body(body);
        let urls = extract_media_urls(&entry, None);
        assert_eq!(
            urls.len(),
            1,
            "expected only the real photo, got: {:?}",
            urls
        );
        assert!(urls[0].0.contains("be0d2d53.png"), "got: {:?}", urls);
    }

    #[test]
    fn placeholder_matching_uses_file_name_only() {
        assert!(is_placeholder_image(
            "https://img.huxiucdn.com/article/article_default_picpath_v1.png?imageView2/1/w/1440/h/810/"
        ));
        assert!(is_placeholder_image(
            "https://cdn.example.com/a/placeholder.png"
        ));
        assert!(is_placeholder_image(
            "https://cdn.example.com/a/default_cover.jpg"
        ));
        assert!(!is_placeholder_image(
            "https://cdn.example.com/placeholder/real.png"
        ));
        assert!(!is_placeholder_image(
            "https://cdn.example.com/real.png?label=placeholder"
        ));
    }

    #[test]
    fn video_src_attribute_extracted() {
        let body = r#"文字<video src="https://f.video.weibocdn.com/bs/abc.mp4"></video>"#;
        let entry = entry_with_body(body);
        let urls = extract_media_urls(&entry, None);
        assert_eq!(urls.len(), 1, "expected the video, got: {:?}", urls);
        assert!(urls[0].0.contains("weibocdn.com"), "got: {:?}", urls);
    }

    #[test]
    fn media_accept_is_browser_like_per_kind() {
        let img = media_accept(MediaKind::Image);
        assert!(img.starts_with("image/"));
        assert!(img.contains("image/*"));
        let video = media_accept(MediaKind::Video);
        assert!(video.starts_with("video/"));
        assert!(video.contains("video/*"));
        assert_eq!(media_accept(MediaKind::Other), "*/*");
    }

    #[test]
    fn photo_format_compatibility_matches_telegram() {
        assert!(photo_format_compatible(std::path::Path::new("a.jpg")));
        assert!(photo_format_compatible(std::path::Path::new("a.JPEG")));
        assert!(photo_format_compatible(std::path::Path::new("a.png")));
        assert!(!photo_format_compatible(std::path::Path::new("a.webp")));
        assert!(!photo_format_compatible(std::path::Path::new("a.WEBP")));
        assert!(!photo_format_compatible(std::path::Path::new("a.bmp")));
        assert!(!photo_format_compatible(std::path::Path::new("a.BMP")));
        assert!(!photo_format_compatible(std::path::Path::new("a.gif")));
        assert!(!photo_format_compatible(std::path::Path::new("a.avif")));
        assert!(!photo_format_compatible(std::path::Path::new("a.svg")));
        assert!(!photo_format_compatible(std::path::Path::new("a.heic")));
        assert!(!photo_format_compatible(std::path::Path::new("a.tiff")));
        assert!(!photo_format_compatible(std::path::Path::new("a")));
        assert!(photo_format_compatible(std::path::Path::new("a.jpg.tgsr")));
        assert!(photo_format_compatible(std::path::Path::new("a.JPEG.tgsr")));
        assert!(photo_format_compatible(std::path::Path::new("a.png.tgsr")));
        assert!(!photo_format_compatible(std::path::Path::new(
            "a.webp.tgsr"
        )));
        assert!(!photo_format_compatible(std::path::Path::new("a.bmp.tgsr")));
        assert!(!photo_format_compatible(std::path::Path::new("a.gif.tgsr")));
        assert!(!photo_format_compatible(std::path::Path::new(
            "a.avif.tgsr"
        )));
        assert!(!photo_format_compatible(std::path::Path::new(
            "a.heic.tgsr"
        )));
        assert!(!photo_format_compatible(std::path::Path::new(
            "a.tiff.tgsr"
        )));
    }

    #[test]
    fn logical_file_name_strips_storage_suffix_once() {
        assert_eq!(
            logical_file_name(std::path::Path::new("a.jpg.tgsr")),
            "a.jpg"
        );
        assert_eq!(logical_file_name(std::path::Path::new("a.jpg")), "a.jpg");
        assert_eq!(
            logical_file_name(std::path::Path::new("a.tgsr.tgsr")),
            "a.tgsr"
        );
        assert_eq!(logical_file_name(std::path::Path::new("a")), "a");
    }

    #[tokio::test]
    async fn read_photo_upload_returns_logical_name_and_bytes() {
        let path =
            std::env::temp_dir().join(format!("tgsrssr_upload_{}.png.tgsr", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"png-bytes").unwrap();
        let (name, bytes) = read_photo_upload(&path).await.unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(name, logical_file_name(&path));
        assert!(!name.ends_with(".tgsr"));
        assert_eq!(bytes, b"png-bytes");
    }

    #[test]
    fn stored_thumb_path_keeps_logical_jpeg_name() {
        assert_eq!(
            stored_thumb_path(std::path::Path::new("/m/a.jpg.tgsr")),
            std::path::PathBuf::from("/m/a.jpg.thumb.jpg.tgsr")
        );
        assert_eq!(
            stored_thumb_path(std::path::Path::new("/m/a.jpg")),
            std::path::PathBuf::from("/m/a.thumb.jpg.tgsr")
        );
    }

    #[test]
    fn image_size_reads_storage_suffixed_files() {
        const PNG_1X1: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x04, 0x00, 0x00,
            0x00, 0xB5, 0x1C, 0x0C, 0x02, 0x00, 0x00, 0x00, 0x0B, 0x49, 0x44, 0x41, 0x54, 0x78,
            0xDA, 0x63, 0xFC, 0xFF, 0x1F, 0x00, 0x02, 0xEB, 0x01, 0xF5, 0x8F, 0x59, 0x97, 0x5B,
            0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let path =
            std::env::temp_dir().join(format!("tgsrssr_size_{}.png.tgsr", uuid::Uuid::new_v4()));
        std::fs::write(&path, PNG_1X1).unwrap();
        let size =
            imagesize::size(&path).expect("imagesize should read content regardless of suffix");
        assert_eq!((size.width, size.height), (1, 1));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn video_owner_mid_is_extracted() {
        let body = r#"<video src="https://f.video.weibocdn.com/a.mp4" data-weibo-mid="1234567890"></video>"#;
        let entry = entry_with_body(body);
        let urls = extract_media_urls(&entry, None);
        assert_eq!(urls.len(), 1);
        assert_eq!(urls[0].4.as_deref(), Some("1234567890"));
        let entry = entry_with_body(r#"<video src="https://f.video.weibocdn.com/b.mp4"></video>"#);
        let urls = extract_media_urls(&entry, None);
        assert!(urls[0].4.is_none());
    }

    #[test]
    fn retweet_inline_image_flagged() {
        let body = r#"<img src="https://tvax1.sinaimg.cn/large/normal.jpg">"#;
        let entry = entry_with_body(body);
        let meta = crate::entrymeta::EntryMeta {
            prerendered_html: false,
            poll: None,
            retweet_images: vec!["https://wx2.sinaimg.cn/large/abc.jpg".to_string()],
        };
        let urls = extract_media_urls(&entry, Some(&meta));
        assert_eq!(urls.len(), 2);
        assert!(
            !urls
                .iter()
                .any(|(u, _, _, rt, _)| u.contains("tvax1") && *rt),
            "normal image should not be flagged"
        );
        assert!(
            urls.iter().any(|(u, _, _, rt, _)| u.contains("wx2") && *rt),
            "retweet image should be flagged"
        );
    }

    #[test]
    fn retweet_image_dedup_with_body() {
        let body = r#"<img src="https://wx2.sinaimg.cn/large/abc.jpg">"#;
        let entry = entry_with_body(body);
        let meta = crate::entrymeta::EntryMeta {
            prerendered_html: false,
            poll: None,
            retweet_images: vec!["https://wx2.sinaimg.cn/large/abc.jpg".to_string()],
        };
        let urls = extract_media_urls(&entry, Some(&meta));
        assert_eq!(
            urls.len(),
            1,
            "same URL in body and meta should dedup, got: {:?}",
            urls
        );
    }

    #[test]
    fn thumbnail_decode_is_bounded_by_pixel_count() {
        assert!(thumb_pixels_allowed(4000, 3000));
        assert!(thumb_pixels_allowed(8000, 5000));
        assert!(!thumb_pixels_allowed(8001, 5000));
        assert!(!thumb_pixels_allowed(30000, 30000));
        assert!(!thumb_pixels_allowed(0, 0));
    }

    #[test]
    fn goes_to_doc_oversized_file() {
        assert!(image_goes_to_doc(MAX_PHOTO_BYTES + 1, 800, 600, 8.0));
    }

    #[test]
    fn goes_to_doc_dimension_sum() {
        assert!(image_goes_to_doc(1024, 6000, 5000, 8.0));
    }

    #[test]
    fn goes_to_doc_huge_dimensions_do_not_overflow() {
        assert!(image_goes_to_doc(1024, u32::MAX, 1, 8.0));
        assert!(image_goes_to_doc(1024, 1, u32::MAX, 8.0));
        assert!(image_goes_to_doc(1024, u32::MAX, u32::MAX, 8.0));
    }

    #[test]
    fn clamp_duration_caps_at_telegram_limit() {
        assert_eq!(clamp_duration(0), 0);
        assert_eq!(clamp_duration(61), 61);
        assert_eq!(clamp_duration(65535), 65535);
        assert_eq!(clamp_duration(65536), 65535);
        assert_eq!(clamp_duration(u32::MAX), 65535);
    }

    #[test]
    fn goes_to_doc_extreme_aspect() {
        assert!(image_goes_to_doc(1024, 100, 900, 8.0));
    }

    #[test]
    fn goes_to_doc_tall_image_over_1280() {
        assert!(image_goes_to_doc(1024 * 1024, 1080, 5000, 8.0));
        assert!(image_goes_to_doc(1024 * 1024, 5000, 1080, 8.0));
    }

    #[test]
    fn stays_photo_normal_large_image() {
        assert!(!image_goes_to_doc(1024 * 1024, 2000, 1125, 8.0));
        assert!(!image_goes_to_doc(1024 * 1024, 1600, 1200, 8.0));
    }

    #[test]
    fn stays_photo_small_or_borderline() {
        assert!(!image_goes_to_doc(1024, 1280, 400, 8.0));
        assert!(!image_goes_to_doc(1024 * 1024, 1000, 4000, 8.0));
        assert!(!image_goes_to_doc(1024 * 1024, 1000, 3000, 8.0));
        assert!(!image_goes_to_doc(1024, 0, 0, 8.0));
    }

    #[test]
    fn single_mode_skips_other_and_detectable_gif() {
        assert!(single_mode_skips(
            &MediaKind::Other,
            "audio/mpeg",
            "https://cdn.example.com/a.mp3"
        ));
        assert!(single_mode_skips(
            &MediaKind::Other,
            "",
            "https://cdn.example.com/doc.pdf"
        ));
        assert!(single_mode_skips(
            &MediaKind::Image,
            "image/gif",
            "https://cdn.example.com/x"
        ));
        assert!(single_mode_skips(
            &MediaKind::Image,
            "image/unknown",
            "https://cdn.example.com/x.gif"
        ));
        assert!(single_mode_skips(
            &MediaKind::Image,
            "image/unknown",
            "https://cdn.example.com/x.gif?width=800"
        ));
        assert!(!single_mode_skips(
            &MediaKind::Image,
            "image/unknown",
            "https://cdn.example.com/x.png"
        ));
        assert!(!single_mode_skips(
            &MediaKind::Video,
            "video/mp4",
            "https://cdn.example.com/v.mp4"
        ));
        assert!(!single_mode_skips(
            &MediaKind::Image,
            "image/unknown",
            "https://cdn.example.com/img/abcdef"
        ));
    }

    #[test]
    fn looks_like_gif_matches_post_download_precedence() {
        assert!(looks_like_gif("image/gif", "https://e/x"));
        assert!(looks_like_gif("image/unknown", "https://e/X.GIF"));
        assert!(looks_like_gif("image/unknown", "https://e/anim.gif#frame"));
        assert!(!looks_like_gif("image/gif/", "https://e/x"));
        assert!(!looks_like_gif("image/png", "https://e/x.gifv"));
    }

    #[test]
    fn media_kind_ignores_url_fragment() {
        assert_eq!(
            MediaKind::from_mime_or_ext("", "https://e/clip.mp4#t=0.5"),
            MediaKind::Video
        );
        assert_eq!(
            MediaKind::from_mime_or_ext("image/unknown", "https://e/pic.webp#x"),
            MediaKind::Image
        );
    }

    #[test]
    fn sniff_gif_still_detects_magic_header_after_download() {
        let path = std::env::temp_dir().join(format!("tgsrssr_gif_{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"GIF89a\x01\x00\x00\x00").unwrap();
        assert!(sniff_gif(&path));
        std::fs::write(&path, b"\x89PNG\r\n").unwrap();
        assert!(!sniff_gif(&path));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn ensure_outbound_dir_creates_utc_date_dir() {
        let base = std::env::temp_dir().join(format!("tgsrssr_media_ok_{}", uuid::Uuid::new_v4()));
        let dir = ensure_outbound_dir(&base).expect("temp media dir should be creatable");
        assert!(
            dir.is_dir(),
            "outbound date dir was not created: {}",
            dir.display()
        );
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn ensure_outbound_dir_reports_unusable_media_root() {
        let base = std::env::temp_dir().join(format!("tgsrssr_media_bad_{}", uuid::Uuid::new_v4()));
        std::fs::write(&base, b"not a directory").unwrap();
        assert!(ensure_outbound_dir(&base).is_err());
        std::fs::remove_file(&base).ok();
    }

    #[test]
    fn detect_image_ext_identifies_unsupported_formats() {
        assert_eq!(
            detect_image_ext(b"\0\0\0\x1cftypavif\0\0\0\0"),
            Some("avif")
        );
        assert_eq!(
            detect_image_ext(b"\0\0\0\x1cftypheic\0\0\0\0"),
            Some("heic")
        );
        assert_eq!(detect_image_ext(b"<svg xmlns=\"...\"></svg>"), Some("svg"));
        assert_eq!(
            detect_image_ext(b"<?xml version=\"1.0\"?><svg></svg>"),
            Some("svg")
        );
        assert_eq!(
            detect_image_ext(b"<?xml version=\"1.0\"?><html><svg></svg></html>"),
            None
        );
        assert_eq!(detect_image_ext(b"II*\0rest"), Some("tiff"));
        assert_eq!(detect_image_ext(b"MM\0*rest"), Some("tiff"));
        assert_eq!(detect_image_ext(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("jpg"));
        assert_eq!(detect_image_ext(b"\x89PNG\r\n\x1a\nrest"), Some("png"));
        assert_eq!(detect_image_ext(b"GIF89a..."), Some("gif"));
        assert_eq!(detect_image_ext(b"RIFF\0\0\0\0WEBPVP8 "), Some("webp"));
        assert_eq!(detect_image_ext(b"not an image"), None);
    }

    #[test]
    fn webp_animation_flag_is_read_from_the_vp8x_flags_byte() {
        let mut animated = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0".to_vec();
        animated.push(0x02);
        animated.extend_from_slice(&[0u8; 10]);
        assert!(webp_is_animated(&animated));
        let mut still = animated.clone();
        still[20] = 0x10;
        assert!(!webp_is_animated(&still));
        assert!(!webp_is_animated(b"RIFF\0\0\0\0WEBPVP8 \0\0\0\0"));
        assert!(!webp_is_animated(b"RIFF"));
    }

    #[test]
    fn ftyp_brands_mark_animated_avif_and_heif_sequences() {
        let avis = b"\0\0\0\x18ftypavis\0\0\0\0mif1avis".to_vec();
        assert!(ftyp_has_brand(&avis, b"avis"));
        assert!(image_is_animated("avif", &avis));
        assert!(!image_is_animated(
            "avif",
            b"\0\0\0\x18ftypavif\0\0\0\0avifmif1"
        ));
        assert!(!ftyp_has_brand(
            b"\0\0\0\x18ftypheic\0\0\0\0mif1heic",
            b"avis"
        ));
        assert!(image_is_animated(
            "heic",
            b"\0\0\0\x18ftypmsf1\0\0\0\0msf1heic"
        ));
        assert!(!ftyp_has_brand(b"not-ftyp-xxxx", b"avis"));
        assert!(!ftyp_has_brand(b"", b"avis"));
    }

    #[test]
    fn image_photo_conversion_requires_static_supported_format_within_photo_limits() {
        assert!(image_photo_convertible("webp", false, 1200, 800, 8.0));
        assert!(image_photo_convertible("bmp", false, 1200, 800, 8.0));
        assert!(image_photo_convertible("avif", false, 1200, 800, 8.0));
        assert!(image_photo_convertible("heic", false, 1200, 800, 8.0));
        assert!(image_photo_convertible("tiff", false, 1200, 800, 8.0));
        assert!(image_photo_convertible("svg", false, 1200, 800, 8.0));
        assert!(!image_photo_convertible("jpg", false, 1200, 800, 8.0));
        assert!(!image_photo_convertible("png", false, 1200, 800, 8.0));
        assert!(!image_photo_convertible("gif", false, 1200, 800, 8.0));
        assert!(!image_photo_convertible("webp", true, 1200, 800, 8.0));
        assert!(!image_photo_convertible("webp", false, 1000, 9000, 8.0));
        assert!(!image_photo_convertible("webp", false, 0, 0, 8.0));
    }

    #[test]
    fn svg_intrinsic_size_reads_root_tag_attributes() {
        assert_eq!(
            svg_tag_size(r#"<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="800">"#),
            Some((1200, 800))
        );
        assert_eq!(
            svg_tag_size(r#"<svg width="24px" height='12px' stroke-width="8">"#),
            Some((24, 12))
        );
        assert_eq!(
            svg_tag_size(r#"<svg viewBox="0 0 640 480" width="100%" height="100%">"#),
            Some((640, 480))
        );
        assert_eq!(
            svg_tag_size(r#"<svg viewBox="0,0,64.5,32">"#),
            Some((65, 32))
        );
        assert_eq!(svg_tag_size(r#"<svg width="10%" height="10%">"#), None);
        assert_eq!(svg_tag_size(r#"<svg width="0" height="10">"#), None);
    }

    #[test]
    fn find_svg_root_tag_skips_declarations_and_foreign_svg_words() {
        let doc =
            "<?xml version=\"1.0\"?><!-- <svgx> --><svg width=\"10\" height=\"20\"><rect/></svg>";
        assert_eq!(
            find_svg_root_tag(doc),
            Some("<svg width=\"10\" height=\"20\">")
        );
        assert_eq!(
            find_svg_root_tag("<html><body>no vector</body></html>"),
            None
        );
        assert_eq!(
            find_svg_root_tag("<svg viewBox=\"0 0 4 4\" data-x=\"a>b\">"),
            Some("<svg viewBox=\"0 0 4 4\" data-x=\"a>b\">")
        );
    }

    #[test]
    fn rich_image_doc_eligible_only_accepts_photo_compatible_formats() {
        assert!(rich_image_doc_eligible(std::path::Path::new("a.png.tgsr")));
        assert!(rich_image_doc_eligible(std::path::Path::new("a.jpg")));
        assert!(!rich_image_doc_eligible(std::path::Path::new(
            "a.webp.tgsr"
        )));
        assert!(!rich_image_doc_eligible(std::path::Path::new("a.bmp.tgsr")));
        assert!(!rich_image_doc_eligible(std::path::Path::new("a.avif")));
        assert!(!rich_image_doc_eligible(std::path::Path::new("a.heic")));
        assert!(!rich_image_doc_eligible(std::path::Path::new("a.tiff")));
        assert!(!rich_image_doc_eligible(std::path::Path::new("a.svg")));
    }

    #[test]
    fn detect_video_container_accepts_common_formats_and_rejects_hls() {
        assert_eq!(
            detect_video_container(b"\0\0\0\x18ftypisom\0\0\0\0"),
            Some("mp4")
        );
        assert_eq!(
            detect_video_container(b"\x1a\x45\xdf\xa3rest"),
            Some("matroska")
        );
        assert_eq!(detect_video_container(b"RIFF\0\0\0\0AVI LIST"), Some("avi"));
        assert_eq!(detect_video_container(b"FLV\x01rest"), Some("flv"));
        assert_eq!(
            detect_video_container(b"\x00\x00\x01\xBArest"),
            Some("mpeg")
        );
        assert_eq!(detect_video_container(b"OggS\0\0"), Some("ogg"));

        let mut ts = vec![0u8; 400];
        ts[0] = 0x47;
        ts[188] = 0x47;
        assert_eq!(detect_video_container(&ts), Some("mpegts"));

        assert_eq!(detect_video_container(b"#EXTM3U\n#EXT-X-VERSION:3\n"), None);
        assert_eq!(detect_video_container(b"<html>blocked</html>"), None);
        assert_eq!(detect_video_container(b"not a container"), None);
    }

    #[tokio::test]
    async fn media_budget_reserves_and_commits_against_scanned_usage() {
        let dir = std::env::temp_dir().join(format!("tgsrssr_budget_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        const MB: u64 = 1024 * 1024;
        std::fs::write(dir.join("existing.bin"), vec![0u8; MB as usize]).unwrap();

        let budget = MediaBudget::new();
        let mut first = budget
            .reserve(&dir, 10 * MB, 5 * MB)
            .await
            .expect("5 MB should fit");
        assert_eq!(first.granted(), 5 * MB);
        first.commit(3 * MB);
        std::fs::write(dir.join("committed.bin"), vec![0u8; 3 * MB as usize]).unwrap();

        let second = budget
            .reserve(&dir, 10 * MB, 7 * MB)
            .await
            .expect("remaining 6 MB should be granted");
        assert_eq!(second.granted(), 6 * MB);

        let exhausted = budget.reserve(&dir, 10 * MB, MB).await;
        assert!(exhausted.is_none());
        drop(second);

        std::fs::remove_file(dir.join("existing.bin")).unwrap();
        budget.invalidate();
        let after_release = budget
            .reserve(&dir, 10 * MB, 9 * MB)
            .await
            .expect("after rescan only the committed 3 MB remains");
        assert_eq!(after_release.granted(), 7 * MB);
        drop(after_release);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn media_budget_release_committed_subtracts_usage() {
        let dir = std::env::temp_dir().join(format!("tgsrssr_budget_rel_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        const MB: u64 = 1024 * 1024;
        let budget = MediaBudget::new();
        let mut r = budget.reserve(&dir, 10 * MB, 6 * MB).await.expect("fits");
        r.commit(4 * MB);
        drop(r);

        budget.release_committed(3 * MB);
        let next = budget
            .reserve(&dir, 10 * MB, 8 * MB)
            .await
            .expect("1 MB used leaves 9 MB free");
        assert_eq!(next.granted(), 8 * MB);
        drop(next);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn oversized_warning_filter_only_drops_size_limit_skips() {
        let mut prepared = PreparedMedia::empty();
        prepared
            .warnings
            .push(MediaWarning::oversized("size skip".to_string()));
        prepared
            .warnings
            .push(MediaWarning::plain("download failed".to_string()));

        let all = prepared.notify_warnings(true);
        assert_eq!(
            all,
            vec!["size skip".to_string(), "download failed".to_string()]
        );
        let filtered = prepared.notify_warnings(false);
        assert_eq!(filtered, vec!["download failed".to_string()]);
        assert_eq!(
            prepared.warnings.len(),
            2,
            "filtering must not mutate the raw warning list used for control flow"
        );
    }

    #[test]
    fn extract_media_resolves_relative_urls() {
        let xml = r#"<?xml version="1.0"?><rss version="2.0"><channel><title>T</title><link>https://example.com/</link><item><title>i</title><link>https://example.com/posts/1</link><description><![CDATA[<img src="/a.jpg">]]></description></item></channel></rss>"#;
        let feed = feed_rs::parser::parse(xml.as_bytes()).expect("feed should parse");
        let urls = extract_media_urls(&feed.entries[0], None);
        assert!(
            urls.iter()
                .any(|(u, _, _, _, _)| u == "https://example.com/a.jpg"),
            "urls: {urls:?}"
        );
    }

    #[test]
    fn html_head_detection_rejects_error_pages() {
        assert!(looks_like_html_head(
            b"\xEF\xBB\xBF  <!DOCTYPE html><html></html>"
        ));
        assert!(looks_like_html_head(b" <html lang=\"en\">"));
        assert!(!looks_like_html_head(b"%PDF-1.7"));
        assert!(!looks_like_html_head(
            b"<svg xmlns=\"http://www.w3.org/2000/svg\">"
        ));
    }

    #[test]
    fn document_and_audio_mimes_map_to_extensions() {
        assert_eq!(
            MediaKind::Other.ext("application/pdf", "https://e.com/file"),
            "pdf"
        );
        assert_eq!(
            MediaKind::Other.ext("audio/mpeg; charset=binary", "https://e.com/a"),
            "mp3"
        );
        assert_eq!(MediaKind::Other.ext("audio/mp4", "https://e.com/a"), "m4a");
    }
}
