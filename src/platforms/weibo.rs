//! Weibo native fetcher: timeline cards, media, votes and markdown rendering.

use std::sync::LazyLock;

use anyhow::Context;
use feed_rs::model::Entry;
use jiff::{
    civil::{Date, DateTime, Time},
    tz::{Offset, TimeZone},
    Span, Timestamp,
};
use serde_json::Value;
use tracing::{debug, warn};

use crate::fetcher::FetchOptions;
use crate::i18n::{self, Lang};
use crate::state::AppState;

static RE_HREF_DQ: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r#"(?i)href\s*=\s*"(/[^"]*)""#).unwrap());
static RE_HREF_SQ: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)href\s*=\s*'(/[^']*)'").unwrap());

static CST: LazyLock<TimeZone> =
    LazyLock::new(|| TimeZone::fixed(Offset::from_hours(8).expect("valid UTC+8 offset")));

fn status_id_str(mblog: &Value) -> Option<String> {
    mblog["id"]
        .as_str()
        .map(|s| s.to_string())
        .or_else(|| mblog["id"].as_u64().map(|v| v.to_string()))
        .filter(|s| !s.is_empty())
}

// One priority list for every weibo video URL map (page_info and statuses/show).
pub(crate) fn best_video_url(urls: &Value) -> Option<String> {
    const URL_KEYS: &[&str] = &[
        "ultra",
        "hd",
        "high",
        "medium",
        "mp4_4k_mp4",
        "mp4_1080p_mp4",
        "mp4_720p_mp4",
        "hevc_mp4_hd",
        "mp4_hd_mp4",
        "mp4_ld_mp4",
    ];
    URL_KEYS
        .iter()
        .find_map(|k| urls[k].as_str().filter(|s| !s.is_empty()))
        .map(|s| s.to_string())
}

static RE_MD_ANCHOR: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?is)<a\b[^>]*>.*?</a>").unwrap());
static RE_MD_INLINE_CODE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"`([^`\n]+)`").unwrap());
static RE_MD_BOLD: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\*\*(.+?)\*\*").unwrap());
static RE_MD_STRIKE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"~~(.+?)~~").unwrap());
static RE_MD_ITALIC: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\*([^*\n]+)\*").unwrap());
static RE_MD_LINK: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\[([^\]]*)\]\(([^)]*)\)").unwrap());
static RE_SINAURL_MD: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"\[([^\]]+)\]\((https://weibo\.cn/sinaurl\?u=[^)]+)\)").unwrap()
});
static RE_SINAURL_HTML: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r#"(?is)<a\b[^>]*href\s*=\s*["'](https://weibo\.cn/sinaurl\?u=[^"']+)["'][^>]*>(.*?)</a>"#,
    )
    .unwrap()
});
pub fn is_weibo_url(url: &str) -> bool {
    parse_uid(url).is_some()
}

pub fn parse_uid(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let host = u.host_str()?.to_lowercase();
    let is_weibo_host = host == "weibo.com"
        || host == "www.weibo.com"
        || host == "m.weibo.com"
        || host == "weibo.cn"
        || host == "m.weibo.cn"
        || host == "www.weibo.cn";
    if !is_weibo_host {
        return None;
    }
    let segs: Vec<&str> = u.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segs.len() >= 2 && segs[0] == "u" {
        let uid = segs[1];
        if !uid.is_empty() && uid.len() <= 32 && uid.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Some(uid.to_string());
        }
    }
    None
}

pub async fn fetch_by_url(
    state: &AppState,
    url: String,
    opts: &FetchOptions<'_>,
) -> anyhow::Result<crate::fetcher::FetchResult> {
    let uid = parse_uid(&url)
        .ok_or_else(|| anyhow::anyhow!("invalid weibo user homepage URL: {}", url))?;
    fetch_weibo_user(state, &uid, opts).await
}

fn should_skip_detail(
    enrichment: &crate::fetcher::Enrichment,
    known_sent: Option<&std::collections::HashSet<String>>,
    mblog_id: &str,
) -> bool {
    match enrichment {
        crate::fetcher::Enrichment::Full => known_sent.is_some_and(|s| s.contains(mblog_id)),
        crate::fetcher::Enrichment::None => true,
        crate::fetcher::Enrichment::Target(_) => !enrichment.allows(mblog_id),
    }
}

pub async fn fetch_weibo_user(
    state: &AppState,
    uid: &str,
    opts: &FetchOptions<'_>,
) -> anyhow::Result<crate::fetcher::FetchResult> {
    let lang = opts.lang;
    let cookies = match state.get_cookie("weibo").await {
        Some(c) if !c.trim().is_empty() => c,
        _ => {
            anyhow::bail!(
                "weibo feeds require an admin-configured login credential (admin: configure it from the bot menu)"
            )
        }
    };

    let api = format!(
        "https://m.weibo.cn/api/container/getIndex?type=uid&value={}&containerid=107603{}",
        uid, uid
    );
    let resp = crate::platforms::api_get(
        state,
        &api,
        &[
            ("Cookie", cookies.clone()),
            ("Referer", format!("https://m.weibo.cn/u/{}", uid)),
            ("User-Agent", crate::state::MOBILE_BROWSER_UA.to_string()),
            ("Accept", "application/json, text/plain, */*".to_string()),
            ("MWeibo-Pwa", "1".to_string()),
        ],
        0,
    )
    .await
    .with_context(|| format!("weibo request failed: {}", api))?;

    let status = resp.status();
    if status == reqwest::StatusCode::NOT_MODIFIED {
        anyhow::bail!("weibo getIndex returned 304 without a conditional request");
    }
    if status.is_redirection() {
        let location = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let login_redirect = matches!(
            status,
            reqwest::StatusCode::FOUND
                | reqwest::StatusCode::SEE_OTHER
                | reqwest::StatusCode::TEMPORARY_REDIRECT
        ) && ["login", "passport", "signin", "sso", "visitor"]
            .iter()
            .any(|needle| location.contains(needle));
        if login_redirect {
            return Err(crate::platforms::auth_expired(
                "Weibo",
                format!("getIndex redirected to login (HTTP {})", status),
            ));
        }
        anyhow::bail!(
            "weibo getIndex redirected unexpectedly (HTTP {}, location: {})",
            status,
            if location.is_empty() {
                "<none>"
            } else {
                &location
            }
        );
    }
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(crate::platforms::auth_expired("Weibo", "HTTP 401"));
    }
    if status == reqwest::StatusCode::FORBIDDEN {
        let body = crate::fetcher::read_body_capped(resp, "weibo 403 body")
            .await
            .map_err(|e| anyhow::anyhow!("weibo 403 body read failed: {:#}", e))?;
        let text = String::from_utf8_lossy(&body);
        if text.contains("登录")
            || text.contains("验证")
            || text.to_ascii_lowercase().contains("login")
        {
            return Err(crate::platforms::auth_expired(
                "Weibo",
                format!("HTTP 403: {}", text.chars().take(200).collect::<String>()),
            ));
        }
        return Err(crate::platforms::rate_limited("Weibo", 403));
    }
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err(crate::platforms::rate_limited("Weibo", 429));
    }
    if !status.is_success() {
        return Err(crate::fetcher::http_status_error(
            status,
            format!("weibo HTTP {}", status),
        ));
    }

    let json: Value = crate::fetcher::read_json_capped(resp, "weibo getIndex").await?;
    if json.get("ok").and_then(|v| v.as_i64()) != Some(1) {
        let msg = json
            .get("msg")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        if msg.contains("登录") || msg.contains("验证") || msg.contains("login") {
            return Err(crate::platforms::auth_expired(
                "Weibo",
                format!("API returned an error: {}", msg),
            ));
        }
        anyhow::bail!("weibo API returned an error: {}", msg);
    }

    let data = &json["data"];

    let screen_name: Option<String> = data["userInfo"]["screen_name"]
        .as_str()
        .or_else(|| {
            data["cards"].as_array()?.iter().find_map(|c| {
                (c["card_type"].as_i64() == Some(9))
                    .then(|| c["mblog"]["user"]["screen_name"].as_str())
                    .flatten()
            })
        })
        .map(str::to_string);
    let author_name = screen_name.as_deref().unwrap_or("weibo");

    let cards_value = &data["cards"];
    let cards = cards_value.as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mut entries: Vec<Entry> = Vec::new();
    let mut metas: crate::entrymeta::MetaMap = std::collections::HashMap::new();
    let mut seen_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    const MAX_DETAIL_FETCHES_PER_FEED: usize = 20;
    let mut detail_budget = MAX_DETAIL_FETCHES_PER_FEED;

    for card in cards {
        let card_type = card["card_type"].as_i64().unwrap_or(0);
        if card_type != 9 {
            continue;
        }
        let mblog = &card["mblog"];
        if mblog.is_null() {
            continue;
        }
        let mblog_id = match status_id_str(mblog) {
            Some(id) => id,
            None => {
                warn!(uid = %uid, "skipped weibo item: missing id");
                continue;
            }
        };
        if !seen_ids.insert(mblog_id.clone()) {
            continue;
        }
        {
            let text = mblog["text"].as_str().unwrap_or("");
            tracing::debug!(
                mid = %mblog_id,
                is_vote = ?mblog["is_vote"].as_i64(),
                has_tcn = text.contains("t.cn/"),
                page_info_type = ?mblog["page_info"]["type"].as_str(),
                text_len = text.len(),
                "weibo mblog vote signals"
            );
        }
        let skip_detail = should_skip_detail(&opts.enrichment, opts.known_sent, &mblog_id);

        let mut owned_mblog: Option<Value> = None;
        let mut full_text: Option<String> = None;
        let mut rt_full_text: Option<String> = None;

        if !skip_detail && detail_budget > 0 && status_needs_detail(mblog) {
            detail_budget -= 1;
            if let Some(detail) = fetch_status_show(state, &cookies, &mblog_id).await {
                let m = owned_mblog.get_or_insert_with(|| mblog.clone());
                if m["isLongText"].as_bool() == Some(true) {
                    full_text = detail["text"]
                        .as_str()
                        .filter(|t| !t.is_empty())
                        .map(|t| t.to_string());
                }
                patch_pics(m, &detail);
            }
        }
        let current_rt = owned_mblog
            .as_ref()
            .map(|m| &m["retweeted_status"])
            .unwrap_or(&mblog["retweeted_status"]);
        if !skip_detail && detail_budget > 0 && status_needs_detail(current_rt) {
            detail_budget -= 1;
            let rt_mid = status_id_str(current_rt).unwrap_or_default();
            if let Some(detail) = fetch_status_show(state, &cookies, &rt_mid).await {
                let m = owned_mblog.get_or_insert_with(|| mblog.clone());
                if m["retweeted_status"]["isLongText"].as_bool() == Some(true) {
                    rt_full_text = detail["text"]
                        .as_str()
                        .filter(|t| !t.is_empty())
                        .map(|t| t.to_string());
                }
                patch_pics(&mut m["retweeted_status"], &detail);
            }
        }
        let mblog = owned_mblog.as_ref().unwrap_or(mblog);
        let vote_obj = if !skip_detail && detail_budget > 0 && mblog["is_vote"].as_i64() == Some(1)
        {
            detail_budget -= 1;
            fetch_vote_object(state, &cookies, &mblog_id).await
        } else {
            None
        };

        match mblog_to_entry(
            mblog,
            uid,
            author_name,
            full_text.as_deref(),
            rt_full_text.as_deref(),
            vote_obj.as_ref(),
            lang,
        ) {
            Some((e, meta)) => {
                if !meta.is_empty() {
                    metas.insert(e.id.clone(), meta);
                }
                entries.push(e);
            }
            None => {
                warn!(mblog_id = %mblog_id, uid = %uid, "mblog_to_entry returned None, entry silently dropped");
                continue;
            }
        }
    }

    crate::platforms::sort_entries_newest_first(&mut entries);

    // Zero entries with a non-empty or invalid card list signal a structure change; warn here, stale-zero guard catches silent death.
    if entries.is_empty() && (!cards.is_empty() || !cards_value.is_array()) {
        let types: Vec<i64> = cards
            .iter()
            .map(|c| c["card_type"].as_i64().unwrap_or(0))
            .collect();
        warn!(
            uid = %uid,
            cards = cards.len(),
            cards_is_array = cards_value.is_array(),
            card_types = ?types,
            "weibo getIndex produced zero entries (cards missing or card_type changed)"
        );
    }

    let mut result = crate::fetcher::FetchResult::platform(screen_name, entries);
    result.metas = metas;
    Ok(result)
}

