//! Feed fetching, URL normalization, HTML conversion and SSRF-safe HTTP.
use std::sync::LazyLock;

use anyhow::Context;
use feed_rs::model::Entry;
use url::Url;

use crate::htmltext::{
    trim_url_tail, truncate_text, unescape_html, RE_BQ_CLOSE_TAG, RE_BQ_OPEN_TAG, RE_TAG,
};
use crate::i18n::{self, Lang};
use crate::state::AppState;

static RE_AUTHOR_PAREN: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\(([^)]+)\)").unwrap());
pub static RE_BLANK_LINES: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\n{3,}").unwrap());
static RE_LINE_INDENT: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?m)^[ \t]+").unwrap());
static RE_MULTI_SPACE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"[ \t]{2,}").unwrap());
pub static RE_VIDEO_BLOCK: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?is)<video\b[^>]*>.*?</video>").unwrap());
pub static RE_IMG_ALT: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"(?is)<img\b[^>]*?\balt\s*=\s*["']([^"']*)["'][^>]*>"#).unwrap()
});
pub static RE_IMG: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?is)<img\b[^>]*>").unwrap());
static RE_SOURCE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?is)<source\b[^>]*>").unwrap());
static RE_VIDEO_FALLBACK_TEXT: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"视频无法显示[，,]?\s*请前往.*?观看[。.]?").unwrap());
static RE_NON_RENDERED_BLOCK: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(concat!(
        r"(?is)<style\b[^>]*>.*?</style\s*>",
        r"|<script\b[^>]*>.*?</script\s*>",
        r"|<style\b(?:[^>]*[^/])?\s*>.*",
        r"|<script\b(?:[^>]*[^/])?\s*>.*",
    ))
    .unwrap()
});
pub static RE_BR: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)<br\s*/?>").unwrap());
pub static RE_BLOCK_CLOSE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"(?i)</(?:p|div|li|tr|td|th|h[1-6]|table|thead|tbody|ul|ol|section|article|header|footer|figure|figcaption)\s*>",
    )
    .unwrap()
});
static RE_HTML_COMMENT: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?is)<!--.*?-->").unwrap());
static RE_ANCHOR: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"(?is)<a\b[^>]*?href\s*=\s*["']([^"']*)["'][^>]*>(.*?)</a>"#).unwrap()
});
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TableMode {
    Flatten,
    Rich,
}
const BARE_URL_CHARS: &str = r"A-Za-z0-9\-._~:/?#\[\]@!$&()*+,;=%";
static RE_BARE_URL: LazyLock<regex::Regex> = LazyLock::new(|| {
    let pattern = format!(
        r"(?i)(?:https?://[{c}]+|www\.[{c}]+|t\.cn/[{c}]+|(?:[a-z0-9-]+\.)+(?:[a-z]{{2,}})(?::[0-9]{{1,5}})?/[{c}]*)",
        c = BARE_URL_CHARS
    );
    regex::Regex::new(&pattern).unwrap()
});
const BARE_URL_FILE_EXT: &[&str] = &[
    "txt", "md", "markdown", "rs", "js", "mjs", "cjs", "ts", "tsx", "jsx", "css", "html", "htm",
    "xml", "json", "toml", "yaml", "yml", "png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "ico",
    "mp4", "mov", "webm", "mkv", "mp3", "wav", "flac", "ogg", "pdf", "zip", "tar", "gz", "tgz",
    "bz2", "xz", "exe", "dll", "so", "dylib", "apk", "ipa", "csv", "tsv", "log", "lock", "db",
    "sqlite",
];

fn bare_url_can_start(text: &str, start: usize) -> bool {
    match text[..start].chars().next_back() {
        Some(c) => !(c.is_ascii_alphanumeric() || matches!(c, '_' | '@' | '.' | '/' | '-')),
        None => true,
    }
}

fn normalize_bare_url(raw: &str) -> Option<(String, String)> {
    let lower = raw.to_ascii_lowercase();
    let explicit = lower.starts_with("http://") || lower.starts_with("https://");
    let candidate = if explicit {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let parsed = Url::parse(&candidate).ok()?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    let host = parsed.host_str()?;
    if host.is_empty() {
        return None;
    }
    if !explicit {
        let last = host.rsplit('.').next()?.to_ascii_lowercase();
        if BARE_URL_FILE_EXT.iter().any(|ext| *ext == last) {
            return None;
        }
    }
    Some((candidate, raw.to_string()))
}

const MAX_LINKS_PER_BODY: usize = 2000;
const MAX_BARE_URL_CHARS: usize = 2048;
// Over-long anchor hrefs degrade to plain text so one tag cannot dominate the split window.
const MAX_ANCHOR_HREF_CHARS: usize = 2048;

fn linkify_bare_urls(text: &str, links: &mut Vec<(String, String)>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    for m in RE_BARE_URL.find_iter(text) {
        if !bare_url_can_start(text, m.start())
            || links.len() >= MAX_LINKS_PER_BODY
            || m.as_str().len() > MAX_BARE_URL_CHARS
        {
            continue;
        }
        let raw = m.as_str();
        let trimmed = trim_url_tail(raw);
        if trimmed.is_empty() {
            continue;
        }
        let Some((href, display)) = normalize_bare_url(trimmed) else {
            continue;
        };
        out.push_str(&text[last..m.start()]);
        let idx = links.len();
        links.push((href, display));
        out.push_str(&format!("\u{FFFC}{idx}\u{FFFC}"));
        last = m.start() + trimmed.len();
    }
    out.push_str(&text[last..]);
    out
}

pub struct FetchResult {
    pub feed_title: Option<String>,
    pub entries: Vec<Entry>,
    pub not_modified: bool,
    pub http_etag: Option<String>,
    pub http_last_modified: Option<String>,
    pub metas: crate::entrymeta::MetaMap,
}

impl FetchResult {
    pub fn platform(feed_title: Option<String>, entries: Vec<Entry>) -> Self {
        Self {
            feed_title,
            entries,
            not_modified: false,
            http_etag: None,
            http_last_modified: None,
            metas: std::collections::HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Enrichment {
    Full,
    None,
    Target(String),
}

impl Enrichment {
    pub fn allows(&self, entry_id: &str) -> bool {
        match self {
            Self::Full => true,
            Self::None => false,
            Self::Target(id) => id == entry_id,
        }
    }
}

pub struct FetchOptions<'a> {
    pub etag: Option<&'a str>,
    pub last_modified: Option<&'a str>,
    pub known_sent: Option<&'a std::collections::HashSet<String>>,
    pub lang: Lang,
    pub allow_trusted_private: bool,
    pub enrichment: Enrichment,
}

pub fn normalize_feed_url(url: &str) -> String {
    match crate::platforms::platform_for_url(url) {
        Some(p) => (p.canonical_url)(url).unwrap_or_else(|| url.to_string()),
        None => normalize_plain_feed_url(url),
    }
}

fn normalize_plain_feed_url(url: &str) -> String {
    let Some(sep) = url.find("://") else {
        return url.to_string();
    };
    let scheme = url[..sep].to_ascii_lowercase();
    let after = &url[sep + 3..];
    let auth_end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let authority = &after[..auth_end];
    let rest = &after[auth_end..];
    let (userinfo, hostport) = match authority.rfind('@') {
        Some(i) => (&authority[..=i], &authority[i + 1..]),
        None => ("", authority),
    };
    let (host, port) = if hostport.starts_with('[') {
        match hostport.find(']') {
            Some(i) => (
                &hostport[..=i],
                hostport[i + 1..].strip_prefix(':').unwrap_or(""),
            ),
            None => (hostport, ""),
        }
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h, p),
            None => (hostport, ""),
        }
    };
    let host = host.to_ascii_lowercase();
    let is_default_port =
        (scheme == "http" && port == "80") || (scheme == "https" && port == "443");
    let mut out = String::with_capacity(url.len());
    out.push_str(&scheme);
    out.push_str("://");
    out.push_str(userinfo);
    out.push_str(&host);
    if !port.is_empty() && !is_default_port {
        out.push(':');
        out.push_str(port);
    }
    out.push_str(rest);
    out
}

pub const MAX_BODY_BYTES: u64 = 20 * 1024 * 1024;

#[derive(Debug)]
pub(crate) struct HttpStatusError {
    pub(crate) status: u16,
    pub(crate) message: String,
}

impl std::fmt::Display for HttpStatusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for HttpStatusError {}

pub(crate) fn http_status_error(status: reqwest::StatusCode, message: String) -> anyhow::Error {
    anyhow::Error::new(HttpStatusError {
        status: status.as_u16(),
        message,
    })
}

pub const MAX_ENTRIES_PER_FEED: usize = 500;

pub async fn read_body_capped(resp: reqwest::Response, ctx: &str) -> anyhow::Result<Vec<u8>> {
    let content_length = resp.content_length().unwrap_or(0);
    if content_length > MAX_BODY_BYTES {
        anyhow::bail!("response too large ({} bytes) for {}", content_length, ctx);
    }
    let mut body_buf: Vec<u8> = Vec::with_capacity(content_length as usize);
    let mut stream = resp.bytes_stream();
    use futures_util::StreamExt;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.with_context(|| format!("read body chunk failed for {}", ctx))?;
        body_buf.extend_from_slice(&chunk);
        if body_buf.len() as u64 > MAX_BODY_BYTES {
            anyhow::bail!("response too large (>{} bytes) for {}", MAX_BODY_BYTES, ctx);
        }
    }
    body_buf.shrink_to_fit();
    Ok(body_buf)
}