fn is_non_photo_page(page_type: Option<&str>) -> bool {
    matches!(page_type, Some("video") | Some("live") | Some("article"))
}

fn status_needs_detail(mblog: &Value) -> bool {
    if mblog.is_null() {
        return false;
    }
    if mblog["isLongText"].as_bool() == Some(true) {
        return true;
    }
    if is_non_photo_page(mblog["page_info"]["type"].as_str()) {
        return false;
    }
    let pic_num = mblog["pic_num"].as_u64().unwrap_or(0);
    let pics_len = mblog["pics"]
        .as_array()
        .map(|a| a.len() as u64)
        .unwrap_or(0);
    pic_num > pics_len
}

fn patch_pics(mblog: &mut Value, detail: &Value) {
    let detail_len = detail["pics"].as_array().map(|a| a.len()).unwrap_or(0);
    let cur_len = mblog["pics"].as_array().map(|a| a.len()).unwrap_or(0);
    if detail_len > cur_len {
        mblog["pics"] = detail["pics"].clone();
    }
}

async fn get_weibo_json(
    state: &AppState,
    api: &str,
    cookies: &str,
    referer: &str,
    ua: &str,
    ctx: &str,
    warn_on_failure: bool,
) -> Option<Value> {
    let resp = match crate::platforms::api_get(
        state,
        api,
        &[
            ("Cookie", cookies.to_string()),
            ("Referer", referer.to_string()),
            ("User-Agent", ua.to_string()),
            ("Accept", "application/json, text/plain, */*".to_string()),
        ],
        crate::httpfollow::MAX_REDIRECTS,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            if warn_on_failure {
                warn!(ctx = ctx, error = %e, "weibo json request failed");
            } else {
                debug!(ctx = ctx, error = %e, "weibo json request failed");
            }
            return None;
        }
    };
    if !resp.status().is_success() {
        if warn_on_failure {
            warn!(ctx = ctx, status = %resp.status(), "weibo json non-success HTTP status");
        } else {
            debug!(ctx = ctx, status = %resp.status(), "weibo json non-success HTTP status");
        }
        return None;
    }
    match crate::fetcher::read_json_capped(resp, ctx).await {
        Ok(j) => Some(j),
        Err(e) => {
            if warn_on_failure {
                warn!(ctx = ctx, error = %e, "weibo json parse failed");
            } else {
                debug!(ctx = ctx, error = %e, "weibo json parse failed");
            }
            None
        }
    }
}

fn is_safe_mid(mid: &str) -> bool {
    !mid.is_empty() && mid.chars().all(|c| c.is_ascii_alphanumeric())
}

async fn fetch_vote_object(state: &AppState, cookies: &str, mid: &str) -> Option<Value> {
    if !is_safe_mid(mid) {
        warn!("fetch_vote_object: mid empty or unsafe, skipping");
        return None;
    }
    let api = format!("https://weibo.com/ajax/statuses/show?id={}", mid);

    let visitor = weibo_visitor_cookie(state).await;
    let mut attempts: Vec<(&str, &str, bool)> = Vec::new();
    if let Some(visitor) = visitor.as_deref() {
        attempts.push(("visitor", visitor, false));
    }
    if !cookies.trim().is_empty() {
        attempts.push(("user", cookies, true));
    }

    for (tier, cookie, warn_on_failure) in attempts {
        let ctx = format!("fetch_vote_object mid={} via={}", mid, tier);
        let Some(json) = get_weibo_json(
            state,
            &api,
            cookie,
            "https://weibo.com/",
            crate::state::BROWSER_UA,
            &ctx,
            warn_on_failure,
        )
        .await
        else {
            continue;
        };
        let vo = json["page_info"]["card_info"]["vote_object"].clone();
        if vo.is_null() {
            if warn_on_failure {
                warn!(mid = %mid, via = tier, "fetch_vote_object: vote_object not found in response (page_info.card_info.vote_object is null)");
            } else {
                debug!(mid = %mid, via = tier, "fetch_vote_object: no vote_object in visitor response, trying user cookie");
            }
            continue;
        }
        let has_question = vo["content"]
            .as_str()
            .map(|s| !s.is_empty())
            .unwrap_or(false);
        let option_count = vo["vote_list"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|v| {
                        v["content"]
                            .as_str()
                            .map(|s| !s.is_empty())
                            .unwrap_or(false)
                    })
                    .count()
            })
            .unwrap_or(0);
        if !has_question || option_count < 2 {
            if warn_on_failure {
                warn!(
                    mid = %mid,
                    via = tier,
                    has_question = has_question,
                    option_count = option_count,
                    "fetch_vote_object: vote_object incomplete (missing question or <2 options)"
                );
            } else {
                debug!(
                    mid = %mid,
                    via = tier,
                    has_question = has_question,
                    option_count = option_count,
                    "fetch_vote_object: vote_object incomplete in visitor response, trying user cookie"
                );
            }
            continue;
        }
        return Some(vo);
    }
    None
}

async fn fetch_status_show(state: &AppState, cookies: &str, mid: &str) -> Option<Value> {
    if !is_safe_mid(mid) {
        warn!("fetch_status_show: mid empty or unsafe, skipping (falling back to list data)");
        return None;
    }
    let api = format!("https://m.weibo.cn/statuses/show?id={}", mid);
    let ctx = format!("statuses/show mid={}", mid);
    let json = get_weibo_json(
        state,
        &api,
        cookies,
        "https://m.weibo.cn/",
        crate::state::MOBILE_BROWSER_UA,
        &ctx,
        true,
    )
    .await?;
    if json.get("ok").and_then(|v| v.as_i64()) != Some(1) {
        warn!(mid = %mid, msg = %json["msg"].as_str().unwrap_or(""), "statuses/show ok!=1, falling back to list data");
        return None;
    }
    let data = json["data"].clone();
    if data.is_null() {
        warn!(mid = %mid, "statuses/show data is null, falling back to list data");
        return None;
    }
    Some(data)
}

fn absolutize_hrefs(html: &str) -> String {
    let s = RE_HREF_DQ
        .replace_all(html, |caps: &regex::Captures| {
            format!("href=\"https://m.weibo.cn{}\"", &caps[1])
        })
        .to_string();
    RE_HREF_SQ
        .replace_all(&s, |caps: &regex::Captures| {
            format!("href='https://m.weibo.cn{}'", &caps[1])
        })
        .to_string()
}

fn decode_sinaurl(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let decoded = u.query_pairs().find(|(k, _)| k == "u")?.1.to_string();
    // Only Weibo-owned hosts may be followed when decoding sinaurl image URLs.
    if !decoded.starts_with("https://") {
        return None;
    }
    let parsed = url::Url::parse(&decoded).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !is_weibo_image_host(&host) {
        return None;
    }
    if !is_image_url(&decoded) {
        return None;
    }
    Some(decoded)
}

fn is_weibo_image_host(host: &str) -> bool {
    host == "sinaimg.cn"
        || host.ends_with(".sinaimg.cn")
        || host == "weibo.com"
        || host.ends_with(".weibo.com")
        || host == "weibo.cn"
        || host.ends_with(".weibo.cn")
}

fn is_image_url(url: &str) -> bool {
    if let Ok(parsed) = url::Url::parse(url) {
        if let Some(host) = parsed.host_str() {
            if host == "sinaimg.cn" || host.ends_with(".sinaimg.cn") {
                return true;
            }
        }
        let path = parsed.path();
        let lower = path.to_ascii_lowercase();
        return lower.ends_with(".jpg")
            || lower.ends_with(".jpeg")
            || lower.ends_with(".png")
            || lower.ends_with(".gif")
            || lower.ends_with(".webp")
            || lower.ends_with(".bmp");
    }
    false
}

fn extract_inline_images(text: &str, lang: Lang) -> (String, Vec<String>) {
    let mut urls: Vec<String> = Vec::new();

    let s = RE_SINAURL_HTML
        .replace_all(text, |caps: &regex::Captures| {
            let sinaurl = &caps[1];
            if let Some(real) = decode_sinaurl(sinaurl) {
                urls.push(real);
            }
            let label = crate::fetcher::html_to_plain(&caps[2]);
            let label = if label.trim().is_empty() {
                i18n::t(lang, "weibo_image_label").to_string()
            } else {
                label.trim().to_string()
            };
            format!(
                "<a href=\"{}\">{}</a>",
                crate::htmltext::escape_attr(sinaurl),
                crate::htmltext::escape_html(&label)
            )
        })
        .to_string();

    let s = RE_SINAURL_MD
        .replace_all(&s, |caps: &regex::Captures| {
            let sinaurl = &caps[2];
            if let Some(real) = decode_sinaurl(sinaurl) {
                urls.push(real);
            }
            format!(
                "<a href=\"{}\">{}</a>",
                crate::htmltext::escape_attr(sinaurl),
                crate::htmltext::escape_html(&caps[1])
            )
        })
        .to_string();

    (s, urls)
}

fn img_tag(url: &str) -> String {
    format!(
        "<img src=\"{}\" referrerpolicy=\"no-referrer\">",
        crate::htmltext::escape_attr(url)
    )
}

fn append_weibo_media(body: &mut String, mblog: &Value, owner_mid: &str) {
    let mut has_pics = false;
    if let Some(pics) = mblog["pics"].as_array() {
        for pic in pics {
            let url = pic["large"]["url"]
                .as_str()
                .or_else(|| pic["url"].as_str())
                .unwrap_or_default();
            if !url.is_empty() {
                body.push_str(&img_tag(url));
                has_pics = true;
            }
        }
    }
    if !has_pics {
        if let Some(url) = mblog["original_pic"].as_str().filter(|s| !s.is_empty()) {
            body.push_str(&img_tag(url));
            has_pics = true;
        } else {
            let pic_num = mblog["pic_num"].as_u64().unwrap_or(0);
            let is_non_photo = is_non_photo_page(mblog["page_info"]["type"].as_str());
            if pic_num > 0 && !is_non_photo {
                tracing::warn!(
                    mblog_id = %status_id_str(mblog).unwrap_or_default(),
                    uid = %mblog["user"]["id"].as_u64().map(|v| v.to_string()).unwrap_or_default(),
                    pic_num = pic_num,
                    page_info_type = ?mblog["page_info"]["type"].as_str(),
                    "weibo mblog has pic_num>0 but no extractable image URLs"
                );
            }
        }
    }

    let page_info = &mblog["page_info"];
    let page_pic_url = page_info["page_pic"]["url"]
        .as_str()
        .or_else(|| page_info["page_pic"].as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    if page_info["type"].as_str() == Some("video") {
        let media_info = &page_info["media_info"];
        let video_url = media_info["stream_url_hd"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| media_info["stream_url"].as_str().filter(|s| !s.is_empty()))
            .map(|s| s.to_string())
            .or_else(|| best_video_url(&page_info["urls"]))
            .unwrap_or_default();
        if !video_url.is_empty() {
            let owner_attr = if owner_mid.is_empty() {
                String::new()
            } else {
                format!(
                    " data-weibo-mid=\"{}\"",
                    crate::htmltext::escape_attr(owner_mid)
                )
            };
            if !page_pic_url.is_empty() {
                body.push_str(&format!(
                    "<video src=\"{}\"{} poster=\"{}\"></video>",
                    crate::htmltext::escape_attr(&video_url),
                    owner_attr,
                    crate::htmltext::escape_attr(page_pic_url)
                ));
            } else {
                body.push_str(&format!(
                    "<video src=\"{}\"{}></video>",
                    crate::htmltext::escape_attr(&video_url),
                    owner_attr
                ));
            }
        } else if !has_pics {
            let mblog_id = status_id_str(mblog).unwrap_or_default();
            let uid = mblog["user"]["id"]
                .as_u64()
                .map(|v| v.to_string())
                .unwrap_or_default();
            if page_pic_url.is_empty() {
                tracing::warn!(
                    mblog_id = %mblog_id,
                    uid = %uid,
                    "weibo video has no stream URL and no cover image; visual content lost"
                );
            } else {
                tracing::debug!(
                    mblog_id = %mblog_id,
                    uid = %uid,
                    "weibo video has no stream URL; falling back to the cover image"
                );
                body.push_str(&img_tag(page_pic_url));
            }
        }
    } else if !has_pics
        && !page_pic_url.is_empty()
        && matches!(page_info["type"].as_str(), Some("live") | Some("article"))
    {
        body.push_str(&img_tag(page_pic_url));
    }
}

fn mblog_to_entry(
    mblog: &Value,
    uid: &str,
    screen_name: &str,
    full_text: Option<&str>,
    rt_full_text: Option<&str>,
    vote_obj: Option<&Value>,
    lang: Lang,
) -> Option<(Entry, crate::entrymeta::EntryMeta)> {
    let id = status_id_str(mblog)?;
    let bid = mblog["bid"].as_str().unwrap_or(&id);

    let text =
        absolutize_hrefs(full_text.unwrap_or_else(|| mblog["text"].as_str().unwrap_or_default()));
    let text = strip_ui_icons(&text);

    let (text, main_inline_imgs) = extract_inline_images(&text, lang);

    let is_markdown = mblog["md_render_mark"].as_i64() == Some(1)
        || mblog["style_config"]["md_render_mark"].as_i64() == Some(1);
    let rt = &mblog["retweeted_status"];
    let rt_is_markdown = !rt.is_null()
        && (rt["md_render_mark"].as_i64() == Some(1)
            || rt["style_config"]["md_render_mark"].as_i64() == Some(1));
    let prerendered_html = is_markdown || rt_is_markdown;
    let text = if is_markdown {
        render_weibo_markdown(&text)
    } else if prerendered_html {
        // The body is emitted as prerendered Telegram HTML; sanitize the plain-HTML main post now.
        crate::fetcher::html_to_telegram_html(&text)
    } else {
        text
    };

    let mut body = text.clone();

    append_weibo_media(&mut body, mblog, &id);

    if !rt.is_null() {
        let rt_mid = status_id_str(rt).unwrap_or_default();
        let rt_user = rt["user"]["screen_name"]
            .as_str()
            .unwrap_or_else(|| i18n::t(lang, "weibo_deleted_user"));
        let rt_bid = rt["bid"].as_str().unwrap_or("");
        let rt_uid = rt["user"]["id"]
            .as_str()
            .map(|s| s.to_string())
            .or_else(|| rt["user"]["id"].as_u64().map(|v| v.to_string()))
            .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()));
        let rt_user_html = match rt_uid {
            Some(rt_uid) if !rt_bid.is_empty() => format!(
                "<a href=\"https://weibo.com/{}/{}\">@{}</a>",
                crate::htmltext::escape_attr(&rt_uid),
                crate::htmltext::escape_attr(rt_bid),
                crate::htmltext::escape_html(rt_user)
            ),
            Some(rt_uid) => format!(
                "<a href=\"https://weibo.com/u/{}\">@{}</a>",
                crate::htmltext::escape_attr(&rt_uid),
                crate::htmltext::escape_html(rt_user)
            ),
            None => format!("@{}", crate::htmltext::escape_html(rt_user)),
        };
        let rt_text = strip_ui_icons(&absolutize_hrefs(
            rt_full_text.unwrap_or_else(|| rt["text"].as_str().unwrap_or_default()),
        ));
        // Both branches must yield Telegram-safe HTML: the whole entry body is prerendered
        // when the outer post or the retweet is markdown, so nothing sanitizes it later.
        let rt_text = if rt_is_markdown {
            render_weibo_inline(&rt_text)
        } else {
            crate::fetcher::html_to_telegram_html(&rt_text)
        };
        let mut rt_body = rt_text.clone();
        append_weibo_media(&mut rt_body, rt, &rt_mid);
        if !rt_body.trim().is_empty() {
            body.push_str(&format!(
                "\n<blockquote>{} {}: {}</blockquote>",
                i18n::t(lang, "weibo_repost"),
                rt_user_html,
                rt_body
            ));
        }
    }

    let mut rt_images: Vec<String> = Vec::new();
    for img_url in &main_inline_imgs {
        let escaped = crate::htmltext::escape_attr(img_url);
        if body.contains(img_url.as_str()) || body.contains(escaped.as_str()) {
            continue;
        }
        rt_images.push(img_url.clone());
    }

    let poll_meta = vote_obj.and_then(|vo| {
        let question = vo["content"].as_str()?.to_string();
        if question.is_empty() {
            return None;
        }
        let options: Vec<String> = vo["vote_list"]
            .as_array()?
            .iter()
            .filter_map(|v| v["content"].as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect();
        if options.len() < 2 {
            return None;
        }
        let is_multi_select = vo["is_multi_select"].as_i64() == Some(1);
        Some(crate::entrymeta::PollData {
            question,
            options,
            is_multi_select,
        })
    });

    let published = parse_weibo_time(mblog["created_at"].as_str().unwrap_or(""));

    let plain = crate::fetcher::html_to_plain(&text);
    let title = crate::platforms::make_title(&plain, i18n::t(lang, "weibo_title_fallback"));

    let link_uid = mblog["user"]["id"]
        .as_u64()
        .map(|v| v.to_string())
        .unwrap_or_else(|| uid.to_string());
    let link = format!("https://weibo.com/{}/{}", link_uid, bid);

    let content_mime = "text/html";

    let meta = crate::entrymeta::EntryMeta {
        prerendered_html,
        poll: poll_meta,
        retweet_images: rt_images,
    };

    Some((
        crate::platforms::make_entry(
            id,
            title,
            screen_name.to_string(),
            body,
            content_mime,
            link,
            published,
        ),
        meta,
    ))
}

fn parse_weibo_time(s: &str) -> Option<Timestamp> {
    parse_weibo_time_at(s, Timestamp::now())
}

fn cst_timestamp(date: Date, time: Time, cst: &TimeZone) -> Option<Timestamp> {
    let dt = DateTime::new(
        date.year(),
        date.month(),
        date.day(),
        time.hour(),
        time.minute(),
        time.second(),
        time.subsec_nanosecond(),
    )
    .ok()?;
    cst.to_zoned_datetime(dt).ok().map(|z| z.timestamp())
}

fn cst_midnight(date: Date, cst: &TimeZone) -> Option<Timestamp> {
    cst.to_zoned_datetime(DateTime::from(date))
        .ok()
        .map(|z| z.timestamp())
}

fn parse_weibo_time_at(s: &str, now: Timestamp) -> Option<Timestamp> {
    if let Some(ts) = super::parse_ctime_timestamp(s) {
        return Some(ts);
    }
    if s == "刚刚" {
        return Some(now);
    }
    if let Some(m) = s.strip_suffix("分钟前") {
        if let Ok(n) = m.trim().parse::<i64>() {
            return now.checked_sub(Span::new().minutes(n)).ok();
        }
    }
    if let Some(m) = s.strip_suffix("小时前") {
        if let Ok(n) = m.trim().parse::<i64>() {
            return now.checked_sub(Span::new().hours(n)).ok();
        }
    }
    if let Some(hm) = s.strip_prefix("昨天 ") {
        if let Ok(t) = Time::strptime("%H:%M", hm) {
            let cst = CST.clone();
            let yesterday = now.to_zoned_datetime(cst.clone()).date().yesterday().ok()?;
            return cst_timestamp(yesterday, t, &cst);
        }
    }
    if s.len() == 5 && s.chars().nth(2) == Some('-') {
        let cst = CST.clone();
        let cst_now = now.to_zoned_datetime(cst.clone());
        let input = format!("{}-{}", cst_now.strftime("%Y"), s);
        if let Ok(md) = Date::strptime("%Y-%m-%d", &input) {
            let midnight = cst_midnight(md, &cst)?;
            if midnight > now.checked_add(Span::new().hours(24)).ok()? {
                let md = Date::new(md.year() - 1, md.month(), md.day()).ok()?;
                return cst_midnight(md, &cst);
            }
            return Some(midnight);
        }
    }
    if s.len() == 10 && s.chars().nth(4) == Some('-') && s.chars().nth(7) == Some('-') {
        let cst = CST.clone();
        if let Ok(d) = Date::strptime("%Y-%m-%d", s) {
            return cst_midnight(d, &cst);
        }
    }
    None
}

fn render_md_inline(text: &str) -> String {
    let mut codes: Vec<String> = Vec::new();
    let s = RE_MD_INLINE_CODE
        .replace_all(text, |caps: &regex::Captures| {
            let idx = codes.len();
            codes.push(caps[1].to_string());
            format!("\u{FFFE}C{}\u{FFFE}", idx)
        })
        .to_string();

    // Anchors are extracted after inline code spans so code content stays literal text.
    let mut anchors: Vec<String> = Vec::new();
    let s = RE_MD_ANCHOR
        .replace_all(&s, |caps: &regex::Captures| {
            let idx = anchors.len();
            anchors.push(crate::fetcher::html_to_telegram_html(&caps[0]));
            format!("\u{FFFE}A{}\u{FFFE}", idx)
        })
        .to_string();

    let mut links: Vec<(String, String)> = Vec::new();
    let s = RE_MD_LINK
        .replace_all(&s, |caps: &regex::Captures| {
            let idx = links.len();
            links.push((caps[1].to_string(), caps[2].to_string()));
            format!("\u{FFFE}L{}\u{FFFE}", idx)
        })
        .to_string();

    let s = crate::htmltext::escape_html(&crate::htmltext::decode_entities(&s));

    let s = RE_MD_BOLD.replace_all(&s, "<b>$1</b>").to_string();

    let s = RE_MD_STRIKE.replace_all(&s, "<s>$1</s>").to_string();

    let s = RE_MD_ITALIC.replace_all(&s, "<i>$1</i>").to_string();

    let code_html: Vec<String> = codes
        .iter()
        .map(|code| {
            format!(
                "<code>{}</code>",
                crate::htmltext::escape_html(&crate::htmltext::decode_entities(code))
            )
        })
        .collect();

    let mut dropped_urls: Vec<String> = Vec::new();
    let link_html: Vec<String> = links
        .iter()
        .map(|(link_text, url)| {
            let label = crate::htmltext::escape_html(&crate::htmltext::decode_entities(link_text));
            let href = crate::htmltext::decode_entities(url);
            if link_text.is_empty() || url.is_empty() {
                dropped_urls.push(url.clone());
                String::new()
            } else if crate::htmltext::is_safe_href(&href) {
                format!(
                    "<a href=\"{}\">{}</a>",
                    crate::htmltext::escape_attr(&href),
                    label
                )
            } else {
                label
            }
        })
        .collect();
    if !dropped_urls.is_empty() {
        warn!(
            count = dropped_urls.len(),
            urls = ?dropped_urls,
            "weibo markdown: dropped empty-label/empty-url links (URLs not rendered)"
        );
    }

    replace_md_tokens(&s, |key| {
        let (table_prefix, table): (&str, &[String]) = if key.starts_with('C') {
            ("C", &code_html)
        } else if key.starts_with('L') {
            ("L", &link_html)
        } else if key.starts_with('A') {
            ("A", &anchors)
        } else {
            return None;
        };
        let idx = key.strip_prefix(table_prefix)?.parse::<usize>().ok()?;
        table.get(idx).cloned()
    })
}