// All platform JSON reads must go through the capped helper; never call bare resp.json().
pub async fn read_json_capped(
    resp: reqwest::Response,
    ctx: &str,
) -> anyhow::Result<serde_json::Value> {
    let bytes = read_body_capped(resp, ctx).await?;
    let json: serde_json::Value =
        serde_json::from_slice(&bytes).with_context(|| format!("JSON parse failed for {}", ctx))?;
    Ok(json)
}

pub async fn fetch_feed(
    state: &AppState,
    feed_url: &str,
    opts: &FetchOptions<'_>,
) -> anyhow::Result<FetchResult> {
    if let Some(p) = crate::platforms::platform_for_url(feed_url) {
        return (p.fetch)(state, feed_url.to_string(), opts).await;
    }

    let _permit = state
        .fetch_semaphore
        .acquire()
        .await
        .context("fetch semaphore closed")?;

    // Redirects are followed manually; re-run the SSRF target policy on every hop.
    let resp = crate::httpfollow::get_follow_redirects(
        state,
        feed_url,
        crate::httpfollow::HopPolicy::Trusted {
            allow: opts.allow_trusted_private,
            origin: None,
        },
        "feed",
        crate::httpfollow::RedirectPolicy::Follow(crate::httpfollow::MAX_REDIRECTS),
        |client, url, _hop| {
            let mut req = client.get(url).header(
                "Accept",
                "application/rss+xml, application/atom+xml, application/xml, text/xml, */*",
            );
            if let Some(e) = opts.etag {
                req = req.header("If-None-Match", e);
            }
            if let Some(lm) = opts.last_modified {
                req = req.header("If-Modified-Since", lm);
            }
            req
        },
    )
    .await?;

    if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(FetchResult {
            feed_title: None,
            entries: Vec::new(),
            not_modified: true,
            http_etag: None,
            http_last_modified: None,
            metas: std::collections::HashMap::new(),
        });
    }

    if !resp.status().is_success() {
        let status = resp.status();
        return Err(http_status_error(
            status,
            format!("HTTP {} for {}", status, feed_url),
        ));
    }

    let http_etag = resp
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty());
    let http_last_modified = resp
        .headers()
        .get(reqwest::header::LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty());

    let bytes = read_body_capped(resp, feed_url).await?;

    let feed = feed_rs::parser::parse(&bytes[..])
        .with_context(|| format!("parse failed: {}", feed_url))?;
    drop(bytes);

    let feed_title = feed
        .title
        .map(|t| t.content)
        .filter(|s| !s.trim().is_empty());

    let mut entries = feed.entries;
    crate::platforms::sort_entries_newest_first(&mut entries);
    if entries.len() > MAX_ENTRIES_PER_FEED {
        tracing::warn!(
            feed = %feed_url,
            total = entries.len(),
            kept = MAX_ENTRIES_PER_FEED,
            "feed has too many entries; keeping the newest window"
        );
        entries.truncate(MAX_ENTRIES_PER_FEED);
    }

    Ok(FetchResult {
        feed_title,
        entries,
        not_modified: false,
        http_etag,
        http_last_modified,
        metas: std::collections::HashMap::new(),
    })
}

pub fn resolve_url(state: &AppState, raw: &str) -> String {
    let cfg = &state.config;
    if cfg.img_relay_base_url.is_empty() {
        return raw.to_string();
    }
    if let Some(host) = crate::ssrf::host_lower(raw) {
        if crate::config::host_in_list(&host, &cfg.img_relay_domains) {
            return format!("{}/{}", cfg.img_relay_base_url.trim_end_matches('/'), raw);
        }
    }
    raw.to_string()
}

pub fn entry_id(entry: &Entry) -> String {
    if !entry.id.trim().is_empty() {
        return entry.id.clone();
    }
    if let Some(l) = entry.links.iter().find(|l| !l.href.trim().is_empty()) {
        return l.href.clone();
    }
    let title = entry
        .title
        .as_ref()
        .map(|t| t.content.clone())
        .unwrap_or_default();
    let ts = crate::timeutil::entry_timestamp(entry)
        .map(|ts| ts.as_second().to_string())
        .unwrap_or_default();
    let body: &str = entry
        .content
        .as_ref()
        .and_then(|c| c.body.as_deref())
        .or_else(|| entry.summary.as_ref().map(|s| s.content.as_str()))
        .unwrap_or("");
    let hash: String = {
        use sha2::{Digest, Sha256};
        Sha256::digest(body.as_bytes())
            .iter()
            .take(8)
            .map(|b| format!("{:02x}", b))
            .collect()
    };
    format!("t:{}:{}:{}", title, ts, hash)
}

pub fn entry_link(entry: &Entry) -> Option<String> {
    entry
        .links
        .iter()
        .map(|l| l.href.trim())
        .find(|href| !href.is_empty() && crate::htmltext::is_safe_href(href))
        .map(|href| href.to_string())
}