// Single-pass replacement for \u{FFFE}<kind><index>\u{FFFE} tokens (linear in input length).
fn replace_md_tokens(input: &str, mut lookup: impl FnMut(&str) -> Option<String>) -> String {
    const TOKEN: char = '\u{FFFE}';
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find(TOKEN) {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + TOKEN.len_utf8()..];
        let Some(end_rel) = after.find(TOKEN) else {
            out.push(TOKEN);
            rest = after;
            continue;
        };
        let key = &after[..end_rel];
        match lookup(key) {
            Some(replacement) => out.push_str(&replacement),
            None => {
                out.push(TOKEN);
                out.push_str(key);
                out.push(TOKEN);
            }
        }
        rest = &after[end_rel + TOKEN.len_utf8()..];
    }
    out.push_str(rest);
    out
}

fn render_weibo_inline(text: &str) -> String {
    let text = crate::fetcher::RE_BR.replace_all(text, "\n").to_string();
    text.split('\n')
        .map(|line| render_md_inline(line.trim()))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn render_weibo_markdown(text: &str) -> String {
    let mut text = text.to_string();
    text.retain(|c| c != '\u{FFFC}' && c != '\u{FFFE}');

    let text = crate::fetcher::RE_BR.replace_all(&text, "\n").to_string();

    let mut out_lines: Vec<String> = Vec::new();
    let mut bq_lines: Vec<String> = Vec::new();
    let mut in_code_block = false;
    let mut code_lines: Vec<String> = Vec::new();
    let mut code_lang = String::new();
    let mut pre_blocks: Vec<String> = Vec::new();

    let flush_bq = |out: &mut Vec<String>, bq: &mut Vec<String>| {
        if bq.is_empty() {
            return;
        }
        if out.last().map(|s| !s.is_empty()).unwrap_or(false) {
            out.push(String::new());
        }
        let content = bq.join("\n");
        out.push(format!("<blockquote>{}</blockquote>", content));
        out.push(String::new());
        bq.clear();
    };

    let flush_code =
        |out: &mut Vec<String>, code: &mut Vec<String>, lang: &str, pres: &mut Vec<String>| {
            if code.is_empty() && lang.is_empty() {
                return;
            }
            if out.last().map(|s| !s.is_empty()).unwrap_or(false) {
                out.push(String::new());
            }
            while code.last().map(|l| l.is_empty()).unwrap_or(false) {
                code.pop();
            }
            let content = code.join("\n");
            let open_tag = if lang.is_empty() {
                "<pre><code>".to_string()
            } else {
                format!(
                    "<pre><code class=\"language-{}\">",
                    crate::htmltext::escape_attr(lang)
                )
            };
            let html = format!(
                "{}{}</code></pre>",
                open_tag,
                crate::htmltext::escape_html(&crate::htmltext::decode_entities(&content))
            );
            let idx = pres.len();
            pres.push(html);
            out.push(format!("\u{FFFE}PB{}\u{FFFE}", idx));
            out.push(String::new());
            code.clear();
        };

    for line in text.split('\n') {
        let trimmed = line.trim();

        if in_code_block {
            if trimmed.starts_with("```") {
                flush_code(&mut out_lines, &mut code_lines, &code_lang, &mut pre_blocks);
                in_code_block = false;
                code_lang.clear();
            } else {
                code_lines.push(line.to_string());
            }
            continue;
        }
        if trimmed.starts_with("```") {
            if !bq_lines.is_empty() {
                flush_bq(&mut out_lines, &mut bq_lines);
            }
            in_code_block = true;
            code_lines.clear();
            code_lang = trimmed.strip_prefix("```").unwrap_or("").trim().to_string();
            continue;
        }

        if !bq_lines.is_empty() && !trimmed.starts_with('>') {
            flush_bq(&mut out_lines, &mut bq_lines);
        }

        if trimmed.is_empty() {
            out_lines.push(String::new());
        } else if let Some(content) = trimmed
            .strip_prefix("###### ")
            .or_else(|| trimmed.strip_prefix("##### "))
            .or_else(|| trimmed.strip_prefix("#### "))
            .or_else(|| trimmed.strip_prefix("### "))
            .or_else(|| trimmed.strip_prefix("## "))
            .or_else(|| trimmed.strip_prefix("# "))
        {
            out_lines.push(format!("<b>{}</b>", render_md_inline(content)));
        } else if trimmed.starts_with("> ") || trimmed == ">" {
            let content = trimmed.strip_prefix("> ").unwrap_or("");
            bq_lines.push(render_md_inline(content));
        } else if trimmed == "---" || trimmed == "***" || trimmed == "___" {
            out_lines.push("———————————".to_string());
        } else if let Some(content) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            out_lines.push(format!("• {}", render_md_inline(content)));
        } else {
            out_lines.push(render_md_inline(trimmed));
        }
    }

    if in_code_block {
        flush_code(&mut out_lines, &mut code_lines, &code_lang, &mut pre_blocks);
    }
    flush_bq(&mut out_lines, &mut bq_lines);

    let result = out_lines.join("\n");

    let result = crate::fetcher::RE_BLANK_LINES
        .replace_all(&result, "\n\n")
        .to_string();

    let result = replace_md_tokens(&result, |key| {
        let idx = key.strip_prefix("PB")?.parse::<usize>().ok()?;
        pre_blocks.get(idx).cloned()
    });

    result.trim().to_string()
}

fn strip_ui_icons(html: &str) -> String {
    let s = crate::fetcher::RE_IMG_ALT
        .replace_all(html, "$1")
        .to_string();

    let s = crate::fetcher::RE_IMG.replace_all(&s, "").to_string();

    convert_emoji_markers(&s)
}

const EMOJI_MAP: &[(&str, &str)] = &[
    ("[心]", "❤️"),
    ("[爱心]", "❤️"),
    ("[红心]", "❤️"),
    ("[给你小心心]", "💝"),
    ("[手指比心]", "🫰"),
    ("[赞]", "👍"),
    ("[赞啊]", "👍"),
    ("[给力]", "👍"),
    ("[good]", "👍"),
    ("[ok]", "👌"),
    ("[开心]", "😄"),
    ("[哈哈]", "😄"),
    ("[笑哈哈]", "😆"),
    ("[太开心]", "🥳"),
    ("[嘻嘻]", "😁"),
    ("[可爱]", "🥰"),
    ("[亲亲]", "😘"),
    ("[爱你]", "😍"),
    ("[色]", "😍"),
    ("[花心]", "😍"),
    ("[流鼻血]", "🤩"),
    ("[害羞]", "😊"),
    ("[微笑]", "🙂"),
    ("[挤眼]", "😜"),
    ("[馋嘴]", "😋"),
    ("[偷笑]", "🤭"),
    ("[阴险]", "😏"),
    ("[酷]", "😎"),
    ("[并不简单]", "🧐"),
    ("[思考]", "🤔"),
    ("[抱抱]", "🤗"),
    ("[笑哭]", "😂"),
    ("[笑cry]", "😂"),
    ("[允悲]", "😂"),
    ("[悲伤]", "😢"),
    ("[泪]", "😢"),
    ("[哭]", "😭"),
    ("[大哭]", "😭"),
    ("[泪奔]", "😭"),
    ("[难过]", "😞"),
    ("[失望]", "😞"),
    ("[伤心]", "💔"),
    ("[生气]", "😠"),
    ("[怒]", "😠"),
    ("[哼]", "😠"),
    ("[怒骂]", "🤬"),
    ("[骂]", "🤬"),
    ("[吃惊]", "😲"),
    ("[惊讶]", "😲"),
    ("[惊恐]", "😱"),
    ("[傻眼]", "😮"),
    ("[晕]", "😵"),
    ("[抓狂]", "😖"),
    ("[捂脸]", "🤦"),
    ("[黑线]", "😑"),
    ("[汗]", "😓"),
    ("[流汗]", "😓"),
    ("[可怜]", "🥺"),
    ("[鄙视]", "🖕"),
    ("[白眼]", "🙄"),
    ("[疑问]", "❓"),
    ("[衰]", "😩"),
    ("[困]", "😴"),
    ("[睡觉]", "😴"),
    ("[睡]", "😪"),
    ("[哈欠]", "🥱"),
    ("[无聊]", "🥱"),
    ("[感冒]", "😷"),
    ("[生病]", "🤒"),
    ("[吐]", "🤮"),
    ("[鼓掌]", "👏"),
    ("[打call]", "🙌"),
    ("[握手]", "🤝"),
    ("[抱拳]", "🙏"),
    ("[合十]", "🙏"),
    ("[作揖]", "🙏"),
    ("[祈祷]", "🙏"),
    ("[加油]", "💪"),
    ("[强]", "💪"),
    ("[威武]", "💪"),
    ("[胜利]", "✌️"),
    ("[耶]", "✌️"),
    ("[666]", "🤙"),
    ("[弱]", "👎"),
    ("[NO]", "✋"),
    ("[拳头]", "✊"),
    ("[haha]", "🤟"),
    ("[拜拜]", "👋"),
    ("[摊手]", "🤷"),
    ("[跪了]", "🧎"),
    ("[doge]", "🐶"),
    ("[二哈]", "🐕"),
    ("[喵喵]", "🐱"),
    ("[摸鱼撸猫]", "🐟🐱"),
    ("[熊猫]", "🐼"),
    ("[兔子]", "🐰"),
    ("[猪头]", "🐷"),
    ("[牛]", "🐂"),
    ("[吃瓜]", "🍉"),
    ("[瓜]", "🍉"),
    ("[酸]", "🍋"),
    ("[啤酒]", "🍺"),
    ("[干杯]", "🍻"),
    ("[可乐]", "🥤"),
    ("[蛋糕]", "🎂"),
    ("[棒棒糖]", "🍭"),
    ("[炸鸡腿]", "🍗"),
    ("[五仁月饼]", "🥮"),
    ("[太阳]", "☀️"),
    ("[月亮]", "🌙"),
    ("[圆月]", "🌕"),
    ("[星星]", "⭐"),
    ("[空星]", "★"),
    ("[彩虹]", "🌈"),
    ("[浮云]", "☁️"),
    ("[下雨]", "🌧️"),
    ("[微风]", "🍃"),
    ("[火]", "🔥"),
    ("[闪电]", "⚡"),
    ("[礼物]", "🎁"),
    ("[鲜花]", "💐"),
    ("[花]", "🌸"),
    ("[蜡烛]", "🕯️"),
    ("[钟]", "⏰"),
    ("[肥皂]", "🧼"),
    ("[绿丝带]", "🎗️"),
    ("[围脖]", "🧣"),
    ("[红包]", "🧧"),
    ("[钱]", "💰"),
    ("[发财]", "💰"),
    ("[100]", "💯"),
    ("[满分]", "💯"),
    ("[看涨]", "📈"),
    ("[看跌]", "📉"),
    ("[音乐]", "🎵"),
    ("[话筒]", "🎤"),
    ("[相机]", "📷"),
    ("[照相机]", "📷"),
    ("[视频]", "📹"),
    ("[飞机]", "✈️"),
    ("[火车]", "🚄"),
    ("[汽车]", "🚗"),
    ("[自行车]", "🚲"),
    ("[足球]", "⚽"),
    ("[篮球]", "🏀"),
    ("[奖杯]", "🏆"),
    ("[金牌]", "🥇"),
    ("[圣诞老人]", "🎅"),
    ("[全家福]", "👪"),
    ("[围观]", "👀"),
    ("[最右]", "→_→"),
    ("[文明遛狗]", "🐕"),
    ("[点亮平安灯]", "🏮"),
    ("[点亮橙色]", "🖐️"),
    ("[弗莱见钱眼开]", "🤑"),
    ("[骷髅]", "💀"),
    ("[嘘]", "🤫"),
    ("[闭嘴]", "🤐"),
    ("[awsl]", "🫠"),
    ("[丘比特]", "💘"),
    ("[中国赞]", "👍"),
    ("[举手]", "🙋"),
    ("[互粉]", "🤝"),
    ("[单身狗]", "🐶"),
    ("[右哼哼]", "😤"),
    ("[左哼哼]", "😤"),
    ("[哇]", "😲"),
    ("[坏笑]", "😏"),
    ("[奶瓶]", "🍼"),
    ("[委屈]", "🥺"),
    ("[小丑]", "🤡"),
    ("[开学季]", "🎒"),
    ("[彩虹屁]", "🌈💨"),
    ("[憧憬]", "🤩"),
    ("[打脸]", "🤕"),
    ("[抱一抱]", "🫂"),
    ("[杰瑞]", "🐭"),
    ("[求饶]", "🥺"),
    ("[污]", "🙈"),
    ("[汤姆]", "🐱"),
    ("[烟花]", "🎆"),
    ("[笑而不语]", "😏"),
    ("[舔屏]", "🤤"),
    ("[航天员]", "🧑‍🚀"),
    ("[苦涩]", "🥲"),
    ("[裂开]", "🤯"),
    ("[费解]", "🤨"),
    ("[雪花]", "❄️"),
    ("[顶]", "🔝"),
];

static RE_EMOJI_MARKER: LazyLock<regex::Regex> = LazyLock::new(|| {
    let alts: Vec<&str> = EMOJI_MAP.iter().map(|(k, _)| &k[1..k.len() - 1]).collect();
    let pattern = format!(r"\[(?:{})\]", alts.join("|"));
    regex::Regex::new(&pattern).unwrap()
});

static EMOJI_LOOKUP: LazyLock<std::collections::HashMap<&'static str, &'static str>> =
    LazyLock::new(|| EMOJI_MAP.iter().copied().collect());

fn convert_emoji_markers(text: &str) -> String {
    RE_EMOJI_MARKER
        .replace_all(text, |caps: &regex::Captures| {
            let m = caps.get(0).unwrap().as_str();
            EMOJI_LOOKUP.get(m).copied().unwrap_or(m).to_string()
        })
        .into_owned()
}

pub(crate) fn is_weibo_media_url(url: &str) -> bool {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_lowercase()))
        .is_some_and(|h| is_weibo_host(&h))
}

pub(crate) static MEDIA_ENRICH: super::MediaEnrich = super::MediaEnrich {
    matches_url: is_weibo_media_url,
    referer: Some("https://weibo.com/"),
    upgrade_image_url,
    enrich_video_url: |state, owner_mid, url| Box::pin(enrich_video_url(state, owner_mid, url)),
    video_owner_mid: Some(video_owner_mid),
    is_video_link: Some(is_video_link),
};

static RE_VIDEO_OWNER_MID: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r#"(?is)<video\b[^>]*?\bdata-weibo-mid\s*=\s*["']([^"']+)["']"#).unwrap()
});
static RE_VIDEO_CARD_TEXT: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"[\w\u4e00-\u9fff]+的微博视频").unwrap());

fn video_owner_mid(video_block: &str) -> Option<String> {
    RE_VIDEO_OWNER_MID
        .captures(video_block)
        .map(|c| c[1].to_string())
}

fn is_video_link(href: &str) -> bool {
    let raw = href.trim();
    let parsed = match url::Url::parse(raw) {
        Ok(u) => u,
        Err(_) if raw.starts_with("//") => match url::Url::parse(&format!("https:{raw}")) {
            Ok(u) => u,
            Err(_) => return false,
        },
        Err(_) => return false,
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host == "video.weibo.com" {
        return true;
    }
    matches!(host.as_str(), "weibo.com" | "www.weibo.com")
        && (parsed.path() == "/tv" || parsed.path().starts_with("/tv/"))
}

pub(crate) fn strip_video_card_text(text: &str) -> Option<String> {
    RE_VIDEO_CARD_TEXT
        .is_match(text)
        .then(|| RE_VIDEO_CARD_TEXT.replace_all(text, "").into_owned())
}

fn is_weibo_host(host: &str) -> bool {
    fn domain_or_subdomain(host: &str, domain: &str) -> bool {
        host == domain || host.ends_with(&format!(".{}", domain))
    }
    domain_or_subdomain(host, "sinaimg.cn")
        || domain_or_subdomain(host, "weibocdn.com")
        || domain_or_subdomain(host, "weibo.com")
        || domain_or_subdomain(host, "weibo.cn")
}

pub(crate) fn upgrade_image_url(url: &str) -> String {
    let Ok(mut u) = url::Url::parse(url) else {
        return url.to_string();
    };
    let Some(host) = u.host_str().map(|h| h.to_lowercase()) else {
        return url.to_string();
    };
    if !is_weibo_host(&host) {
        return url.to_string();
    }
    let segs: Vec<String> = u
        .path_segments()
        .map(|s| s.map(str::to_string).collect())
        .unwrap_or_default();
    if segs.is_empty() {
        return url.to_string();
    }
    if !is_weibo_size_seg(&segs[0]) {
        return url.to_string();
    }
    let mut new_segs = segs.clone();
    new_segs[0] = "large".to_string();
    let new_path = format!("/{}", new_segs.join("/"));
    u.set_path(&new_path);
    u.to_string()
}

fn is_weibo_size_seg(seg: &str) -> bool {
    const NAMED: [&str; 7] = [
        "thumbnail",
        "square",
        "bmiddle",
        "small",
        "orj360",
        "orj480",
        "large",
    ];
    if NAMED.contains(&seg) {
        return true;
    }
    let digits = seg
        .strip_prefix("bmw")
        .or_else(|| seg.strip_prefix("mw"))
        .or_else(|| seg.strip_prefix("orj"));
    matches!(digits, Some(d) if !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
}

pub(crate) async fn enrich_video_url(
    state: &AppState,
    owner_mid: Option<&str>,
    url: &str,
) -> String {
    let host = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_lowercase()))
        .unwrap_or_default();
    if !is_weibo_host(&host) {
        return url.to_string();
    }

    let Some(mid) = owner_mid.filter(|m| !m.is_empty() && m.chars().all(|c| c.is_ascii_digit()))
    else {
        return url.to_string();
    };
    let mid = mid.to_string();

    let user_cookies = state.get_cookie("weibo").await.unwrap_or_default();

    if let Some(visitor) = weibo_visitor_cookie(state).await {
        if let Some(hd) = weibo_hd_from_desktop_api(state, &mid, &visitor).await {
            return hd;
        }
    }
    if !user_cookies.is_empty() {
        if let Some(hd) = weibo_hd_from_desktop_api(state, &mid, &user_cookies).await {
            return hd;
        }
    }

    let api = format!("https://m.weibo.cn/statuses/show?id={}", mid);
    let Ok(resp) = crate::httpfollow::get_follow_redirects(
        state,
        &api,
        crate::httpfollow::HopPolicy::Trusted {
            allow: false,
            origin: None,
        },
        "weibo",
        crate::httpfollow::RedirectPolicy::Follow(crate::httpfollow::MAX_REDIRECTS),
        |client, cur_url, hop| {
            let mut req = client
                .get(cur_url)
                .header("Referer", "https://m.weibo.cn/")
                .header("User-Agent", crate::state::MOBILE_BROWSER_UA)
                .header("Accept", "application/json, text/plain, */*");
            if !user_cookies.is_empty()
                && (hop == 0 || crate::httpfollow::same_origin(cur_url, &api))
            {
                req = req.header("Cookie", user_cookies.as_str());
            }
            req
        },
    )
    .await
    else {
        return url.to_string();
    };
    let Ok(json) = crate::fetcher::read_json_capped(resp, "weibo HD mobile API").await else {
        return url.to_string();
    };

    let Some(urls) = json.pointer("/data/page_info/urls") else {
        return url.to_string();
    };
    if let Some(v) = best_video_url(urls) {
        debug!(mid = %mid, url = %v, "weibo HD video resolved (mobile api)");
        return v;
    }
    url.to_string()
}

pub(crate) async fn weibo_visitor_cookie(state: &AppState) -> Option<String> {
    const TTL: std::time::Duration = std::time::Duration::from_secs(3600);
    const NEGATIVE_TTL: std::time::Duration = std::time::Duration::from_secs(60);

    {
        let guard = state.weibo_visitor_cookie.lock().await;
        if let Some((cookie, ts)) = guard.as_ref() {
            let ttl = if cookie.is_empty() { NEGATIVE_TTL } else { TTL };
            if ts.elapsed() < ttl {
                return if cookie.is_empty() {
                    None
                } else {
                    Some(cookie.clone())
                };
            }
        }
    }

    let _handshake = state.weibo_visitor_cookie_fetch.lock().await;
    {
        let guard = state.weibo_visitor_cookie.lock().await;
        if let Some((cookie, ts)) = guard.as_ref() {
            let ttl = if cookie.is_empty() { NEGATIVE_TTL } else { TTL };
            if ts.elapsed() < ttl {
                return if cookie.is_empty() {
                    None
                } else {
                    Some(cookie.clone())
                };
            }
        }
    }
    let cookie = fetch_visitor_cookie(state).await;
    {
        let mut guard = state.weibo_visitor_cookie.lock().await;
        *guard = Some((
            cookie.clone().unwrap_or_default(),
            std::time::Instant::now(),
        ));
    }
    cookie
}