pub fn entry_title(entry: &Entry, lang: Lang) -> String {
    entry
        .title
        .as_ref()
        .map(|t| t.content.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| i18n::t(lang, "title_untitled").to_string())
}

pub fn entry_author(entry: &Entry) -> Option<String> {
    entry.authors.iter().find_map(|a| {
        let name = a.name.as_deref().unwrap_or("").trim();
        if !name.is_empty()
            && !matches!(name, "author" | "creator" | "managingEditor" | "webMaster")
        {
            return Some(name.to_string());
        }
        a.email.as_ref().and_then(|e| {
            let e = e.trim();
            if e.is_empty() {
                return None;
            }
            if let Some(cap) = RE_AUTHOR_PAREN.captures(e) {
                let inner = cap[1].trim();
                if !inner.is_empty() {
                    return Some(inner.to_string());
                }
            }
            if e.contains('@') {
                return None;
            }
            Some(e.to_string())
        })
    })
}

pub fn entry_body_html(
    entry: &Entry,
    max: usize,
    meta: Option<&crate::entrymeta::EntryMeta>,
) -> String {
    entry_body_html_with_mode(entry, max, meta, TableMode::Flatten)
}

pub(crate) fn entry_body_html_with_mode(
    entry: &Entry,
    max: usize,
    meta: Option<&crate::entrymeta::EntryMeta>,
    table_mode: TableMode,
) -> String {
    let (source, plain) = entry_body_source_and_plain(entry);
    if plain {
        let escaped = crate::htmltext::escape_html(source);
        return entry_body_html_from_source_with_mode(&escaped, max, meta, table_mode);
    }
    entry_body_html_from_source_with_mode(source, max, meta, table_mode)
}

// Atom `type="text"` (and omitted type) is mapped by feed-rs to text/plain; only HTML bodies
// may go through the tag/entity parser, plain text must be escaped first.
pub(crate) fn entry_body_source_and_plain(entry: &Entry) -> (&str, bool) {
    let non_blank = |s: &str| !s.trim().is_empty();
    if let Some(content) = entry.content.as_ref() {
        if let Some(body) = content.body.as_deref() {
            if non_blank(body) {
                return (
                    body,
                    content
                        .content_type
                        .as_str()
                        .eq_ignore_ascii_case("text/plain"),
                );
            }
        }
    }
    if let Some(summary) = entry.summary.as_ref() {
        if non_blank(&summary.content) {
            return (
                &summary.content,
                summary
                    .content_type
                    .as_str()
                    .eq_ignore_ascii_case("text/plain"),
            );
        }
    }
    ("", false)
}

pub fn entry_body_source(entry: &Entry) -> &str {
    entry_body_source_and_plain(entry).0
}

pub(crate) fn entry_body_html_from_source(
    html: &str,
    max: usize,
    meta: Option<&crate::entrymeta::EntryMeta>,
) -> String {
    entry_body_html_from_source_with_mode(html, max, meta, TableMode::Flatten)
}

pub(crate) fn entry_body_html_from_source_with_mode(
    html: &str,
    max: usize,
    meta: Option<&crate::entrymeta::EntryMeta>,
    table_mode: TableMode,
) -> String {
    let is_prerendered = meta.map(|m| m.prerendered_html).unwrap_or(false);

    let tg = if is_prerendered {
        let s = RE_VIDEO_BLOCK.replace_all(html, "").to_string();
        let s = RE_IMG.replace_all(&s, "").to_string();
        let s = RE_SOURCE.replace_all(&s, "").to_string();
        collapse_blank_lines(&s)
    } else {
        html_to_telegram_html_with(html, table_mode)
    };
    let tg = crate::htmltext::merge_email_mention_anchors(&tg);

    let visible = crate::htmltext::decode_entities(&strip_tags(&tg));
    if visible.chars().count() <= max {
        return tg;
    }
    drop(tg);
    drop(visible);
    let plain = crate::htmltext::decode_entities(&strip_tags(html));
    let plain = collapse_blank_lines(&plain);
    crate::htmltext::escape_html(&truncate_text(plain.trim(), max))
}

pub fn strip_tags(s: &str) -> String {
    let s = RE_NON_RENDERED_BLOCK.replace_all(s, "");
    RE_TAG.replace_all(&s, "").to_string()
}

fn collapse_blank_lines(s: &str) -> String {
    RE_BLANK_LINES.replace_all(s, "\n\n").to_string()
}

pub fn html_to_plain(html: &str) -> String {
    let s = RE_BR.replace_all(html, " ");
    let s = RE_BLOCK_CLOSE.replace_all(&s, " ");
    let s = strip_tags(&s);
    let s = crate::htmltext::decode_entities(&s);
    s.trim().to_string()
}

pub fn is_media_href(href: &str) -> bool {
    let lower = href.to_lowercase();
    let path = lower.split(['?', '#']).next().unwrap_or(&lower);
    const MEDIA_EXT: [&str; 9] = [
        ".mp4", ".mov", ".webm", ".m4v", ".jpg", ".jpeg", ".png", ".gif", ".webp",
    ];
    MEDIA_EXT.iter().any(|e| path.ends_with(e))
}

pub(crate) fn is_video_href(href: &str) -> bool {
    let lower = href.to_lowercase();
    let path = lower.split(['?', '#']).next().unwrap_or(&lower);
    const VIDEO_EXT: [&str; 4] = [".mp4", ".mov", ".webm", ".m4v"];
    VIDEO_EXT.iter().any(|e| path.ends_with(e)) || crate::platforms::is_platform_video_link(href)
}

pub fn html_to_telegram_html(html: &str) -> String {
    html_to_telegram_html_with(html, TableMode::Flatten)
}