async fn fetch_visitor_cookie(state: &AppState) -> Option<String> {
    let gen_url = "https://passport.weibo.com/visitor/genvisitor";
    let fp = r#"{"os":"1","browser":"Chrome130,0,0,0","fonts":"undefined","screenInfo":"1920*1080*24","plugins":""}"#;
    let body = format!("cb=gen_callback&fp={}", urlencoding(fp));
    let resp = crate::httpfollow::get_follow_redirects(
        state,
        gen_url,
        crate::httpfollow::HopPolicy::Trusted {
            allow: false,
            origin: None,
        },
        "weibo",
        crate::httpfollow::RedirectPolicy::Follow(crate::httpfollow::MAX_REDIRECTS),
        |client, cur_url, _hop| {
            client
                .post(cur_url)
                .header("Referer", "https://weibo.com/")
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(body.clone())
        },
    )
    .await
    .ok()?;
    let body = crate::fetcher::read_body_capped(resp, "weibo visitor genvisitor")
        .await
        .ok()?;
    let text = String::from_utf8_lossy(&body).into_owned();

    let json_str = text
        .strip_prefix("gen_callback(")
        .and_then(|s| s.strip_suffix(");"))
        .or_else(|| {
            text.strip_prefix("gen_callback(")
                .and_then(|s| s.strip_suffix(")"))
        })?;
    let data: serde_json::Value = serde_json::from_str(json_str).ok()?;
    let tid = data.pointer("/data/tid").and_then(|v| v.as_str())?;
    let new_tid = data
        .pointer("/data/new_tid")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let confidence = data
        .pointer("/data/confidence")
        .and_then(|v| v.as_i64())
        .unwrap_or(100);

    let w = if new_tid { 3 } else { 2 };
    let incarnate_url = format!(
        "https://passport.weibo.com/visitor/visitor?a=incarnate&t={}&w={}&c={:03}&gc=&cb=cross_domain&from=weibo&_rand=0.{}",
        urlencoding(tid), w, confidence,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(123456789)
    );
    let resp2 = crate::httpfollow::get_follow_redirects(
        state,
        &incarnate_url,
        crate::httpfollow::HopPolicy::Trusted {
            allow: false,
            origin: None,
        },
        "weibo",
        crate::httpfollow::RedirectPolicy::Follow(crate::httpfollow::MAX_REDIRECTS),
        |client, cur_url, _hop| client.get(cur_url).header("Referer", "https://weibo.com/"),
    )
    .await
    .ok()?;

    let mut sub = String::new();
    let mut subp = String::new();
    for value in resp2.headers().get_all("set-cookie") {
        let Ok(s) = value.to_str() else { continue };
        if let Some(v) = crate::htmltext::extract_cookie_value(s, "SUB") {
            sub = v;
        } else if let Some(v) = crate::htmltext::extract_cookie_value(s, "SUBP") {
            subp = v;
        }
    }
    if sub.is_empty() {
        debug!("weibo visitor cookie: incarnate returned no SUB");
        return None;
    }
    let cookie = if subp.is_empty() {
        format!("SUB={}", sub)
    } else {
        format!("SUB={}; SUBP={}", sub, subp)
    };
    debug!("weibo visitor cookie obtained (fresh handshake)");
    Some(cookie)
}

fn urlencoding(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

fn hd_pixel_count(w: i64, h: i64) -> Option<i64> {
    if w <= 0 || h <= 0 {
        return None;
    }
    w.checked_mul(h)
}

async fn weibo_hd_from_desktop_api(state: &AppState, mid: &str, cookies: &str) -> Option<String> {
    let api = format!("https://weibo.com/ajax/statuses/show?id={}", mid);
    let resp = crate::httpfollow::get_follow_redirects(
        state,
        &api,
        crate::httpfollow::HopPolicy::Trusted {
            allow: false,
            origin: None,
        },
        "weibo",
        crate::httpfollow::RedirectPolicy::Follow(crate::httpfollow::MAX_REDIRECTS),
        |client, cur_url, hop| {
            let mut req = client
                .get(cur_url)
                .header("Referer", "https://weibo.com/")
                .header("Accept", "application/json, text/plain, */*")
                .header("X-Requested-With", "XMLHttpRequest");
            if !cookies.is_empty() && (hop == 0 || crate::httpfollow::same_origin(cur_url, &api)) {
                req = req.header("Cookie", cookies);
            }
            req
        },
    )
    .await
    .ok()?;
    let json = crate::fetcher::read_json_capped(resp, "weibo HD playback API")
        .await
        .ok()?;

    let list = json
        .pointer("/page_info/media_info/playback_list")
        .and_then(|v| v.as_array())?;

    let mut best: Option<(i64, i64, &str)> = None;
    for item in list {
        let Some(pi) = item.get("play_info") else {
            continue;
        };
        let vurl = pi.get("url").and_then(|v| v.as_str()).unwrap_or("");
        if vurl.is_empty() {
            continue;
        }
        let label = pi.get("label").and_then(|v| v.as_str()).unwrap_or("");
        if label.starts_with("scrubber") {
            continue;
        }
        let w = pi.get("width").and_then(|v| v.as_i64()).unwrap_or(0);
        let h = pi.get("height").and_then(|v| v.as_i64()).unwrap_or(0);
        let bitrate = pi.get("bitrate").and_then(|v| v.as_i64()).unwrap_or(0);
        let Some(pixels) = hd_pixel_count(w, h) else {
            continue;
        };
        let better = match &best {
            None => true,
            Some((bp, bb, _)) => pixels > *bp || (pixels == *bp && bitrate > *bb),
        };
        if better {
            best = Some((pixels, bitrate, vurl));
        }
    }

    if let Some((pixels, bitrate, vurl)) = best {
        debug!(mid = %mid, pixels = pixels, bitrate = bitrate, "weibo HD video resolved (desktop api)");
        Some(vurl.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_link_matches_exact_host_and_path_only() {
        for href in [
            "https://video.weibo.com/show?fid=1034:1",
            "//video.weibo.com/show?fid=1034:1",
            "https://VIDEO.WEIBO.COM./show?fid=1034:1",
            "https://weibo.com/tv/show/1034:1",
            "https://www.weibo.com/tv/v/abc",
            "https://weibo.com/tv",
        ] {
            assert!(is_video_link(href), "should match: {href}");
        }
        for href in [
            "https://example.com/x.jpg?ref=https://weibo.com/tv/show/1034:1",
            "https://evil.example/video.weibo.com/show",
            "https://video.weibo.com.evil.example/show",
            "https://weibo.com/tv/../status/abc",
            "https://weibo.com/status/abc?next=https://weibo.com/tv/show/1",
            "https://notvideo.weibo.com/show",
            "https://weibo.com@evil/tv/show",
            "javascript:https://video.weibo.com/show",
            "/tv/show/1034:1",
        ] {
            assert!(!is_video_link(href), "should not match: {href}");
        }
    }

    #[test]
    fn enrichment_controls_detail_scope() {
        use crate::fetcher::Enrichment;

        let known = std::collections::HashSet::from(["m1".to_string()]);
        assert!(should_skip_detail(&Enrichment::None, None, "m1"));
        assert!(should_skip_detail(&Enrichment::None, Some(&known), "m2"));
        assert!(!should_skip_detail(&Enrichment::Full, None, "m1"));
        assert!(!should_skip_detail(&Enrichment::Full, Some(&known), "m2"));
        assert!(should_skip_detail(&Enrichment::Full, Some(&known), "m1"));
        let target = Enrichment::Target("m1".to_string());
        assert!(!should_skip_detail(&target, Some(&known), "m1"));
        assert!(should_skip_detail(&target, None, "m2"));
    }

    #[test]
    fn parse_uid_valid() {
        assert_eq!(
            parse_uid("https://weibo.com/u/1234567890"),
            Some("1234567890".into())
        );
        assert_eq!(parse_uid("https://www.weibo.com/u/123"), Some("123".into()));
        assert_eq!(
            parse_uid("https://m.weibo.cn/u/456?tab=2"),
            Some("456".into())
        );
    }

    #[test]
    fn cover_only_page_types_do_not_trigger_detail_or_warn() {
        for t in ["video", "live", "article"] {
            assert!(
                is_non_photo_page(Some(t)),
                "{t} counts a cover, not a pics entry"
            );
        }
        assert!(!is_non_photo_page(Some("normal")));
        assert!(!is_non_photo_page(None));
        let mblog = serde_json::json!({
            "pic_num": 1,
            "pics": [],
            "page_info": { "type": "article" }
        });
        assert!(
            !status_needs_detail(&mblog),
            "article cover must not cause a detail fetch"
        );
    }

    #[test]
    fn parse_uid_invalid() {
        assert_eq!(parse_uid("https://weibo.com/u/"), None);
        assert_eq!(parse_uid("https://weibo.com/n/某人"), None);
        assert_eq!(parse_uid("https://rsshub.example.com/weibo/user/123"), None);
        assert_eq!(parse_uid("https://weibo.com/1000000001/AbCdEfGhI"), None);
    }

    #[test]
    fn absolutize_hrefs_makes_relative_links_absolute() {
        let html = "回复<a href='/n/某人'>@某人</a>:<a href=\"/search?containerid=100103type%3D1%26q%3D%23话题%23\">#话题#</a><a href=\"/status/123\">全文</a>";
        let out = absolutize_hrefs(html);
        assert!(
            out.contains("href='https://m.weibo.cn/n/某人'"),
            "out: {}",
            out
        );
        assert!(
            out.contains(
                "href=\"https://m.weibo.cn/search?containerid=100103type%3D1%26q%3D%23话题%23\""
            ),
            "out: {}",
            out
        );
        assert!(
            out.contains("href=\"https://m.weibo.cn/status/123\""),
            "out: {}",
            out
        );
        let abs = "<a href=\"https://weibo.com/n/x\">@x</a>";
        assert_eq!(absolutize_hrefs(abs), abs);
    }

    fn cst_at(year: i16, month: i8, day: i8, hour: i8, minute: i8) -> Timestamp {
        let cst = CST.clone();
        let dt = DateTime::new(year, month, day, hour, minute, 0, 0).unwrap();
        cst.to_zoned_datetime(dt).unwrap().timestamp()
    }

    #[test]
    fn parse_weibo_time_absolute() {
        let t = parse_weibo_time("Fri Sep 25 20:09:08 +0800 2026");
        let expected = "2026-09-25T12:09:08Z".parse::<Timestamp>().unwrap();
        assert_eq!(t, Some(expected));
        let t2 = parse_weibo_time("Mon Sep 25 20:09:08 +0800 2026");
        assert_eq!(t2, Some(expected));
    }

    #[test]
    fn parse_weibo_time_relative() {
        let now = Timestamp::now();
        let t = parse_weibo_time("刚刚").expect("just-now form should parse");
        let delta = (t.as_second() - now.as_second()).abs();
        assert!(
            delta <= 2,
            "just-now form should be ~now, got delta {}s",
            delta
        );
        let t = parse_weibo_time("10分钟前").expect("10-minutes-ago form should parse");
        let expected = now.checked_sub(Span::new().minutes(10)).unwrap();
        let delta = (t.as_second() - expected.as_second()).abs();
        assert!(delta <= 2, "10-minutes-ago offset wrong by {}s", delta);
        let t = parse_weibo_time("3小时前").expect("3-hours-ago form should parse");
        let expected = now.checked_sub(Span::new().hours(3)).unwrap();
        let delta = (t.as_second() - expected.as_second()).abs();
        assert!(delta <= 2, "3-hours-ago offset wrong by {}s", delta);
    }

    #[test]
    fn parse_weibo_time_yesterday() {
        let yesterday = Timestamp::now()
            .to_zoned_datetime(CST.clone())
            .date()
            .yesterday()
            .unwrap();
        let t = parse_weibo_time("昨天 08:30").expect("yesterday form should parse");
        let expected = cst_at(yesterday.year(), yesterday.month(), yesterday.day(), 8, 30);
        assert_eq!(t, expected);
    }

    #[test]
    fn parse_weibo_time_mm_dd_past() {
        let year = Timestamp::now()
            .to_zoned_datetime(CST.clone())
            .date()
            .year();
        let t = parse_weibo_time("01-01").expect("01-01 should parse");
        let expected = cst_at(year, 1, 1, 0, 0);
        assert_eq!(t, expected);
    }

    #[test]
    fn parse_weibo_time_mm_dd_cross_year() {
        let now_date = Timestamp::now().to_zoned_datetime(CST.clone()).date();
        let target = now_date.checked_add(Span::new().days(30)).unwrap();
        let mmdd = format!("{:02}-{:02}", target.month(), target.day());
        let t = parse_weibo_time(&mmdd).unwrap_or_else(|| panic!("{} should parse", mmdd));
        let expected_year = if target.year() == now_date.year() {
            now_date.year() - 1
        } else {
            now_date.year()
        };
        let expected = cst_at(expected_year, target.month(), target.day(), 0, 0);
        assert_eq!(t, expected, "mmdd={}", mmdd);
    }

    #[test]
    fn parse_weibo_time_mm_dd_cst_new_year() {
        let now = TimeZone::UTC
            .to_zoned_datetime(DateTime::new(2025, 12, 31, 16, 30, 0, 0).unwrap())
            .unwrap()
            .timestamp();
        let t = parse_weibo_time_at("01-01", now).expect("01-01 should parse");
        let expected = cst_at(2026, 1, 1, 0, 0);
        assert_eq!(t, expected);
    }

    #[test]
    fn parse_weibo_time_full_date() {
        let now = Timestamp::now();
        let t = parse_weibo_time_at("2024-03-05", now).expect("YYYY-MM-DD should parse");
        let expected = cst_at(2024, 3, 5, 0, 0);
        assert_eq!(t, expected);
    }

    #[test]
    fn strip_tags_works() {
        assert_eq!(
            crate::fetcher::html_to_plain("<a href=\"x\">hello</a><br/>world"),
            "hello world"
        );
    }

    #[test]
    fn strip_ui_icons_preserves_emoji_alt_and_removes_icons() {
        let html = r#"今天心情<img alt="[酷]" src="https://face.t.sinajs.cn/t4/cool.png">不错"#;
        let out = strip_ui_icons(html);
        assert_eq!(out, "今天心情😎不错");

        let html2 = r#"看视频<img src="https://h5.sinaimg.cn/upload/2015/09/25/3/timeline_card_small_video_default.png">结束"#;
        let out2 = strip_ui_icons(html2);
        assert_eq!(out2, "看视频结束");

        let html3 = r#"<img alt="[doge]" src="https://face.t.sinajs.cn/doge.png"><img src="https://h5.sinaimg.cn/upload/icon.png">"#;
        let out3 = strip_ui_icons(html3);
        assert_eq!(out3, "🐶");

        let html3b = r#"<img alt="[打call]" src="https://face.t.sinajs.cn/x.png">"#;
        assert_eq!(strip_ui_icons(html3b), "🙌");

        let html4 = r#"<img alt="[某平台专属表情]" src="https://face.t.sinajs.cn/x.png">"#;
        let out4 = strip_ui_icons(html4);
        assert_eq!(out4, "[某平台专属表情]");

        let html5 = r#"<img alt="[awsl]" src="https://face.t.sinajs.cn/x.png">"#;
        assert_eq!(strip_ui_icons(html5), "🫠");

        let html6 = r#"<img alt="[彩虹屁]" src="https://face.t.sinajs.cn/x.png">"#;
        assert_eq!(strip_ui_icons(html6), "🌈💨");

        let html7 = r#"<img alt="[航天员]" src="https://face.t.sinajs.cn/x.png">"#;
        assert_eq!(strip_ui_icons(html7), "🧑‍🚀");

        let html8 = r#"<img alt="[揣手]" src="https://face.t.sinajs.cn/x.png">"#;
        assert_eq!(strip_ui_icons(html8), "[揣手]");
    }

    #[test]
    fn extract_inline_images_html_plain_form() {
        let html = r#"前文<a href="https://weibo.cn/sinaurl?u=https%3A%2F%2Fwx2.sinaimg.cn%2Flarge%2Fabc.jpg">查看图片</a>后文"#;
        let (text, urls) = extract_inline_images(html, Lang::Zh);
        assert_eq!(urls, vec!["https://wx2.sinaimg.cn/large/abc.jpg"]);
        assert!(text.contains(r#"<a href="https://weibo.cn/sinaurl?u=https%3A%2F%2Fwx2.sinaimg.cn%2Flarge%2Fabc.jpg">查看图片</a>"#), "text: {}", text);
        assert!(text.starts_with("前文"));
        assert!(text.ends_with("后文"));
    }

    #[test]
    fn extract_inline_images_empty_label_is_localized() {
        let html = r#"<a href="https://weibo.cn/sinaurl?u=https%3A%2F%2Fwx2.sinaimg.cn%2Flarge%2Fabc.jpg"></a>"#;
        let (zh, _) = extract_inline_images(html, Lang::Zh);
        assert!(zh.contains(">查看图片</a>"), "zh: {}", zh);
        let (en, _) = extract_inline_images(html, Lang::En);
        assert!(en.contains(">View image</a>"), "en: {}", en);
    }

    #[test]
    fn extract_inline_images_html_span_wrapped_form() {
        let html = r#"就是抖包袱！ <a  href="https://weibo.cn/sinaurl?u=https%3A%2F%2Fwx2.sinaimg.cn%2Flarge%2F53899d01ly1ihrm04xdknj219a19a1ky.jpg" data-hide=""><span class='url-icon'></span><span class="surl-text">查看图片</span></a>"#;
        let (text, urls) = extract_inline_images(html, Lang::Zh);
        assert_eq!(
            urls,
            vec!["https://wx2.sinaimg.cn/large/53899d01ly1ihrm04xdknj219a19a1ky.jpg"]
        );
        assert!(text.starts_with("就是抖包袱！ "), "text: {}", text);
        assert!(text.contains("查看图片</a>"), "text: {}", text);
        assert!(!text.contains("url-icon"), "text: {}", text);

        let html2 = r#"转发下？ <a  href="https://weibo.cn/sinaurl?u=https%3A%2F%2Fwx4.sinaimg.cn%2Flarge%2Fbaf3936fgy1ii0h79kjtej20u02run9s.jpg" data-hide=""><span class='url-icon'></span><span class="surl-text">评论配图</span></a>"#;
        let (text2, urls2) = extract_inline_images(html2, Lang::Zh);
        assert_eq!(
            urls2,
            vec!["https://wx4.sinaimg.cn/large/baf3936fgy1ii0h79kjtej20u02run9s.jpg"]
        );
        assert!(text2.contains("评论配图</a>"), "text: {}", text2);
        assert!(!text2.contains("url-icon"), "text: {}", text2);
    }

    #[test]
    fn extract_inline_images_markdown_form() {
        let md = "看这里 [查看图片](https://weibo.cn/sinaurl?u=https%3A%2F%2Fwx1.sinaimg.cn%2Flarge%2Fdef.jpg) 完";
        let (text, urls) = extract_inline_images(md, Lang::Zh);
        assert_eq!(urls, vec!["https://wx1.sinaimg.cn/large/def.jpg"]);
        assert!(text.contains("查看图片</a>"), "text: {}", text);
    }

    #[test]
    fn extract_inline_images_non_http_u_ignored() {
        let html = r#"<a href="https://weibo.cn/sinaurl?u=javascript%3Aalert(1)">查看图片</a>"#;
        let (_text, urls) = extract_inline_images(html, Lang::Zh);
        assert!(urls.is_empty(), "urls: {:?}", urls);
    }

    #[test]
    fn extract_inline_images_non_image_url_filtered() {
        let html = r#"正文<a href="https://weibo.cn/sinaurl?u=https%3A%2F%2Fwww.peopleapp.com%2Farticle%2F12345">网页链接</a>结尾"#;
        let (text, urls) = extract_inline_images(html, Lang::Zh);
        assert!(
            urls.is_empty(),
            "non-image URL must be filtered, got: {:?}",
            urls
        );
        assert!(text.contains("网页链接</a>"), "text: {}", text);
    }

    #[test]
    fn extract_inline_images_sinaimg_no_extension_accepted() {
        let html = r#"<a href="https://weibo.cn/sinaurl?u=https%3A%2F%2Fwx1.sinaimg.cn%2Flarge%2F006Xdasfly1abc">查看图片</a>"#;
        let (_text, urls) = extract_inline_images(html, Lang::Zh);
        assert_eq!(urls, vec!["https://wx1.sinaimg.cn/large/006Xdasfly1abc"]);
    }

    #[test]
    fn extract_inline_images_non_weibo_host_rejected() {
        let html = r#"<a href="https://weibo.cn/sinaurl?u=https%3A%2F%2Fexample.com%2Fphoto.png">查看图片</a>"#;
        let (_text, urls) = extract_inline_images(html, Lang::Zh);
        assert!(urls.is_empty(), "urls: {:?}", urls);
    }

    #[test]
    fn extract_inline_images_non_sinaimg_no_ext_filtered() {
        let html =
            r#"<a href="https://weibo.cn/sinaurl?u=https%3A%2F%2Fexample.com%2Fpage">网页链接</a>"#;
        let (_text, urls) = extract_inline_images(html, Lang::Zh);
        assert!(urls.is_empty(), "urls: {:?}", urls);
    }

    #[test]
    fn sinaurl_requires_https_and_weibo_host() {
        assert_eq!(
            decode_sinaurl(
                "https://weibo.cn/sinaurl?u=https%3A%2F%2Fwx2.sinaimg.cn%2Flarge%2Fabc.jpg"
            ),
            Some("https://wx2.sinaimg.cn/large/abc.jpg".to_string())
        );
        assert!(decode_sinaurl(
            "https://weibo.cn/sinaurl?u=http%3A%2F%2Fwx2.sinaimg.cn%2Flarge%2Fabc.jpg"
        )
        .is_none());
        assert!(
            decode_sinaurl("https://weibo.cn/sinaurl?u=https%3A%2F%2Fevil.example%2Fa.jpg")
                .is_none()
        );
    }

    #[test]
    fn is_image_url_variants() {
        assert!(is_image_url("https://wx2.sinaimg.cn/large/abc.jpg"));
        assert!(is_image_url("https://sinaimg.cn/large/abc"));
        assert!(is_image_url("https://tvax1.sinaimg.cn/large/xyz"));
        assert!(is_image_url("https://example.com/a.png"));
        assert!(is_image_url("https://example.com/a.GIF"));
        assert!(is_image_url("https://example.com/a.webp"));
        assert!(is_image_url("https://example.com/a.jpeg?q=1"));
        assert!(!is_image_url("https://www.peopleapp.com/article/12345"));
        assert!(!is_image_url("https://example.com/page.html"));
        assert!(!is_image_url("https://example.com/"));
        assert!(!is_image_url("https://notsinaimg.cn/abc"));
    }

    #[test]
    fn append_weibo_media_video_without_stream_falls_back_to_cover() {
        let mblog = serde_json::json!({
            "pics": [],
            "pic_num": 1,
            "page_info": {
                "type": "video",
                "media_info": {},
                "urls": {},
                "page_pic": {"url": "https://wx1.sinaimg.cn/large/cover.jpg"}
            }
        });
        let mut body = String::new();
        append_weibo_media(&mut body, &mblog, "123");
        assert!(
            body.contains("<img src=\"https://wx1.sinaimg.cn/large/cover.jpg\""),
            "body: {body}"
        );
        assert!(
            !body.contains("<video"),
            "must not emit an empty video tag: {body}"
        );
    }

    #[test]
    fn extract_inline_images_video_card_not_matched() {
        let html = r#"<a  href="https://video.weibo.com/show?fid=1034:123" data-hide=""><span class='url-icon'></span><span class="surl-text">某某的微博视频</span></a>"#;
        let (text, urls) = extract_inline_images(html, Lang::Zh);
        assert!(urls.is_empty());
        assert_eq!(text, html);
    }

    #[test]
    fn md_headings_become_bold() {
        let input = "# 大标题<br /><br />## 小节标题<br /><br />正文内容";
        let out = render_weibo_markdown(input);
        assert!(out.contains("<b>大标题</b>"), "out: {}", out);
        assert!(out.contains("<b>小节标题</b>"), "out: {}", out);
        assert!(out.contains("正文内容"), "out: {}", out);
        assert!(!out.contains("# "), "out: {}", out);
    }

    #[test]
    fn md_bold_italic_strike_code() {
        let input = "**加粗**和*斜体*和~~删除线~~和`代码`";
        let out = render_weibo_markdown(input);
        assert!(out.contains("<b>加粗</b>"), "out: {}", out);
        assert!(out.contains("<i>斜体</i>"), "out: {}", out);
        assert!(out.contains("<s>删除线</s>"), "out: {}", out);
        assert!(out.contains("<code>代码</code>"), "out: {}", out);
    }

    #[test]
    fn md_links_become_anchors() {
        let input = "看[这里](https://example.com)了解";
        let out = render_weibo_markdown(input);
        assert!(
            out.contains(r#"<a href="https://example.com">这里</a>"#),
            "out: {}",
            out
        );
    }

    #[test]
    fn md_unsafe_links_keep_label_only() {
        let out = render_weibo_markdown("[这里](javascript:alert(1))");
        assert!(out.contains("这里"), "out: {out}");
        assert!(!out.contains("javascript:"), "out: {out}");
        assert!(!out.contains("<a "), "out: {out}");
    }

    #[test]
    fn md_inline_code_wins_over_link_syntax() {
        let out = render_weibo_markdown("`[x](https://example.com)`");
        assert!(
            out.contains("<code>[x](https://example.com)</code>"),
            "out: {out}"
        );
        assert!(
            !out.contains("<a href=\"https://example.com\">"),
            "link inside code: {out}"
        );
    }

    #[test]
    fn md_existing_anchors_preserved() {
        let input = "前文<a href=\"https://m.weibo.cn/n/某人\">@某人</a>后文";
        let out = render_weibo_markdown(input);
        assert!(
            out.contains(r#"<a href="https://m.weibo.cn/n/某人">@某人</a>"#),
            "out: {}",
            out
        );
        let unsafe_out = render_weibo_markdown(r#"<a href="javascript:alert(1)">危险</a>"#);
        assert!(unsafe_out.contains("危险"), "out: {unsafe_out}");
        assert!(!unsafe_out.contains("javascript:"), "out: {unsafe_out}");
        assert!(!unsafe_out.contains("<a "), "out: {unsafe_out}");
    }

    #[test]
    fn md_anchors_inside_code_stay_literal() {
        let fenced = "```\n<a href=\"https://example.com\">x</a>\n```";
        let out = render_weibo_markdown(fenced);
        assert!(
            out.contains(
                "<pre><code>&lt;a href=\"https://example.com\"&gt;x&lt;/a&gt;</code></pre>"
            ),
            "out: {out}"
        );
        assert!(!out.contains('\u{FFFC}'), "placeholder leaked: {out}");

        let inline = "看`<a href=\"https://example.com\">x</a>`结束";
        let out = render_weibo_markdown(inline);
        assert!(
            out.contains("<code>&lt;a href=\"https://example.com\"&gt;x&lt;/a&gt;</code>"),
            "out: {out}"
        );
        assert!(!out.contains("<code><a"), "anchor nested in code: {out}");

        let retweet = render_weibo_inline("前<a href=\"https://example.com\">x</a>后");
        assert!(
            retweet.contains(r#"<a href="https://example.com">x</a>"#),
            "out: {retweet}"
        );
    }

    #[test]
    fn md_unordered_list() {
        let input = "- 第一项<br />- 第二项";
        let out = render_weibo_markdown(input);
        assert!(out.contains("• 第一项"), "out: {}", out);
        assert!(out.contains("• 第二项"), "out: {}", out);
    }

    #[test]
    fn md_ordered_list_kept() {
        let input = "1. 第一步<br />2. 第二步";
        let out = render_weibo_markdown(input);
        assert!(out.contains("1. 第一步"), "out: {}", out);
        assert!(out.contains("2. 第二步"), "out: {}", out);
    }

    #[test]
    fn md_blockquote_wrapped() {
        let input = "引用如下<br />> 被引用的话<br />引用结束";
        let out = render_weibo_markdown(input);
        assert!(
            out.contains("<blockquote>被引用的话</blockquote>"),
            "out: {}",
            out
        );
        assert!(out.contains("引用如下"), "out: {}", out);
        assert!(out.contains("引用结束"), "out: {}", out);
    }

    #[test]
    fn md_hr_becomes_line() {
        let input = "上面<br />---<br />下面";
        let out = render_weibo_markdown(input);
        assert!(out.contains("———————————"), "out: {}", out);
    }

    #[test]
    fn md_html_entities_escaped() {
        let input = "A & B < C > D";
        let out = render_weibo_markdown(input);
        assert!(out.contains("A &amp; B &lt; C &gt; D"), "out: {}", out);
    }

    #[test]
    fn md_preescaped_entities_not_double_escaped() {
        let out = render_weibo_markdown("A &amp; B");
        assert_eq!(out, "A &amp; B", "double-escape regressed: {}", out);
        let out = render_weibo_markdown("x&nbsp;y");
        assert_eq!(out, "x y", "nbsp not decoded: {}", out);
        let out = render_weibo_markdown("&lt;tag&gt;");
        assert_eq!(out, "&lt;tag&gt;", "entity round-trip broken: {}", out);
        let out = render_weibo_markdown("&amp;amp;");
        assert_eq!(out, "&amp;amp;", "over/under-decoded: {}", out);
        let out = render_weibo_markdown("R&amp;D &amp; QA");
        assert_eq!(out, "R&amp;D &amp; QA", "mixed: {}", out);
    }

    #[test]
    fn md_real_post_structure() {
        let input = "# 节后A股有望\u{201c}量价齐升\u{201d}<br /><br />来源：证券时报<br /><br />## 广发证券：节后A股市场有望\u{201c}量价齐升\u{201d}<br /><br />本轮科技产业周期大概率处于加速上行。";
        let out = render_weibo_markdown(input);
        assert!(
            out.contains("<b>节后A股有望\u{201c}量价齐升\u{201d}</b>"),
            "out: {}",
            out
        );
        assert!(
            out.contains("<b>广发证券：节后A股市场有望\u{201c}量价齐升\u{201d}</b>"),
            "out: {}",
            out
        );
        assert!(out.contains("来源：证券时报"), "out: {}", out);
        assert!(
            out.contains("本轮科技产业周期大概率处于加速上行。"),
            "out: {}",
            out
        );
        assert!(out.contains("\n\n"), "out: {}", out);
    }

    #[test]
    fn md_sentinel_chars_stripped() {
        let input = "\u{FFFC}hello\u{FFFE}world";
        let out = render_weibo_markdown(input);
        assert_eq!(out, "helloworld");
    }

    #[test]
    fn md_fenced_code_block_basic() {
        let input = "前文<br />```python<br />def foo():<br />    return 1<br />```<br />后文";
        let out = render_weibo_markdown(input);
        let expected = "<pre><code class=\"language-python\">def foo():\n    return 1</code></pre>";
        assert!(out.contains(expected), "out: {}", out);
        assert!(out.contains("前文"), "out: {}", out);
        assert!(out.contains("后文"), "out: {}", out);
        assert!(!out.contains("```"), "out: {}", out);
    }

    #[test]
    fn md_fenced_code_no_lang_tag() {
        let input = "```<br />x = 1<br />```";
        let out = render_weibo_markdown(input);
        assert!(
            out.contains("<pre><code>x = 1</code></pre>"),
            "out: {}",
            out
        );
        assert!(!out.contains("class="), "out: {}", out);
    }

    #[test]
    fn md_fenced_code_escapes_html_and_skips_formatting() {
        let input = "```<br />a < b && c > d<br />**not bold**<br />```";
        let out = render_weibo_markdown(input);
        assert!(out.contains("a &lt; b &amp;&amp; c &gt; d"), "out: {}", out);
        assert!(out.contains("**not bold**"), "out: {}", out);
        assert!(!out.contains("<b>not bold</b>"), "out: {}", out);
    }

    #[test]
    fn md_fenced_code_preserves_indentation() {
        let input = "```<br />    indented line<br />no indent<br />```";
        let out = render_weibo_markdown(input);
        assert!(out.contains("    indented line"), "out: {}", out);
    }

    #[test]
    fn md_fenced_code_blank_lines_preserved() {
        let input = "```<br />line1<br /><br /><br />line2<br />```";
        let out = render_weibo_markdown(input);
        assert!(out.contains("line1\n\n\nline2"), "out: {}", out);
    }

    #[test]
    fn md_fenced_code_unclosed_flushed() {
        let input = "```<br />orphan code";
        let out = render_weibo_markdown(input);
        assert!(
            out.contains("<pre><code>orphan code</code></pre>"),
            "out: {}",
            out
        );
    }

    #[test]
    fn md_fenced_code_hash_not_heading() {
        let input = "```<br /># comment<br />x = 1<br />```";
        let out = render_weibo_markdown(input);
        assert!(out.contains("# comment"), "out: {}", out);
        assert!(!out.contains("<b>comment</b>"), "out: {}", out);
    }

    #[test]
    fn inline_md_renders_without_block_constructs() {
        let out =
            render_weibo_inline("**bold** `code` [label](https://example.com)\n> not a quote");
        assert!(out.contains("<b>bold</b>"), "out: {}", out);
        assert!(out.contains("<code>code</code>"), "out: {}", out);
        assert!(
            out.contains("<a href=\"https://example.com\">label</a>"),
            "out: {}",
            out
        );
        assert!(!out.contains("<blockquote>"), "out: {}", out);
        assert!(!out.contains("<pre>"), "out: {}", out);
    }

    #[test]
    fn inline_md_escapes_raw_tags_and_unsafe_anchors() {
        let out = render_weibo_inline(
            "<span class=\"surl-text\">x</span> <a href=\"javascript:alert(1)\">bad</a> &nbsp;y",
        );
        assert!(!out.contains("<span"), "out: {}", out);
        assert!(!out.contains("javascript:"), "out: {}", out);
        assert!(out.contains("bad"), "out: {}", out);
        assert!(out.contains("y"), "out: {}", out);
    }

    #[test]
    fn media_host_match_is_domain_bounded() {
        assert!(is_weibo_media_url("https://weibo.com/1/abc"));
        assert!(is_weibo_media_url("https://wx1.sinaimg.cn/large/abc.jpg"));
        assert!(is_weibo_media_url(
            "https://f.video.weibocdn.com/bs/abc.mp4"
        ));
        assert!(!is_weibo_media_url("https://evilweibo.com/x.jpg"));
        assert!(!is_weibo_media_url("https://notsinaimg.cn/x.jpg"));
    }

    #[test]
    fn hd_pixel_count_rejects_non_positive_and_overflowing_dimensions() {
        assert_eq!(hd_pixel_count(1920, 1080), Some(2_073_600));
        assert_eq!(hd_pixel_count(0, 1080), None);
        assert_eq!(hd_pixel_count(-1, 1080), None);
        assert_eq!(hd_pixel_count(i64::MAX, 2), None);
    }
}