pub(crate) fn html_to_telegram_html_with(html: &str, table_mode: TableMode) -> String {
    use std::borrow::Cow;

    macro_rules! replace_cow {
        ($cur:ident, $re:expr, $rep:expr) => {
            if let Cow::Owned(v) = $re.replace_all(&$cur, $rep) {
                $cur = Cow::Owned(v);
            }
        };
    }

    let mut s: Cow<'_, str> = Cow::Borrowed(html);
    if s.contains('\r') {
        s = Cow::Owned(s.replace("\r\n", "\n").replace('\r', "\n"));
    }

    // Strip U+FFFC/U+FFFE from feed input before using them as internal placeholders (layout injection).
    if s.contains('\u{FFFC}') || s.contains('\u{FFFE}') {
        let mut owned = s.into_owned();
        owned.retain(|c| c != '\u{FFFC}' && c != '\u{FFFE}');
        s = Cow::Owned(owned);
    }

    replace_cow!(s, RE_HTML_COMMENT, "");
    replace_cow!(s, RE_NON_RENDERED_BLOCK, "");
    replace_cow!(s, RE_VIDEO_BLOCK, "");
    replace_cow!(s, RE_IMG_ALT, |caps: &regex::Captures| {
        let alt = &caps[1];
        if alt.starts_with('[') && alt.ends_with(']') {
            alt.to_string()
        } else {
            String::new()
        }
    });
    replace_cow!(s, RE_IMG, "");
    replace_cow!(s, RE_SOURCE, "");
    replace_cow!(s, RE_VIDEO_FALLBACK_TEXT, "");

    replace_cow!(s, RE_BQ_OPEN_TAG, "\u{FFFE}BQO\u{FFFE}");
    replace_cow!(s, RE_BQ_CLOSE_TAG, "\u{FFFE}BQC\u{FFFE}");

    let mut links: Vec<(String, String)> = Vec::new();
    let mut buf = String::new();
    let mut last = 0usize;
    for caps in RE_ANCHOR.captures_iter(&s) {
        let whole = caps.get(0).unwrap();
        buf.push_str(&s[last..whole.start()]);
        let href = unescape_html(&caps[1]);
        if is_media_href(&href) && !is_video_href(&href) {
            last = whole.end();
            continue;
        }
        let mut inner = caps[2].replace("</br>", "\n");
        inner = RE_BR.replace_all(&inner, "\n").into_owned();
        inner = RE_BLOCK_CLOSE.replace_all(&inner, "\n").into_owned();
        let text = crate::htmltext::decode_entities(&strip_tags(&inner));
        let text = text.trim().to_string();
        let idx = links.len();
        if idx >= MAX_LINKS_PER_BODY || crate::htmltext::utf16_len(&href) > MAX_ANCHOR_HREF_CHARS {
            buf.push_str(&crate::htmltext::escape_html(&text));
            last = whole.end();
            continue;
        }
        links.push((href, text));
        buf.push_str(&format!("\u{FFFC}{}\u{FFFC}", idx));
        last = whole.end();
    }
    buf.push_str(&s[last..]);

    let mut buf: Cow<'_, str> = Cow::Owned(buf);
    if let Some(cleaned) = crate::platforms::strip_platform_card_text(&buf) {
        buf = Cow::Owned(cleaned);
    }

    let mut tables: Vec<String> = Vec::new();
    if table_mode == TableMode::Rich {
        let (protected, rich_tables) = crate::htmltable::protect_rich_tables(&buf);
        buf = Cow::Owned(protected);
        tables = rich_tables
            .into_iter()
            .map(|table| resolve_link_tokens(&table, &links))
            .collect();
    }

    replace_cow!(buf, RE_BR, "\n");
    replace_cow!(buf, RE_BLOCK_CLOSE, "\n");
    if buf.contains("</br>") {
        buf = Cow::Owned(buf.replace("</br>", "\n"));
    }

    let plain = crate::htmltext::decode_entities(&strip_tags(&buf));
    let plain = linkify_bare_urls(&plain, &mut links);
    let mut out = crate::htmltext::escape_html(&collapse_blank_lines(&plain));
    out = resolve_link_tokens(&out, &links);

    if out.contains("\u{FFFE}BQO\u{FFFE}") {
        out = out.replace("\u{FFFE}BQO\u{FFFE}", "<blockquote expandable>");
    }
    if out.contains("\u{FFFE}BQC\u{FFFE}") {
        out = out.replace("\u{FFFE}BQC\u{FFFE}", "</blockquote>");
    }

    let mut out: Cow<'_, str> = Cow::Owned(out);
    replace_cow!(out, RE_LINE_INDENT, "");
    replace_cow!(out, RE_MULTI_SPACE, " ");

    let out = collapse_blank_lines(&out);
    let out = substitute_table_tokens(&out, &tables);
    out.trim().to_string()
}

fn substitute_table_tokens(html: &str, tables: &[String]) -> String {
    if tables.is_empty() || !html.contains('\u{FFFE}') {
        return html.to_string();
    }
    const TOKEN: char = '\u{FFFE}';
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(pos) = rest.find(TOKEN) {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + TOKEN.len_utf8()..];
        if let Some(stripped) = after.strip_prefix("TBL") {
            if let Some(end_rel) = stripped.find(TOKEN) {
                let parsed = stripped[..end_rel]
                    .parse::<usize>()
                    .ok()
                    .filter(|idx| *idx < tables.len());
                if let Some(idx) = parsed {
                    out.push_str(&tables[idx]);
                    rest = &stripped[end_rel + TOKEN.len_utf8()..];
                    continue;
                }
            }
        }
        out.push(TOKEN);
        rest = after;
    }
    out.push_str(rest);
    out
}

fn resolve_link_tokens(html: &str, links: &[(String, String)]) -> String {
    if !html.contains('\u{FFFC}') {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(pos) = rest.find('\u{FFFC}') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + '\u{FFFC}'.len_utf8()..];
        let Some(end_rel) = after.find('\u{FFFC}') else {
            out.push_str(&rest[pos..]);
            return out;
        };
        let parsed = after[..end_rel]
            .parse::<usize>()
            .ok()
            .filter(|i| *i < links.len());
        let Some(i) = parsed else {
            out.push('\u{FFFC}');
            rest = after;
            continue;
        };
        let (href, text) = &links[i];
        let replacement = if text.is_empty() {
            String::new()
        } else if href.is_empty() || !crate::htmltext::is_safe_href(href) {
            // Never emit javascript:/data:/relative hrefs as Telegram anchors; keep only the visible text.
            crate::htmltext::escape_html(text)
        } else {
            format!(
                "<a href=\"{}\">{}</a>",
                crate::htmltext::escape_attr(href),
                crate::htmltext::escape_html(text)
            )
        };
        out.push_str(&replacement);
        rest = &after[end_rel + '\u{FFFC}'.len_utf8()..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weibo_hashtag_and_video_link_kept_media_stripped() {
        let html = r#"#话题A#<a href="https://m.weibo.cn/search?containerid=231522type%3D1&amp;q=%23%E8%AF%9D%E9%A2%98B%23" data-hide=""><span class="surl-text">#话题B#</span></a> 正文内容。<a href="https://video.weibo.com/show?fid=1034:1" data-hide=""><span class="url-icon"><img src="https://h5.sinaimg.cn/x.png"></span><span class="surl-text">微博视频</span></a><br clear="both"><img src="https://tvax4.sinaimg.cn/mw2000/abc.jpg" referrerpolicy="no-referrer"><video controls="controls" poster="https://tvax1.sinaimg.cn/p.jpg"><source src="https://f.video.weibocdn.com/v.mp4"></video>"#;

        let out = html_to_telegram_html(html);

        assert!(out.contains(r#"<a href="https://m.weibo.cn/search?containerid=231522type%3D1&amp;q=%23%E8%AF%9D%E9%A2%98B%23">#话题B#</a>"#), "out: {}", out);
        assert!(
            out.contains(r#"<a href="https://video.weibo.com/show?fid=1034:1">微博视频</a>"#),
            "video link lost: {}",
            out
        );
        assert!(out.contains("#话题A#"));
        assert!(!out.contains("sinaimg.cn"), "out: {}", out);
        assert!(!out.contains("weibocdn.com"), "out: {}", out);
        assert!(
            !out.contains("![") && !out.contains("]("),
            "md syntax leaked: {}",
            out
        );
        assert!(out.contains("正文内容。"));
    }

    #[test]
    fn weibo_video_post_keeps_topic_and_video_anchors() {
        let html = r#"【听！<a  href="https://m.weibo.cn/search?containerid=231522type%3D1%26t%3D10%26q%3D%23%E8%BF%99%E6%98%AF%E5%8C%97%E4%BA%AC%E4%B8%8A%E7%A9%BA%E6%B2%BB%E6%84%88%E7%9A%84%E8%87%AA%E7%84%B6%E4%B9%8B%E5%A3%B0%23&extparam=%23%E8%BF%99%E6%98%AF%E5%8C%97%E4%BA%AC%E4%B8%8A%E7%A9%BA%E6%B2%BB%E6%84%88%E7%9A%84%E8%87%AA%E7%84%B6%E4%B9%8B%E5%A3%B0%23&luicode=20000061&lfid=1000000000000001&launchid=10000360-page_H5" data-hide=""><span class="surl-text">#这是北京上空治愈的自然之声#</span></a>】<a  href="https://m.weibo.cn/search?containerid=231522type%3D1%26t%3D10%26q%3D%23%E5%8C%97%E4%BA%AC%E5%B8%822026%E8%A7%82%E9%B8%9F%E5%9C%B0%E5%9B%BE%E8%AF%B7%E6%94%B6%E5%A5%BD%23&extparam=%23%E5%8C%97%E4%BA%AC%E5%B8%822026%E8%A7%82%E9%B8%9F%E5%9C%B0%E5%9B%BE%E8%AF%B7%E6%94%B6%E5%A5%BD%23&luicode=20000061&lfid=1000000000000001&launchid=10000360-page_H5" data-hide=""><span class="surl-text">#北京市2026观鸟地图请收好#</span></a> 作为东亚-澳大利西亚候鸟迁徙的关键节点.<a  href="https://video.weibo.com/show?fid=1034:1000000000000002" data-hide=""><span class='url-icon'><img style='width: 1rem;height: 1rem' src='https://h5.sinaimg.cn/upload/2015/09/25/3/timeline_card_small_video_default.png'></span><span class="surl-text">人民日报的微博视频</span></a> "#;
        let out = html_to_telegram_html(html);
        assert!(
            out.contains(">#这是北京上空治愈的自然之声#</a>"),
            "first topic lost: {out}"
        );
        assert!(
            out.contains(">#北京市2026观鸟地图请收好#</a>"),
            "second topic lost: {out}"
        );
        assert!(
            out.contains(r#"<a href="https://video.weibo.com/show?fid=1034:1000000000000002">人民日报的微博视频</a>"#),
            "video card lost: {out}"
        );
        assert!(!out.contains("h5.sinaimg.cn"), "card icon leaked: {out}");
    }

    #[test]
    fn weibo_video_card_label_with_owner_prefix_kept() {
        let html = r#"正文<a href="https://video.weibo.com/show?fid=1034:123" data-hide=""><span class="url-icon"><img src="https://h5.sinaimg.cn/x.png"></span><span class="surl-text">某某的微博视频</span></a>"#;
        let out = html_to_telegram_html(html);
        assert!(
            out.contains(
                r#"<a href="https://video.weibo.com/show?fid=1034:123">某某的微博视频</a>"#
            ),
            "out: {}",
            out
        );
        assert!(!out.contains("sinaimg.cn"), "icon leaked: {}", out);
        assert!(out.contains("正文"), "body lost: {}", out);
    }

    #[test]
    fn leaked_weibo_video_card_text_still_removed() {
        let out = html_to_telegram_html("正文 某某的微博视频");
        assert_eq!(out, "正文");
    }

    #[test]
    fn video_anchor_without_visible_text_is_dropped() {
        let html = r#"正文<a href="https://video.weibo.com/show?fid=1"><img src="https://h5.sinaimg.cn/x.png"></a>结尾"#;
        let out = html_to_telegram_html(html);
        assert!(!out.contains("<a"), "empty anchor kept: {}", out);
        assert!(!out.contains("video.weibo.com"), "href leaked: {}", out);
        assert!(out.contains("正文") && out.contains("结尾"), "out: {}", out);
    }

    #[test]
    fn image_media_anchor_still_dropped() {
        let html = r#"正文<a href="https://example.com/a.jpg">查看图片</a>结尾"#;
        let out = html_to_telegram_html(html);
        assert!(!out.contains("example.com"), "image href leaked: {}", out);
        assert!(!out.contains("查看图片"), "image link text leaked: {}", out);
        assert!(out.contains("正文") && out.contains("结尾"), "out: {}", out);
    }

    #[test]
    fn direct_video_file_anchor_kept() {
        let html = r#"<a href="https://cdn.example.com/v.mp4">视频</a>"#;
        let out = html_to_telegram_html(html);
        assert_eq!(out, r#"<a href="https://cdn.example.com/v.mp4">视频</a>"#);
    }

    #[test]
    fn weibo_emoji_alt_text_preserved() {
        let html = r#"今天心情不错<span class="url-icon"><img alt="[酷]" src="https://face.t.sinajs.cn/t4/appstyle/expression/ext/normal/cool.png"></span>继续加油<span class="url-icon"><img alt="[doge]" src="https://face.t.sinajs.cn/t4/doge.png"></span>"#;
        let out = html_to_telegram_html(html);
        assert!(out.contains("[酷]"), "out: {}", out);
        assert!(out.contains("[doge]"), "out: {}", out);
        assert!(!out.contains("sinajs.cn"), "img src leaked: {}", out);
        assert!(!out.contains("<img"), "img tag leaked: {}", out);
    }

    #[test]
    fn plain_text_escaped_and_br_to_newline() {
        let out = html_to_telegram_html("a &lt;b&gt;<br>c");
        assert_eq!(out, "a &lt;b&gt;\nc");
    }

    #[test]
    fn block_elements_are_separated_not_concatenated() {
        let out = html_to_telegram_html("<ul><li>first</li><li>second</li></ul>");
        assert!(
            out.contains("first\nsecond"),
            "list items concatenated: {out:?}"
        );
        let title = html_to_plain("<h1>Head</h1><p>Body</p>");
        assert_eq!(title, "Head Body");
        let cells = html_to_plain("<table><tr><td>A</td><td>B</td></tr></table>");
        assert_eq!(cells, "A B");
    }

    #[test]
    fn standard_mode_flattens_table_cells() {
        let out = html_to_telegram_html("<table><tr><td>A</td><td>B</td></tr></table>");
        assert_eq!(out, "A\nB");
        assert!(!out.contains("<table"), "table leaked: {out}");
    }

    #[test]
    fn rich_mode_preserves_table_with_safe_links_and_entities() {
        let html = concat!(
            "<p>before</p>",
            r#"<table><tr><th>名称</th><th>链接</th></tr>"#,
            r#"<tr><td>甲&amp;乙</td><td><a href="https://example.com/x?a=1&amp;b=2">详情</a></td></tr>"#,
            "</table><p>after</p>"
        );
        let rich = html_to_telegram_html_with(html, TableMode::Rich);
        assert!(rich.contains("<table bordered>"), "rich: {rich}");
        assert!(rich.contains("<th>名称</th>"), "rich: {rich}");
        assert!(rich.contains("<td>甲&amp;乙</td>"), "rich: {rich}");
        assert!(
            rich.contains(r#"<a href="https://example.com/x?a=1&amp;b=2">详情</a>"#),
            "rich: {rich}"
        );
        assert!(
            rich.contains("before") && rich.contains("after"),
            "rich: {rich}"
        );
        assert!(!rich.contains("TBL"), "placeholder leaked: {rich}");
    }

    #[test]
    fn rich_mode_rejects_wide_or_layout_tables() {
        let cells = "<td>x</td>".repeat(21);
        let wide = format!("<table><tr>{cells}</tr><tr>{cells}</tr></table>");
        let rich = html_to_telegram_html_with(&wide, TableMode::Rich);
        assert!(!rich.contains("<table"), "wide table kept: {rich}");
        assert!(rich.contains('x'), "wide table content lost: {rich}");

        let layout = concat!(
            "<table><tr><td><ul><li>a</li></ul></td><td>b</td></tr>",
            "<tr><td><ul><li>c</li></ul></td><td>d</td></tr></table>"
        );
        let rich = html_to_telegram_html_with(layout, TableMode::Rich);
        assert!(!rich.contains("<table"), "layout table kept: {rich}");
        assert!(
            rich.contains('a') && rich.contains('d'),
            "layout lost: {rich}"
        );
    }

    #[test]
    fn rich_mode_drops_unsafe_table_links() {
        let html = concat!(
            r#"<table><tr><th>A</th><th>B</th></tr><tr>"#,
            r#"<td><a href="javascript:alert(1)">x</a></td><td>y</td></tr></table>"#
        );
        let rich = html_to_telegram_html_with(html, TableMode::Rich);
        assert!(!rich.contains("javascript:"), "unsafe href kept: {rich}");
        assert!(rich.contains("<td>x</td>"), "link text lost: {rich}");
    }

    #[test]
    fn commented_table_is_not_rendered() {
        let html = concat!(
            "<!-- <table><tr><th>A</th><th>B</th></tr><tr><td>1</td><td>2</td></tr></table> -->",
            "<!-- <style> --><p>ok</p>"
        );
        let rich = html_to_telegram_html_with(html, TableMode::Rich);
        assert_eq!(rich, "ok");
    }

    #[test]
    fn rich_mode_keeps_table_inside_blockquote() {
        let html = concat!(
            "<blockquote><p>quote</p>",
            "<table><tr><th>A</th><th>B</th></tr><tr><td>1</td><td>2</td></tr></table>",
            "</blockquote>"
        );
        let rich = html_to_telegram_html_with(html, TableMode::Rich);
        assert!(rich.contains("<table bordered>"), "rich: {rich}");
        assert!(rich.contains("<blockquote expandable>"), "rich: {rich}");
        assert!(rich.contains("quote"), "rich: {rich}");
    }

    #[test]
    fn non_rendered_style_and_script_blocks_do_not_leak_source() {
        let html = concat!(
            "<p>第一段正文。</p>",
            "<style>\n",
            "    @media (prefers-color-scheme: dark) {\n",
            "        .#img-group-x .desc-text { color: rgba(255, 255, 255, 0.7); }\n",
            "    }\n",
            "</style>",
            "<p>第二段正文。</p>",
            "<script>var x = 1 < 2;</script>",
            "<p>第三段正文。</p>",
        );
        let out = html_to_telegram_html(html);
        assert!(out.contains("第一段正文。"), "out: {out}");
        assert!(out.contains("第二段正文。"), "out: {out}");
        assert!(out.contains("第三段正文。"), "out: {out}");
        assert!(!out.contains("@media"), "css leaked: {out}");
        assert!(!out.contains("prefers-color-scheme"), "css leaked: {out}");
        assert!(!out.contains("rgba("), "css leaked: {out}");
        assert!(!out.contains("var x"), "js leaked: {out}");
    }

    #[test]
    fn non_rendered_blocks_match_case_and_attributes() {
        let html = r#"<STYLE type="text/css">.a{color:red}</STYLE><p>正文</p><script defer src="x.js">init()</script>"#;
        let out = html_to_telegram_html(html);
        assert_eq!(out, "正文");
        assert_eq!(html_to_plain(html), "正文");
    }

    #[test]
    fn unterminated_style_block_drops_to_end() {
        let html = "<p>正文</p><style>@media (prefers-color-scheme: dark) { .x { color: red; } }";
        let out = html_to_telegram_html(html);
        assert_eq!(out, "正文");
        assert_eq!(html_to_plain(html), "正文");
    }

    #[test]
    fn self_closing_style_tag_does_not_swallow_body() {
        let html = "<style/><p>正文</p><script src=\"x.js\"/><p>结尾</p>";
        let out = html_to_telegram_html(html);
        assert!(out.contains("正文"), "body lost: {out}");
        assert!(out.contains("结尾"), "tail lost: {out}");
    }

    #[test]
    fn bare_url_stops_before_cjk_punctuation_and_text() {
        let out = html_to_telegram_html("解锁：github.com/example/repo。这个项目同样使用漏洞。");
        assert!(
            out.contains(
                r#"<a href="https://github.com/example/repo">github.com/example/repo</a>。这个项目"#
            ),
            "out: {out}"
        );

        let out = html_to_telegram_html("见 github.com/example/repo这个项目");
        assert!(
            out.contains(
                r#"<a href="https://github.com/example/repo">github.com/example/repo</a>这个项目"#
            ),
            "out: {out}"
        );
    }

    #[test]
    fn bare_url_trims_ascii_prose_punctuation_and_keeps_balanced_parens() {
        let out = html_to_telegram_html("(https://example.com/a)");
        assert_eq!(
            out,
            r#"(<a href="https://example.com/a">https://example.com/a</a>)"#
        );
        let out = html_to_telegram_html("https://example.com/a_(b)");
        assert_eq!(
            out,
            r#"<a href="https://example.com/a_(b)">https://example.com/a_(b)</a>"#
        );
        let out = html_to_telegram_html("https://example.com/a.");
        assert_eq!(
            out,
            r#"<a href="https://example.com/a">https://example.com/a</a>."#
        );
    }

    #[test]
    fn bare_url_supports_scheme_www_tcn_and_domain_path() {
        let out = html_to_telegram_html(
            "http://example.com/a www.example.com/b t.cn/AX123 example.com/c",
        );
        assert!(
            out.contains(r#"<a href="http://example.com/a">http://example.com/a</a>"#),
            "out: {out}"
        );
        assert!(
            out.contains(r#"<a href="https://www.example.com/b">www.example.com/b</a>"#),
            "out: {out}"
        );
        assert!(
            out.contains(r#"<a href="https://t.cn/AX123">t.cn/AX123</a>"#),
            "out: {out}"
        );
        assert!(
            out.contains(r#"<a href="https://example.com/c">example.com/c</a>"#),
            "out: {out}"
        );
    }

    #[test]
    fn bare_url_query_ampersand_is_escaped_once() {
        let out = html_to_telegram_html("https://example.com/a?b=1&c=2，下一句");
        assert_eq!(
            out,
            r#"<a href="https://example.com/a?b=1&amp;c=2">https://example.com/a?b=1&amp;c=2</a>，下一句"#
        );
    }

    #[test]
    fn existing_anchor_is_not_double_linkified() {
        let out =
            html_to_telegram_html(r#"<a href="https://example.com/x">https://example.com/x</a>"#);
        assert_eq!(out.matches("<a ").count(), 1, "out: {out}");
        assert!(out.contains(r#"<a href="https://example.com/x">https://example.com/x</a>"#));
    }

    #[test]
    fn file_like_tokens_are_not_linkified() {
        let out = html_to_telegram_html("foo.txt/bar v1.2.3 user@example.com");
        assert!(!out.contains("<a "), "out: {out}");
        assert!(out.contains("foo.txt/bar"));
        assert!(out.contains("v1.2.3"));
        assert!(out.contains("user@example.com"));
    }

    #[test]
    fn overlong_bare_url_stays_plain_text() {
        let body = "a".repeat(2100);
        let url = format!("https://example.com/{body}");
        let out = html_to_telegram_html(&url);
        assert!(
            !out.contains("<a "),
            "overlong URL must not be linkified: {out}"
        );
        assert!(out.contains(&body), "visible URL text must be preserved");
    }

    #[test]
    fn media_href_checks_ignore_query_and_fragment() {
        assert!(is_video_href("https://cdn.example.com/v/clip.mp4#t=0.5"));
        assert!(is_media_href("https://cdn.example.com/p/pic.jpg#full"));
        assert!(!is_video_href("https://cdn.example.com/p/pic.jpg"));
        let out =
            html_to_telegram_html(r#"<a href="https://cdn.example.com/p/pic.jpg#full">pic</a>"#);
        assert!(
            !out.contains("pic.jpg"),
            "fragment media anchor must be stripped: {out}"
        );
    }

    #[test]
    fn rich_table_tokens_are_substituted_in_one_pass() {
        let tables = vec!["T0".to_string(), "T1".to_string()];
        let html = "\u{FFFE}TBL1\u{FFFE} \u{FFFE}TBL0\u{FFFE} \u{FFFE}TBL9\u{FFFE} \u{FFFE}TBLx\u{FFFE} \u{FFFE}";
        assert_eq!(
            substitute_table_tokens(html, &tables),
            "T1 T0 \u{FFFE}TBL9\u{FFFE} \u{FFFE}TBLx\u{FFFE} \u{FFFE}"
        );
        assert_eq!(substitute_table_tokens("plain", &tables), "plain");
        assert_eq!(substitute_table_tokens(html, &[]), html);
    }

    #[test]
    fn html_to_plain_uses_visible_text_decoder() {
        assert_eq!(html_to_plain("A&nbsp;B &mdash; C&hellip;"), "A B — C…");
        assert_eq!(html_to_plain("<b>x</b>&amp;lt;"), "x&lt;");
    }

    #[test]
    fn nbsp_and_named_entities_decoded_not_double_escaped() {
        let out = html_to_telegram_html("<p>作者：张三&nbsp;李四 &amp; 伙伴</p>");
        assert!(out.contains("张三 李四"), "nbsp not decoded: {out}");
        assert!(
            out.contains("&amp; 伙伴"),
            "ampersand not re-escaped: {out}"
        );
        assert!(!out.contains("nbsp"), "entity leaked: {out}");
    }

    #[test]
    fn blockquote_becomes_expandable_tg_blockquote() {
        let html = r#"转发语<br><blockquote> - 转发 <a href="https://weibo.com/n/某人">@某人</a>: 原博内容</blockquote>"#;
        let out = html_to_telegram_html(html);
        assert!(out.contains("<blockquote expandable>"), "out: {}", out);
        assert!(out.contains("</blockquote>"), "out: {}", out);
        assert!(out.contains("- 转发"), "out: {}", out);
        assert!(out.contains("原博内容"), "out: {}", out);
        assert!(
            out.contains(r#"<a href="https://weibo.com/n/某人">@某人</a>"#),
            "out: {}",
            out
        );
    }

    #[test]
    fn blockquote_readable_mode_with_style() {
        let html = r#"正文<br clear="both" /><div style="clear: both"></div><blockquote style="background: #80808010;border-top:1px solid #80808030;">原博文字</blockquote>"#;
        let out = html_to_telegram_html(html);
        assert!(out.contains("<blockquote expandable>"), "out: {}", out);
        assert!(out.contains("原博文字"), "out: {}", out);
        assert!(out.contains("</blockquote>"), "out: {}", out);
    }

    fn entry_with_body_html(body: &str) -> feed_rs::model::Entry {
        use feed_rs::model::{Content, Entry};
        Entry {
            id: "test".to_string(),
            title: None,
            updated: None,
            published: None,
            authors: Vec::new(),
            contributors: Vec::new(),
            content: Some(Content {
                body: Some(body.to_string()),
                content_type: "text/html".parse().unwrap(),
                length: None,
                src: None,
            }),
            links: Vec::new(),
            summary: None,
            categories: Vec::new(),
            media: Vec::new(),
            rights: None,
            source: None,
            language: None,
            base: None,
        }
    }

    #[test]
    fn entry_body_source_falls_back_when_content_is_blank() {
        use feed_rs::model::{Content, Entry, Text};
        let entry = Entry {
            id: "t".into(),
            title: None,
            updated: None,
            published: None,
            authors: Vec::new(),
            contributors: Vec::new(),
            content: Some(Content {
                body: Some("   \n\t ".into()),
                content_type: "text/html".parse().unwrap(),
                length: None,
                src: None,
            }),
            links: Vec::new(),
            summary: Some(Text {
                content_type: "text/plain".parse().unwrap(),
                src: None,
                content: "summary-text".into(),
            }),
            categories: Vec::new(),
            media: Vec::new(),
            rights: None,
            source: None,
            language: None,
            base: None,
        };
        assert_eq!(entry_body_source(&entry), "summary-text");
    }

    #[test]
    fn entry_link_skips_blank_and_unsafe_hrefs() {
        use feed_rs::model::{Entry, Link};
        let empty_link = |href: &str| Link {
            href: href.into(),
            target: None,
            rel: None,
            media_type: None,
            href_lang: None,
            title: None,
            length: None,
        };
        let entry = Entry {
            id: "t".into(),
            title: None,
            updated: None,
            published: None,
            authors: Vec::new(),
            contributors: Vec::new(),
            content: None,
            links: vec![
                empty_link("  "),
                empty_link(""),
                empty_link("javascript:alert(1)"),
                empty_link("https://example.com/x"),
            ],
            summary: None,
            categories: Vec::new(),
            media: Vec::new(),
            rights: None,
            source: None,
            language: None,
            base: None,
        };
        assert_eq!(entry_link(&entry).as_deref(), Some("https://example.com/x"));
        assert!(entry_link(&Entry {
            links: vec![empty_link(" ")],
            ..entry
        })
        .is_none());
    }

    #[test]
    fn entry_id_skips_blank_links_and_falls_back_to_distinct_ids() {
        use feed_rs::model::{Entry, Link, Text};
        let base = || Entry {
            id: String::new(),
            title: None,
            updated: None,
            published: None,
            authors: Vec::new(),
            contributors: Vec::new(),
            content: None,
            links: Vec::new(),
            summary: None,
            categories: Vec::new(),
            media: Vec::new(),
            rights: None,
            source: None,
            language: None,
            base: None,
        };
        let link = |href: &str| Link {
            href: href.into(),
            target: None,
            rel: None,
            media_type: None,
            href_lang: None,
            title: None,
            length: None,
        };
        let summary = |content: &str| {
            Some(Text {
                content_type: "text/plain".parse().unwrap(),
                src: None,
                content: content.into(),
            })
        };

        let with_blank_links = Entry {
            links: vec![link("  "), link(""), link("https://example.com/post")],
            ..base()
        };
        assert_eq!(entry_id(&with_blank_links), "https://example.com/post");

        let first = Entry {
            links: vec![link(" ")],
            summary: summary("first body"),
            ..base()
        };
        let second = Entry {
            links: vec![link("")],
            summary: summary("second body"),
            ..base()
        };
        let first_id = entry_id(&first);
        let second_id = entry_id(&second);
        assert!(first_id.starts_with("t:"), "got {first_id}");
        assert!(second_id.starts_with("t:"), "got {second_id}");
        assert_ne!(first_id, second_id);

        let explicit = Entry {
            id: "explicit-id".into(),
            ..base()
        };
        assert_eq!(entry_id(&explicit), "explicit-id");
    }

    #[test]
    fn entry_body_html_prerendered_preserves_formatting_strips_media() {
        let body = r#"<b>粗体</b> <i>斜体</i> <a href="https://x.com">链接</a><img src="https://img.example.com/a.jpg"><video src="https://v.example.com/b.mp4"></video><blockquote>引用</blockquote>"#;
        let entry = entry_with_body_html(body);
        let meta = crate::entrymeta::EntryMeta {
            prerendered_html: true,
            poll: None,
            retweet_images: Vec::new(),
        };
        let out = entry_body_html(&entry, 100_000, Some(&meta));
        assert!(out.contains("<b>粗体</b>"), "out: {}", out);
        assert!(out.contains("<i>斜体</i>"), "out: {}", out);
        assert!(
            out.contains(r#"<a href="https://x.com">链接</a>"#),
            "out: {}",
            out
        );
        assert!(
            out.contains("<blockquote>引用</blockquote>"),
            "out: {}",
            out
        );
        assert!(!out.contains("img.example.com"), "img leaked: {}", out);
        assert!(!out.contains("v.example.com"), "video leaked: {}", out);
    }

    #[test]
    fn entry_body_html_merges_email_mention_anchor() {
        let body = r#"发送至：user<a href="https://m.weibo.cn/n/example">@example</a>.com。"#;
        let entry = entry_with_body_html(body);
        let out = entry_body_html(&entry, 100_000, None);
        assert_eq!(out, "发送至：user@example.com。");
    }

    #[test]
    fn entry_body_html_prerendered_merges_email_mention_anchor() {
        let body = r#"发送至：user<a href="https://m.weibo.cn/n/example">@example</a>.com。"#;
        let entry = entry_with_body_html(body);
        let meta = crate::entrymeta::EntryMeta {
            prerendered_html: true,
            poll: None,
            retweet_images: Vec::new(),
        };
        let out = entry_body_html(&entry, 100_000, Some(&meta));
        assert_eq!(out, "发送至：user@example.com。");
    }

    #[test]
    fn entry_body_html_keeps_legit_weibo_mention() {
        let body = r#"关注<a href="https://m.weibo.cn/n/example">@example</a>获取更新"#;
        let entry = entry_with_body_html(body);
        let out = entry_body_html(&entry, 100_000, None);
        assert!(
            out.contains(r#"<a href="https://m.weibo.cn/n/example">@example</a>"#),
            "out: {out}"
        );
    }

    #[test]
    fn entry_body_html_no_meta_runs_generic_conversion() {
        let body = r#"普通文本<br>第二行<img src="https://img.example.com/a.jpg">"#;
        let entry = entry_with_body_html(body);
        let out = entry_body_html(&entry, 100_000, None);
        assert!(out.contains("普通文本"), "out: {}", out);
        assert!(out.contains("第二行"), "out: {}", out);
        assert!(!out.contains("img.example.com"), "img leaked: {}", out);
    }

    #[test]
    fn entry_body_html_escapes_plain_text_content() {
        let mut entry = entry_with_body_html("a < b > c & <b>raw</b> &amp;");
        entry.content.as_mut().unwrap().content_type = "text/plain".parse().unwrap();
        let out = entry_body_html(&entry, 100_000, None);
        assert!(out.contains("a &lt; b &gt; c"), "out: {out}");
        assert!(out.contains("&lt;b&gt;raw&lt;/b&gt;"), "out: {out}");
        assert!(!out.contains("<b>raw</b>"), "plain tag rendered: {out}");
        assert!(out.contains("&amp;amp;"), "extra decode: {out}");
    }

    #[test]
    fn overlong_anchor_href_degrades_to_text() {
        let href = format!("https://example.com/{}", "x".repeat(2100));
        let html = format!(r#"<a href="{href}">link text</a>"#);
        let out = html_to_telegram_html(&html);
        assert!(out.contains("link text"), "out: {out}");
        assert!(!out.contains("<a href"), "long href kept as anchor: {out}");
    }

    #[test]
    fn entry_title_fallback_is_localized() {
        let entry = crate::platforms::make_entry(
            "id".to_string(),
            String::new(),
            "author".to_string(),
            String::new(),
            "text/html",
            "https://example.com/1".to_string(),
            None,
        );
        assert_eq!(entry_title(&entry, Lang::Zh), "(无标题)");
        assert_eq!(entry_title(&entry, Lang::En), "(Untitled)");
    }

    #[test]
    fn plain_feed_url_normalization_is_conservative() {
        assert_eq!(
            normalize_plain_feed_url("HTTP://Example.COM/Feed.xml"),
            "http://example.com/Feed.xml"
        );
        assert_eq!(
            normalize_plain_feed_url("https://example.com:443/feed"),
            "https://example.com/feed"
        );
        assert_eq!(
            normalize_plain_feed_url("http://example.com:80/feed"),
            "http://example.com/feed"
        );
        assert_eq!(
            normalize_plain_feed_url("https://Example.com:8443/Feed?Q=A"),
            "https://example.com:8443/Feed?Q=A"
        );
        assert_eq!(
            normalize_plain_feed_url("https://example.com/feed/"),
            "https://example.com/feed/"
        );
        assert_eq!(
            normalize_plain_feed_url("http://user:pw@[::1]:8080/feed"),
            "http://user:pw@[::1]:8080/feed"
        );
        assert_eq!(normalize_plain_feed_url("not a url"), "not a url");
    }

    #[test]
    fn links_beyond_the_per_body_cap_fall_back_to_plain_text() {
        let mut html = String::new();
        for i in 0..(MAX_LINKS_PER_BODY + 25) {
            html.push_str(&format!("<a href=\"https://example.com/{i}\">t{i}</a> "));
        }
        let out = html_to_telegram_html(&html);
        assert!(out.contains(">t0</a>"), "first anchor must stay linked");
        let last = MAX_LINKS_PER_BODY + 24;
        assert!(
            !out.contains(&format!("https://example.com/{last}")),
            "overflow anchor href must be dropped"
        );
        assert!(
            out.contains(&format!("t{last}")),
            "overflow anchor text must survive"
        );
        assert_eq!(out.matches("<a href=").count(), MAX_LINKS_PER_BODY);
    }
}
