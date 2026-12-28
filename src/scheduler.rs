//! Fetch/outbox scheduling, auto-disable/self-heal and platform health.
mod pending;
mod policy;
mod send_effects;

use send_effects::{apply_send_success, SendSuccessCtx, SendSuccessExtras};

use jiff::Timestamp;
use tokio::sync::Semaphore;
use tokio_cron_scheduler::{Job, JobScheduler};
use tracing::{debug, error, info, warn};
use vaegram::Client;

use crate::db;
use crate::fetcher;
use crate::i18n::{self, Lang};
use crate::notify::{
    notify_admins_html, notify_download_failed, notify_oversized_videos, notify_owner_html,
    owner_lang, push_fail_msg, push_line,
};
use crate::push::{self, ContentMode};
use crate::sendpolicy;
use crate::state::AppState;

const MAX_SEND_FAILURES: i64 = 3;

const OUTBOX_PER_FEED_LIMIT: i64 = 20;

const SCHEDULER_INTERVAL_MINUTES: u64 = 5;
pub(crate) const EVERY_5_MINUTES_CRON: &str = "0 */5 * * * *";

pub async fn register_fetch_job(
    sched: &JobScheduler,
    state: AppState,
    bot: Client,
    probe_bot: Client,
) -> anyhow::Result<()> {
    let interval = SCHEDULER_INTERVAL_MINUTES;
    let expr = format!("0 */{} * * * *", interval);
    let platform_health =
        std::sync::Arc::new(std::sync::Mutex::new(policy::PlatformHealth::default()));

    sched
        .add(Job::new_async(expr.as_str(), move |_uuid, _l| {
            let state = state.clone();
            let bot = bot.clone();
            let probe_bot = probe_bot.clone();
            let platform_health = platform_health.clone();
            Box::pin(async move {
                if let Err(e) = run_fetch_cycle(&state, &bot, &probe_bot, &platform_health).await {
                    error!(error = %e, "fetch cycle failed");
                }
            })
        })?)
        .await?;

    info!(
        interval_min = interval,
        tick_min = interval,
        "fetch job registered"
    );
    Ok(())
}

pub async fn register_heal_job(
    sched: &JobScheduler,
    state: AppState,
    probe_bot: Client,
) -> anyhow::Result<()> {
    const AUTO_HEAL_FETCH_COOLDOWN_MINUTES: i64 = 180;
    const AUTO_HEAL_SEND_COOLDOWN_MINUTES: i64 = 15;
    let expr = EVERY_5_MINUTES_CRON;

    sched
        .add(Job::new_async(expr, move |_uuid, _l| {
            let state = state.clone();
            let probe_bot = probe_bot.clone();
            Box::pin(async move {
                let allow_send_heal = match db::has_due_send_auto_disabled(
                    &state.db,
                    AUTO_HEAL_SEND_COOLDOWN_MINUTES,
                )
                .await
                {
                    Ok(false) => false,
                    Ok(true) => crate::get_me_probe(&probe_bot).await.is_ok(),
                    Err(e) => {
                        warn!(error = %e, "auto-heal: due check failed, deferring");
                        return;
                    }
                };
                match db::reenable_due_auto_disabled(
                    &state.db,
                    AUTO_HEAL_FETCH_COOLDOWN_MINUTES,
                    AUTO_HEAL_SEND_COOLDOWN_MINUTES,
                    allow_send_heal,
                )
                .await
                {
                    Ok(0) => {}
                    Ok(n) => info!(
                        count = n,
                        "auto-heal: re-enabled subscriptions after cooldown"
                    ),
                    Err(e) => error!(error = %e, "auto-heal job failed"),
                }
            })
        })?)
        .await?;

    info!(
        fetch_cooldown_minutes = AUTO_HEAL_FETCH_COOLDOWN_MINUTES,
        send_cooldown_minutes = AUTO_HEAL_SEND_COOLDOWN_MINUTES,
        "auto-heal job registered"
    );
    Ok(())
}

// read_streak returns None on a transient DB error; callers must not write 0 back and reset the streak.
async fn read_streak(state: &AppState, key: &str, platform: &'static str) -> Option<i64> {
    match db::get_setting_i64(&state.db, key).await {
        Ok(v) => Some(v),
        Err(e) => {
            warn!(platform = platform, error = %e, "streak read failed, deferring to next round");
            None
        }
    }
}

const STALE_ZERO_WARN_ROUNDS: i64 = 20;

fn stale_zero_next(prev: i64) -> (i64, bool) {
    let next = prev.saturating_add(1);
    (next, next % STALE_ZERO_WARN_ROUNDS == 0)
}

async fn note_zero_entry_round(state: &AppState, sub: &db::SubRow, round_zero: bool) {
    let key = db::setting_key::stale_zero(&sub.chat_id, &sub.feed_url);
    if !round_zero {
        if let Err(e) = db::delete_setting(&state.db, &key).await {
            warn!(feed = %sub.feed_url, error = %e, "stale-zero streak clear failed");
        }
        return;
    }
    let prev = match db::get_setting_i64(&state.db, &key).await {
        Ok(v) => v,
        Err(e) => {
            warn!(feed = %sub.feed_url, error = %e, "stale-zero streak read failed, skipping this round");
            return;
        }
    };
    let (next, should_warn) = stale_zero_next(prev);
    if let Err(e) = db::set_setting(&state.db, &key, &next.to_string()).await {
        warn!(feed = %sub.feed_url, error = %e, "stale-zero streak write failed");
        return;
    }
    if should_warn {
        warn!(
            feed = %sub.feed_url,
            chat_id = %sub.chat_id,
            rounds = next,
            "source returned zero entries for {} consecutive successful full fetches \
             (parser may have gone stale after a page redesign; platform-level zero-entry \
             warns did not fire this whole time)",
            next
        );
    }
}

#[derive(Default)]
struct PlatRoundStats {
    last_err: tokio::sync::Mutex<std::collections::HashMap<&'static str, String>>,
}

async fn run_fetch_cycle(
    state: &AppState,
    bot: &Client,
    probe_bot: &Client,
    platform_health: &std::sync::Mutex<policy::PlatformHealth>,
) -> anyhow::Result<()> {
    if state
        .fetch_cycle_active
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::Acquire,
            std::sync::atomic::Ordering::Acquire,
        )
        .is_err()
    {
        warn!("previous fetch cycle still running, skipping this tick");
        return Ok(());
    }
    let _guard = crate::state::ActiveFlagGuard(state.fetch_cycle_active.clone());
    if let Err(e) = crate::get_me_probe(probe_bot).await {
        warn!(error = %e, "telegram unreachable, skipping fetch cycle");
        return Ok(());
    }
    let allowed_owner_ids = state.config.allowed_owner_ids();

    let (total_due, due) = db::get_due_subscriptions(&state.db, &allowed_owner_ids).await?;
    if due.is_empty() {
        return Ok(());
    }
    let selected_due = due.len();
    let cycle_started = std::time::Instant::now();
    info!(
        count = due.len(),
        due_total = total_due,
        skipped = total_due.saturating_sub(due.len() as i64),
        "fetch cycle: due subscriptions selected"
    );

    let active_platform_ids: Option<
        std::collections::HashMap<&'static str, std::collections::HashSet<i64>>,
    > = match db::active_subscription_refs(&state.db, &allowed_owner_ids).await {
        Ok(rows) => {
            let mut map: std::collections::HashMap<&'static str, std::collections::HashSet<i64>> =
                std::collections::HashMap::new();
            for (id, url) in rows {
                if let Some(p) = platform_of_url(&url) {
                    map.entry(p).or_default().insert(id);
                }
            }
            Some(map)
        }
        Err(e) => {
            warn!(error = %e, "active subscription lookup failed; skipping platform health this round");
            None
        }
    };
    let stats = std::sync::Arc::new(PlatRoundStats::default());
    let proxy_breaker = std::sync::Arc::new(ProxyBreaker::default());

    let (platform_subs, rss_subs): (Vec<_>, Vec<_>) = due
        .into_iter()
        .partition(|(sub, _)| platform_of_url(&sub.feed_url).is_some());

    let process_sem = std::sync::Arc::new(Semaphore::new(crate::config::FETCH_CONCURRENCY));
    let mut handles: Vec<(String, tokio::task::JoinHandle<anyhow::Result<FeedStatus>>)> =
        Vec::new();
    for (idx, (sub, cfg)) in rss_subs.into_iter().enumerate() {
        let state = state.clone();
        let bot = bot.clone();
        let stats = stats.clone();
        let proxy_breaker = proxy_breaker.clone();
        let process_sem = process_sem.clone();
        let feed_url = sub.feed_url.clone();
        handles.push((
            feed_url,
            tokio::spawn(async move {
                if idx > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(600 * idx as u64)).await;
                }
                let _permit = process_sem.acquire_owned().await?;
                process_feed(&state, &bot, sub, cfg, &stats, &proxy_breaker).await
            }),
        ));
    }

    let mut first_platform = true;
    let mut plat_ok = 0usize;
    let mut plat_fail = 0usize;
    for (sub, cfg) in platform_subs {
        let Some(p) = platform_of_url(&sub.feed_url) else {
            continue;
        };
        if platform_cooldown_active(state, p).await {
            info!(
                feed = %sub.feed_url,
                platform = p,
                "platform rate-limit cooldown active, skipping source"
            );
            continue;
        }
        if !first_platform {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .subsec_nanos();
            let delay_ms = 3000 + (nanos % 5000) as u64;
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        }
        first_platform = false;
        let sub_id = sub.id;
        let feed_url = sub.feed_url.clone();
        let chat_id = sub.chat_id.clone();
        let ok = match process_feed(state, bot, sub, cfg, &stats, &proxy_breaker).await {
            Ok(FeedStatus::Ok) => {
                plat_ok += 1;
                Some(true)
            }
            Ok(FeedStatus::Failed) => {
                plat_fail += 1;
                Some(false)
            }
            Ok(FeedStatus::Skipped) => None,
            Err(e) => {
                plat_fail += 1;
                error!(feed = %feed_url, chat_id = %chat_id, error = %e, "platform feed processing failed");
                Some(false)
            }
        };
        if let Some(ok) = ok {
            if let Some(active_ids) = active_platform_ids.as_ref().and_then(|map| map.get(p)) {
                let mut health = platform_health
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                health.record(p, active_ids, sub_id, ok);
            }
        }
    }

    let mut rss_ok = 0usize;
    let mut rss_fail = 0usize;
    for (feed_url, handle) in handles {
        match handle.await {
            Ok(Ok(FeedStatus::Ok)) => rss_ok += 1,
            Ok(Ok(FeedStatus::Failed)) => rss_fail += 1,
            Ok(Ok(FeedStatus::Skipped)) => {}
            Ok(Err(e)) => {
                rss_fail += 1;
                error!(feed = %feed_url, error = %e, "feed processing failed")
            }
            Err(e) => {
                rss_fail += 1;
                error!(feed = %feed_url, error = %e, "feed task join failed")
            }
        }
    }

    info!(
        due = total_due,
        selected = selected_due,
        rss_ok = rss_ok,
        rss_fail = rss_fail,
        plat_ok = plat_ok,
        plat_fail = plat_fail,
        elapsed_ms = cycle_started.elapsed().as_millis() as u64,
        "fetch cycle: summary"
    );

    const HYSTERESIS_ROUNDS: i64 = 2;
    let Some(active_platform_ids) = &active_platform_ids else {
        return Ok(());
    };
    let last_err = stats.last_err.lock().await.clone();
    for (&p, active_ids) in active_platform_ids {
        let verdict = {
            let mut health = platform_health
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            health.take_verdict(p, active_ids)
        };
        let Some(verdict) = verdict else {
            continue;
        };
        let streak_key = db::setting_key::platform_streak(p);
        let health_key = db::setting_key::platform_health(p);
        let is_down = matches!(
            db::get_setting(&state.db, &health_key).await,
            Ok(Some(v)) if v == "down"
        );

        if verdict == policy::PlatformRound::AllFailed {
            if let Some(prev) = read_streak(state, &streak_key, p).await {
                let streak = if prev > 0 { prev.saturating_add(1) } else { 1 };
                if let Err(e) = db::set_setting(&state.db, &streak_key, &streak.to_string()).await {
                    warn!(platform = p, error = %e, "streak write failed");
                }

                if streak >= HYSTERESIS_ROUNDS && !is_down {
                    let err = last_err
                        .get(&p)
                        .map(String::as_str)
                        .unwrap_or("unknown error");
                    maybe_notify_platform_down(bot, state, p, err).await;
                }
            }
        } else if verdict == policy::PlatformRound::AllOk {
            if let Some(streak) = read_streak(state, &streak_key, p).await {
                let ok_streak = if streak < 0 {
                    streak.saturating_sub(1)
                } else {
                    -1
                };
                if let Err(e) =
                    db::set_setting(&state.db, &streak_key, &ok_streak.to_string()).await
                {
                    warn!(platform = p, error = %e, "streak write failed");
                }
                // A full-success round proves the cookie works; clear a stale expired flag even
                // when the platform never crossed the two-round down threshold.
                if let Err(e) =
                    db::set_setting(&state.db, &db::setting_key::cookie_expired_notified(p), "0")
                        .await
                {
                    warn!(platform = p, error = %e, "cookie expired flag clear failed");
                }

                if ok_streak <= -HYSTERESIS_ROUNDS && is_down {
                    maybe_notify_platform_recovered(bot, state, p).await;
                }
            }
        } else {
            if let Err(e) = db::set_setting(&state.db, &streak_key, "0").await {
                warn!(platform = p, error = %e, "streak reset failed");
            }
        }
    }

    Ok(())
}

const FEED_DEADLINE_SECS: u64 = 240;
const PROXY_FAILURE_THRESHOLD: usize = 3;

#[derive(Default)]
struct ProxyBreaker {
    consecutive_failures: std::sync::atomic::AtomicUsize,
    open: std::sync::atomic::AtomicBool,
}

impl ProxyBreaker {
    fn is_open(&self) -> bool {
        self.open.load(std::sync::atomic::Ordering::Acquire)
    }

    fn record_success(&self) {
        self.consecutive_failures
            .store(0, std::sync::atomic::Ordering::Release);
    }

    fn record_failure(&self, err: &anyhow::Error) {
        if !policy::is_proxy_transport_failure(err) {
            return;
        }
        let count = self
            .consecutive_failures
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
            + 1;
        if count >= PROXY_FAILURE_THRESHOLD
            && !self.open.swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            warn!(
                threshold = PROXY_FAILURE_THRESHOLD,
                "RSS proxy unreachable; deferring remaining proxy sources this round"
            );
        }
    }
}

enum FeedStatus {
    Ok,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryCheck {
    Handled,
    NotHandled,
    MarkFailed,
}

async fn entry_already_handled(
    state: &AppState,
    chat_id: &str,
    feed_url: &str,
    entry_id: &str,
) -> anyhow::Result<EntryCheck> {
    let (sent, queued) = db::entry_dedup_state(&state.db, chat_id, feed_url, entry_id).await?;
    if sent || queued {
        return Ok(EntryCheck::Handled);
    }
    if state
        .is_delivered_unmarked(chat_id, feed_url, entry_id)
        .await
    {
        return match db::mark_entry_sent(&state.db, chat_id, feed_url, entry_id).await {
            Ok(()) => {
                state
                    .forget_delivered_unmarked(chat_id, feed_url, entry_id)
                    .await;
                info!(
                    chat_id = chat_id,
                    feed = %feed_url,
                    entry_id = entry_id,
                    "marked previously delivered entry"
                );
                Ok(EntryCheck::Handled)
            }
            Err(e) => {
                warn!(
                    chat_id = chat_id,
                    feed = %feed_url,
                    entry_id = entry_id,
                    error = %e,
                    "previously delivered entry still unmarked; deferring headers"
                );
                Ok(EntryCheck::MarkFailed)
            }
        };
    }
    Ok(EntryCheck::NotHandled)
}

struct SendFailureCtx<'a> {
    state: &'a AppState,
    bot: &'a Client,
    sub: &'a db::SubRow,
    cfg: &'a db::EffectiveConfig,
    lang: Lang,
    owner_id: Option<i64>,
    chat_title: &'a str,
    feed_title: &'a str,
    entry: &'a feed_rs::model::Entry,
    entry_id: &'a str,
    author: Option<&'a str>,
    notify_warnings: &'a [String],
    oversized: &'a [crate::media::OversizedVideo],
    notify_oversized: bool,
    dl_retry_note: &'a str,
    media_items: &'a [crate::media::MediaItem],
    meta: Option<&'a crate::entrymeta::EntryMeta>,
    error: &'a anyhow::Error,
}

async fn handle_send_failure(ctx: &SendFailureCtx<'_>) -> anyhow::Result<policy::FlowAction> {
    let state = ctx.state;
    let bot = ctx.bot;
    let sub = ctx.sub;
    let cfg = ctx.cfg;
    let lang = ctx.lang;
    let owner_id = ctx.owner_id;
    let chat_title = ctx.chat_title;
    let feed_title = ctx.feed_title;
    let entry = ctx.entry;
    let eid = ctx.entry_id;
    let author = ctx.author;
    let notify_warnings = ctx.notify_warnings;
    let oversized = ctx.oversized;
    let notify_oversized = ctx.notify_oversized;
    let dl_retry_note = ctx.dl_retry_note;
    let media_items = ctx.media_items;
    let meta = ctx.meta;
    let e = ctx.error;

    if let Some(new_id) = migrated_chat_id_from_error(e) {
        match db::migrate_chat_id(&state.db, &cfg.chat_id, &new_id).await {
            Ok(()) => {
                info!(
                    old_chat_id = %cfg.chat_id,
                    new_chat_id = %new_id,
                    "chat id migrated after send error; retrying on the next cycle"
                );
                return Ok(policy::FlowAction::DeferBreak);
            }
            Err(me) => warn!(
                old_chat_id = %cfg.chat_id,
                new_chat_id = %new_id,
                error = %me,
                "chat id migration after send error failed"
            ),
        }
    }
    let err_str = format!("{:#}", e);
    if sendpolicy::is_auth_error(e) {
        error!(
            chat_id = %cfg.chat_id,
            feed = %cfg.feed_url,
            error = %err_str,
            "telegram rejected the bot session; check BOT_TOKEN and TG_SESSION_PATH (not counted toward send_fail)"
        );
    }
    let failures = if sendpolicy::counts_toward_send_disable(e) {
        bump_send_failure(ctx).await
    } else {
        None
    };

    let queued = match db::outbox_count_for_feed(&state.db, &cfg.chat_id, &cfg.feed_url).await {
        Ok(n) => n,
        Err(err) => {
            warn!(feed = %cfg.feed_url, error = %err, "outbox count failed, deferring entry");
            return Ok(policy::FlowAction::DeferContinue);
        }
    };
    if queued >= OUTBOX_PER_FEED_LIMIT {
        warn!(
            feed = %cfg.feed_url,
            queued,
            "outbox queue reached the per-source limit; disabling source"
        );
        match db::auto_disable_subscription(&state.db, sub.id, db::DisableReason::OutboxFull).await
        {
            Ok(true) => {
                let name = if feed_title.is_empty() {
                    &cfg.feed_url
                } else {
                    feed_title
                };
                let msg = i18n::fill(
                    i18n::t(lang, "notif_outbox_full"),
                    &[&push::escape_html(name), &OUTBOX_PER_FEED_LIMIT.to_string()],
                );
                notify_owner_html(bot, state, &cfg.chat_id, &msg).await;
            }
            Ok(false) => {}
            Err(err) => {
                warn!(feed = %cfg.feed_url, error = %err, "outbox-full auto-disable failed")
            }
        }
        return Ok(policy::FlowAction::DeferBreak);
    }

    warn!(feed = %cfg.feed_url, error = %e, "send failed, queuing to outbox");
    // entry_json is the sole retry source; never enqueue an empty string (the row would be deleted without mark_sent).
    let entry_json = match serde_json::to_string(entry) {
        Ok(j) => j,
        Err(se) => {
            error!(feed = %cfg.feed_url, entry_id = %eid, error = %se, "entry_json serialization failed, marking sent");
            db::mark_entry_sent(&state.db, &cfg.chat_id, &cfg.feed_url, eid).await?;
            let elink = fetcher::entry_link(entry).unwrap_or_default();
            let msg = push_fail_msg(
                lang,
                i18n::t(lang, "notif_serialize_failed"),
                feed_title,
                &format!("{:#}", e),
                "label_source",
                &elink,
            );
            notify_owner_html(bot, state, &cfg.chat_id, &msg).await;
            return Ok(disable_after_send_failures(ctx, failures, &err_str).await);
        }
    };
    let media_json = serde_json::to_string(media_items).unwrap_or_default();
    let meta_json = meta
        .map(|m| serde_json::to_string(m).unwrap_or_default())
        .unwrap_or_default();
    let now_ts = Timestamp::now().as_second();
    let next_retry = now_ts + outbox_backoff_secs(0);
    let entry_link = fetcher::entry_link(entry).unwrap_or_default();
    match db::outbox_insert(
        &state.db,
        &cfg.chat_id,
        &cfg.feed_url,
        eid,
        feed_title,
        &entry_json,
        &media_json,
        &meta_json,
        &cfg.content_mode,
        &cfg.source_display,
        cfg.link_preview,
        cfg.caption_above_media,
        author,
        next_retry,
        now_ts,
    )
    .await
    {
        Ok(db::OutboxInsertOutcome::Inserted) => {
            let msg = push_fail_msg(
                lang,
                i18n::t(lang, "notif_queued"),
                feed_title,
                &format!("{:#}", e),
                "label_source",
                &entry_link,
            );
            notify_owner_html(bot, state, &cfg.chat_id, &msg).await;
            if !notify_warnings.is_empty() {
                notify_download_failed(
                    bot,
                    lang,
                    owner_id,
                    feed_title,
                    notify_warnings,
                    dl_retry_note,
                    None,
                    &entry_link,
                )
                .await;
            }
            if notify_oversized {
                notify_oversized_videos(
                    bot,
                    lang,
                    owner_id,
                    chat_title,
                    &entry_link,
                    None,
                    false,
                    oversized,
                )
                .await;
            }
        }
        Ok(db::OutboxInsertOutcome::Duplicate) => {
            debug!(feed = %cfg.feed_url, entry_id = %eid, "already in outbox, skipping notice");
        }
        Ok(db::OutboxInsertOutcome::Rejected) => {
            warn!(feed = %cfg.feed_url, entry_id = %eid, "outbox rejected entry: source paused or chat disabled; deferring headers");
            let action = disable_after_send_failures(ctx, failures, &err_str).await;
            return Ok(if action == policy::FlowAction::Continue {
                policy::FlowAction::DeferContinue
            } else {
                action
            });
        }
        Err(insert_err) => {
            error!(feed = %cfg.feed_url, error = %insert_err, "outbox insert failed, marking sent");
            db::mark_entry_sent(&state.db, &cfg.chat_id, &cfg.feed_url, eid).await?;
            let msg = push_fail_msg(
                lang,
                i18n::t(lang, "notif_enqueue_failed"),
                feed_title,
                &format!("{:#}", e),
                "label_source",
                &entry_link,
            );
            notify_owner_html(bot, state, &cfg.chat_id, &msg).await;
        }
    }
    Ok(disable_after_send_failures(ctx, failures, &err_str).await)
}

enum MediaGateAction {
    Continue,
    DeferContinue,
    Proceed { dl_retry_note: String },
}

struct MediaGateCtx<'a> {
    state: &'a AppState,
    bot: &'a Client,
    cfg: &'a db::EffectiveConfig,
    lang: Lang,
    owner_id: Option<i64>,
    chat_title: &'a str,
    feed_title: &'a str,
    entry: &'a feed_rs::model::Entry,
    entry_id: &'a str,
    prepared: &'a crate::media::PreparedMedia,
    mode: ContentMode,
}

async fn clear_media_retry_key(state: &AppState, cfg: &db::EffectiveConfig, entry_id: &str) {
    let key = db::setting_key::media_dl_fail(&cfg.chat_id, &cfg.feed_url, entry_id);
    if let Err(e) = db::delete_setting(&state.db, &key).await {
        warn!(entry_id = %entry_id, feed = %cfg.feed_url, error = %e, "media_dl_fail key cleanup failed");
    }
}

async fn media_gate(ctx: &MediaGateCtx<'_>) -> anyhow::Result<MediaGateAction> {
    let state = ctx.state;
    let bot = ctx.bot;
    let cfg = ctx.cfg;
    let lang = ctx.lang;
    let owner_id = ctx.owner_id;
    let chat_title = ctx.chat_title;
    let feed_title = ctx.feed_title;
    let entry = ctx.entry;
    let eid = ctx.entry_id;
    let prepared = ctx.prepared;
    let notify_warnings = prepared.notify_warnings(state.config.notify_oversized_media);
    let notify_oversized = state.config.notify_oversized_media;
    let oversized = &prepared.oversized_videos;

    if ctx.mode == ContentMode::MediaOnly && prepared.items.is_empty() {
        let entry_link = fetcher::entry_link(entry).unwrap_or_default();
        if prepared.download_failed {
            let retry_key = db::setting_key::media_dl_fail(&cfg.chat_id, &cfg.feed_url, eid);
            let stored = match db::get_setting_i64(&state.db, &retry_key).await {
                Ok(v) => v,
                Err(e) => {
                    warn!(entry_id = %eid, feed = %cfg.feed_url, error = %e, "media_dl_fail counter read failed, deferring to next round");
                    return Ok(MediaGateAction::DeferContinue);
                }
            };
            let step = policy::media_retry_step(true, true, stored, !notify_warnings.is_empty());
            match step {
                policy::MediaRetryStep::Abandon { fail_count } => {
                    warn!(entry_id = %eid, feed = %cfg.feed_url, count = fail_count, "MediaOnly download retries exhausted, abandoning");
                    // Persist the terminal state before notifying so a failed write cannot repeat the notice.
                    db::mark_entry_sent(&state.db, &cfg.chat_id, &cfg.feed_url, eid).await?;
                    clear_media_retry_key(state, cfg, eid).await;
                    let msg = push_fail_msg(
                        lang,
                        i18n::t(lang, "notif_abandoned"),
                        feed_title,
                        &i18n::fill(
                            i18n::t(lang, "notif_media_dl_fail"),
                            &[&fail_count.to_string()],
                        ),
                        "label_entry",
                        &entry_link,
                    );
                    notify_owner_html(bot, state, &cfg.chat_id, &msg).await;
                    return Ok(MediaGateAction::Continue);
                }
                policy::MediaRetryStep::Retry { fail_count, notify } => {
                    if let Err(e) =
                        db::set_setting(&state.db, &retry_key, &fail_count.to_string()).await
                    {
                        warn!(entry_id = %eid, feed = %cfg.feed_url, error = %e, "media_dl_fail counter write failed, deferring without notice");
                        return Ok(MediaGateAction::DeferContinue);
                    }
                    if notify_oversized && stored == 0 {
                        notify_oversized_videos(
                            bot,
                            lang,
                            owner_id,
                            chat_title,
                            &entry_link,
                            None,
                            false,
                            oversized,
                        )
                        .await;
                    }
                    if notify {
                        notify_download_failed(
                            bot,
                            lang,
                            owner_id,
                            feed_title,
                            &notify_warnings,
                            &i18n::fill(
                                i18n::t(lang, "notif_dl_note"),
                                &[
                                    &fail_count.to_string(),
                                    &policy::MEDIA_DL_MAX_RETRIES.to_string(),
                                ],
                            ),
                            None,
                            &entry_link,
                        )
                        .await;
                    }
                    return Ok(MediaGateAction::DeferContinue);
                }
                _ => unreachable!("media-only download-failure step kind mismatch"),
            }
        }
        db::mark_entry_sent(&state.db, &cfg.chat_id, &cfg.feed_url, eid).await?;
        clear_media_retry_key(state, cfg, eid).await;
        if notify_oversized && !oversized.is_empty() {
            notify_oversized_videos(
                bot,
                lang,
                owner_id,
                chat_title,
                &entry_link,
                None,
                false,
                oversized,
            )
            .await;
        }
        if !notify_warnings.is_empty() {
            notify_download_failed(
                bot,
                lang,
                owner_id,
                feed_title,
                &notify_warnings,
                "",
                None,
                &entry_link,
            )
            .await;
        }
        return Ok(MediaGateAction::Continue);
    }

    let mut dl_retry_note = String::new();
    if ctx.mode != ContentMode::MediaOnly && prepared.download_failed {
        let retry_key = db::setting_key::media_dl_fail(&cfg.chat_id, &cfg.feed_url, eid);
        let stored = match db::get_setting_i64(&state.db, &retry_key).await {
            Ok(v) => v,
            Err(e) => {
                warn!(entry_id = %eid, feed = %cfg.feed_url, error = %e, "media_dl_fail counter read failed, deferring to next round");
                return Ok(MediaGateAction::DeferContinue);
            }
        };
        match policy::media_retry_step(false, true, stored, false) {
            policy::MediaRetryStep::Retry { fail_count, .. } => {
                if let Err(e) =
                    db::set_setting(&state.db, &retry_key, &fail_count.to_string()).await
                {
                    warn!(entry_id = %eid, feed = %cfg.feed_url, error = %e, "media_dl_fail counter write failed, deferring without notice");
                    return Ok(MediaGateAction::DeferContinue);
                }
                info!(entry_id = %eid, feed = %cfg.feed_url, count = fail_count, "media download failed, deferring entry to next fetch round");
                return Ok(MediaGateAction::DeferContinue);
            }
            policy::MediaRetryStep::Degrade { fail_count } => {
                warn!(entry_id = %eid, feed = %cfg.feed_url, count = fail_count, "media download retries exhausted, degrading entry");
                clear_media_retry_key(state, cfg, eid).await;
                dl_retry_note = i18n::fill(
                    i18n::t(lang, "notif_dl_retried"),
                    &[&fail_count.to_string()],
                );
            }
            policy::MediaRetryStep::Proceed => {
                unreachable!("download failure path cannot proceed")
            }
            policy::MediaRetryStep::Abandon { .. } => {
                unreachable!("non-media-only retry step cannot abandon")
            }
        }
    }

    if ctx.mode == ContentMode::MediaOnly || !prepared.download_failed {
        clear_media_retry_key(state, cfg, eid).await;
    }
    Ok(MediaGateAction::Proceed { dl_retry_note })
}

async fn handle_fetch_failure(
    state: &AppState,
    bot: &Client,
    sub: &db::SubRow,
    lang: Lang,
    e: &anyhow::Error,
    stats: &PlatRoundStats,
) -> anyhow::Result<()> {
    let err_msg = format!("{:#}", e);
    warn!(feed = %sub.feed_url, error = %err_msg, "fetch failed");

    if let Some(p) = platform_of_url(&sub.feed_url) {
        stats.last_err.lock().await.insert(p, err_msg.clone());
        if matches!(
            e.chain()
                .find_map(|c| c.downcast_ref::<crate::platforms::PlatformError>()),
            Some(crate::platforms::PlatformError::RateLimited { .. })
        ) {
            let cooldown = crate::platforms::find_platform(p)
                .map(|def| def.rate_limit_cooldown_secs)
                .unwrap_or(0);
            if cooldown > 0 {
                let until = Timestamp::now().as_second() + cooldown as i64;
                if let Err(werr) = db::set_setting(
                    &state.db,
                    &db::setting_key::platform_cooldown(p),
                    &until.to_string(),
                )
                .await
                {
                    warn!(platform = p, error = %werr, "platform cooldown write failed");
                }
            }
        }
    }

    if marks_cookie_expired(e, &err_msg) {
        if let Some(p) = platform_of_url(&sub.feed_url) {
            if let Err(werr) =
                db::set_setting(&state.db, &db::setting_key::cookie_expired_notified(p), "1").await
            {
                warn!(platform = p, error = %werr, "cookie expired flag write failed");
            }
        }
    }

    let count = db::increment_error_count(&state.db, sub.id, &err_msg).await?;

    if count >= state.config.max_fetch_errors && sub.active == 1 {
        if !db::auto_disable_subscription(&state.db, sub.id, db::DisableReason::Fetch).await? {
            info!(
                feed = %sub.feed_url,
                "skip auto-disable: subscription paused by user during this round"
            );
            return Ok(());
        }
        info!(feed = %sub.feed_url, errors = count, "subscription auto-disabled");
        let notify_key = db::setting_key::auto_disable_notified(&sub.chat_id, &sub.feed_url);
        let already_notified = match db::get_setting(&state.db, &notify_key).await {
            Ok(v) => v.is_some(),
            Err(e) => {
                warn!(
                    feed = %sub.feed_url,
                    error = %e,
                    "auto_disable_notified read failed, attempting notice"
                );
                false
            }
        };
        if !already_notified {
            match db::set_feed_setting_guarded(
                &state.db,
                &notify_key,
                "1",
                sub.id,
                &sub.chat_id,
                &sub.feed_url,
            )
            .await
            {
                Ok(false) => return Ok(()),
                Ok(true) => {}
                Err(e) => warn!(
                    feed = %sub.feed_url,
                    error = %e,
                    "auto_disable_notified write failed"
                ),
            }
            let name = sub
                .feed_title
                .as_deref()
                .filter(|t| !t.is_empty())
                .map(|t| {
                    format!(
                        "<a href=\"{}\">{}</a>",
                        crate::push::escape_attr(&sub.feed_url),
                        crate::push::escape_html(t)
                    )
                })
                .unwrap_or_else(|| crate::push::escape_html(&sub.feed_url));
            let auto_disable_msg = i18n::fill(
                i18n::t(lang, "notif_auto_disable"),
                &[&name, &crate::push::escape_html(&sub.chat_id)],
            );
            notify_owner_html(bot, state, &sub.chat_id, &auto_disable_msg).await;
        }
    }
    Ok(())
}

struct EntryPrep {
    prepared: crate::media::PreparedMedia,
    dl_retry_note: String,
    notify_warnings: Vec<String>,
    notify_oversized: bool,
    oversized: Vec<crate::media::OversizedVideo>,
}

#[allow(clippy::too_many_arguments)]
async fn prepare_entry_for_send(
    state: &AppState,
    bot: &Client,
    cfg: &db::EffectiveConfig,
    lang: Lang,
    owner_id: Option<i64>,
    chat_title: &str,
    feed_title: &str,
    entry: &feed_rs::model::Entry,
    fr: &fetcher::FetchResult,
    opts: push::RenderOpts,
    allow_trusted_private: bool,
    entry_id: &str,
    storage_notice_sent: &mut bool,
) -> anyhow::Result<Result<EntryPrep, policy::FlowAction>> {
    let eid = entry_id;
    let meta = fr.metas.get(eid);
    let prepared = if opts.mode.skip_media() {
        crate::media::PreparedMedia::empty()
    } else {
        crate::media::prepare_entry_media(
            state,
            entry,
            meta,
            lang,
            &cfg.feed_url,
            opts.mode.single_media(),
            allow_trusted_private,
        )
        .await
    };
    if prepared.setup_failed {
        if !*storage_notice_sent {
            *storage_notice_sent = true;
            let name = if feed_title.is_empty() {
                &cfg.feed_url
            } else {
                feed_title
            };
            let msg = i18n::fill(
                i18n::t(lang, "notif_media_storage"),
                &[&push::escape_html(name)],
            );
            notify_owner_html(bot, state, &cfg.chat_id, &msg).await;
        }
        return Ok(Err(policy::FlowAction::DeferContinue));
    }
    let gate = media_gate(&MediaGateCtx {
        state,
        bot,
        cfg,
        lang,
        owner_id,
        chat_title,
        feed_title,
        entry,
        entry_id: eid,
        prepared: &prepared,
        mode: opts.mode,
    })
    .await?;
    let dl_retry_note = match gate {
        MediaGateAction::Continue => return Ok(Err(policy::FlowAction::Continue)),
        MediaGateAction::DeferContinue => return Ok(Err(policy::FlowAction::DeferContinue)),
        MediaGateAction::Proceed { dl_retry_note } => dl_retry_note,
    };
    let notify_warnings = prepared.notify_warnings(state.config.notify_oversized_media);
    let notify_oversized = state.config.notify_oversized_media;
    let oversized = prepared.oversized_videos.clone();

    match entry_already_handled(state, &cfg.chat_id, &cfg.feed_url, eid).await {
        Ok(EntryCheck::Handled) => return Ok(Err(policy::FlowAction::Continue)),
        Ok(EntryCheck::MarkFailed) => return Ok(Err(policy::FlowAction::DeferBreak)),
        Ok(EntryCheck::NotHandled) => {}
        Err(e) => {
            warn!(
                feed = %cfg.feed_url,
                entry_id = %eid,
                error = %e,
                "pre-send dedup recheck failed, deferring remaining entries"
            );
            return Ok(Err(policy::FlowAction::DeferBreak));
        }
    }
    match db::subscription_deliverable(&state.db, &cfg.chat_id, &cfg.feed_url).await {
        Ok(Some(true)) => {}
        Ok(state_now) => {
            warn!(
                feed = %cfg.feed_url,
                chat_id = %cfg.chat_id,
                deliverable = ?state_now,
                "subscription became undeliverable mid-round, deferring remaining entries"
            );
            return Ok(Err(policy::FlowAction::DeferBreak));
        }
        Err(e) => {
            warn!(
                feed = %cfg.feed_url,
                chat_id = %cfg.chat_id,
                error = %e,
                "delivery-state recheck failed, deferring remaining entries"
            );
            return Ok(Err(policy::FlowAction::DeferBreak));
        }
    }
    Ok(Ok(EntryPrep {
        prepared,
        dl_retry_note,
        notify_warnings,
        notify_oversized,
        oversized,
    }))
}

struct SendAndHandleCtx<'a> {
    state: &'a AppState,
    bot: &'a Client,
    sub: &'a db::SubRow,
    cfg: &'a db::EffectiveConfig,
    lang: Lang,
    owner_id: Option<i64>,
    chat_id: i64,
    chat_title: &'a str,
    feed_title: &'a str,
    entry: &'a feed_rs::model::Entry,
    entry_id: &'a str,
    opts: push::RenderOpts,
    prepared: &'a crate::media::PreparedMedia,
    meta: Option<&'a crate::entrymeta::EntryMeta>,
    notify_warnings: &'a [String],
    notify_oversized: bool,
    oversized: &'a [crate::media::OversizedVideo],
    dl_retry_note: &'a str,
}

fn success_persistence_action(marked: bool) -> policy::FlowAction {
    if marked {
        policy::FlowAction::Continue
    } else {
        policy::FlowAction::DeferContinue
    }
}

async fn send_and_handle(ctx: &SendAndHandleCtx<'_>) -> anyhow::Result<policy::FlowAction> {
    let state = ctx.state;
    let bot = ctx.bot;
    let sub = ctx.sub;
    let cfg = ctx.cfg;
    let lang = ctx.lang;
    let owner_id = ctx.owner_id;
    let chat_id = ctx.chat_id;
    let chat_title = ctx.chat_title;
    let feed_title = ctx.feed_title;
    let entry = ctx.entry;
    let eid = ctx.entry_id;
    let opts = ctx.opts;
    let prepared = ctx.prepared;
    let meta = ctx.meta;
    let notify_warnings = ctx.notify_warnings;
    let notify_oversized = ctx.notify_oversized;
    let oversized = ctx.oversized;
    let dl_retry_note = ctx.dl_retry_note;

    let author = fetcher::entry_author(entry);
    let result: anyhow::Result<push::SendOutcome> = if prepared.items.is_empty() {
        push::send_text_only(
            bot,
            chat_id,
            entry,
            feed_title,
            author.as_deref(),
            opts,
            meta,
        )
        .await
    } else {
        push::send_entry_with_media(
            bot,
            &state.db,
            chat_id,
            push::PushCtx {
                entry,
                feed_title,
                author: author.as_deref(),
                opts,
                caption_above_media: cfg.caption_above_media,
                media: &prepared.items,
                meta,
            },
        )
        .await
    };

    match result {
        Ok(send_outcome) => {
            let entry_link = fetcher::entry_link(entry).unwrap_or_default();
            let effects = SendSuccessCtx {
                bot,
                state,
                chat_id: &cfg.chat_id,
                feed_url: &cfg.feed_url,
                entry_id: eid,
                chat_title,
                lang,
            };
            let marked = apply_send_success(
                &effects,
                &send_outcome,
                &SendSuccessExtras {
                    owner_id,
                    feed_title,
                    entry_link: &entry_link,
                    download_warnings: notify_warnings,
                    oversized,
                    notify_oversized,
                    dl_retry_note,
                    outbox_row_id: None,
                },
                "mark_entry_sent failed after successful delivery (will retry without resending)",
            )
            .await;
            Ok(success_persistence_action(marked))
        }
        Err(e) => {
            let failure = SendFailureCtx {
                state,
                bot,
                sub,
                cfg,
                lang,
                owner_id,
                chat_title,
                feed_title,
                entry,
                entry_id: eid,
                author: author.as_deref(),
                notify_warnings,
                oversized,
                notify_oversized,
                dl_retry_note,
                media_items: &prepared.items,
                meta,
                error: &e,
            };
            handle_send_failure(&failure).await
        }
    }
}

struct FeedOwnerCtx {
    owner_id: Option<i64>,
    lang: Lang,
    allow_trusted_private: bool,
}

async fn resolve_feed_owner(
    state: &AppState,
    sub: &db::SubRow,
) -> anyhow::Result<Option<FeedOwnerCtx>> {
    let owner_id = db::get_chat_owner(&state.db, &sub.chat_id).await?;
    if let Some(owner) = owner_id {
        if !state.config.is_allowed(owner) {
            info!(
                chat_id = %sub.chat_id,
                owner,
                feed = %sub.feed_url,
                "subscription owner is no longer whitelisted; skipping feed"
            );
            return Ok(None);
        }
    }
    let lang = match owner_id {
        Some(o) => owner_lang(state, o).await,
        None => Lang::En,
    };
    let allow_trusted_private = match owner_id {
        Some(o) => state.config.trusted_private_allowed(o),
        None => false,
    };
    Ok(Some(FeedOwnerCtx {
        owner_id,
        lang,
        allow_trusted_private,
    }))
}

enum FeedFetchError {
    Deferred,
    Failed(anyhow::Error),
}

const FETCH_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(2);
const FETCH_SERVER_ERROR_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(3);
const FETCH_RATE_LIMIT_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(5);

fn fetch_retry_delay(err: &anyhow::Error) -> Option<std::time::Duration> {
    for cause in err.chain() {
        if let Some(re) = cause.downcast_ref::<reqwest::Error>() {
            if re.is_timeout() || re.is_connect() || re.is_body() || re.is_decode() {
                return Some(FETCH_RETRY_DELAY);
            }
        }
        if let Some(status) = cause.downcast_ref::<fetcher::HttpStatusError>() {
            return match status.status {
                429 => Some(FETCH_RATE_LIMIT_RETRY_DELAY),
                500..=599 => Some(FETCH_SERVER_ERROR_RETRY_DELAY),
                _ => None,
            };
        }
    }
    if format!("{:#}", err).contains("dns resolve failed") {
        return Some(FETCH_RETRY_DELAY);
    }
    None
}

async fn fetch_feed_with_retry(
    state: &AppState,
    sub: &db::SubRow,
    cfg: &db::EffectiveConfig,
    lang: Lang,
    allow_trusted_private: bool,
) -> Result<fetcher::FetchResult, FeedFetchError> {
    let known_sent_snapshot: Option<std::collections::HashSet<String>> =
        if crate::platforms::platform_for_url(&sub.feed_url).is_some_and(|p| p.known_sent) {
            match db::sent_entry_ids_recent(
                &state.db,
                &cfg.chat_id,
                &cfg.feed_url,
                db::SENT_ENTRY_LOOKBACK_DAYS,
                db::SENT_ENTRY_LOOKBACK_ROWS,
            )
            .await
            {
                Ok(s) => Some(s),
                Err(e) => {
                    warn!(
                        feed = %cfg.feed_url,
                        error = %e,
                        "sent-entry batch query failed, deferring feed"
                    );
                    return Err(FeedFetchError::Deferred);
                }
            }
        } else {
            None
        };
    let fetch_opts = fetcher::FetchOptions {
        etag: sub.http_etag.as_deref(),
        last_modified: sub.http_last_modified.as_deref(),
        known_sent: known_sent_snapshot.as_ref(),
        lang,
        allow_trusted_private,
        enrichment: fetcher::Enrichment::Full,
    };
    let mut result = fetcher::fetch_feed(state, &sub.feed_url, &fetch_opts).await;
    if let Err(e) = &result {
        if let Some(delay) = fetch_retry_delay(e) {
            warn!(
                feed = %sub.feed_url,
                error = format!("{:#}", e),
                delay_secs = delay.as_secs(),
                "fetch transient error, retrying once"
            );
            tokio::time::sleep(delay).await;
            result = fetcher::fetch_feed(state, &sub.feed_url, &fetch_opts).await;
        }
    }
    drop(known_sent_snapshot);
    result.map_err(FeedFetchError::Failed)
}

async fn process_feed(
    state: &AppState,
    bot: &Client,
    sub: db::SubRow,
    cfg: db::EffectiveConfig,
    stats: &PlatRoundStats,
    proxy_breaker: &ProxyBreaker,
) -> anyhow::Result<FeedStatus> {
    let proxy_routed = state.is_routed_via_proxy(&sub.feed_url);
    if proxy_routed && proxy_breaker.is_open() {
        debug!(feed = %sub.feed_url, "RSS proxy breaker open; deferring source to next cycle");
        return Ok(FeedStatus::Skipped);
    }
    let Some(owner) = resolve_feed_owner(state, &sub).await? else {
        return Ok(FeedStatus::Ok);
    };
    let FeedOwnerCtx {
        owner_id,
        lang,
        allow_trusted_private,
    } = owner;

    let result = fetch_feed_with_retry(state, &sub, &cfg, lang, allow_trusted_private).await;
    if proxy_routed {
        match &result {
            Ok(_) => proxy_breaker.record_success(),
            Err(FeedFetchError::Failed(e)) => proxy_breaker.record_failure(e),
            Err(FeedFetchError::Deferred) => {}
        }
    }
    let mut feed_failed = false;

    match result {
        Ok(fr) => {
            if let Err(e) = db::reset_error_count(&state.db, sub.id).await {
                warn!(feed = %sub.feed_url, error = %e, "reset error count failed");
            }
            let notify_key = db::setting_key::auto_disable_notified(&sub.chat_id, &sub.feed_url);
            if let Err(e) = db::delete_setting(&state.db, &notify_key).await {
                warn!(feed = %sub.feed_url, error = %e, "auto_disable_notified clear failed");
            }

            if fr.not_modified {
                return Ok(FeedStatus::Ok);
            }

            note_zero_entry_round(state, &sub, fr.entries.is_empty()).await;

            if sub.title_overridden == 0 {
                if let Some(t) = &fr.feed_title {
                    if Some(t.as_str()) != sub.feed_title.as_deref() {
                        db::rename_subscription_auto(&state.db, sub.id, t)
                            .await
                            .ok();
                    }
                }
            }

            let feed_title = policy::effective_feed_title(
                sub.title_overridden != 0,
                fr.feed_title.as_deref(),
                sub.feed_title.as_deref(),
            );
            let opts = push::RenderOpts {
                mode: ContentMode::from_str(&cfg.content_mode),
                source: push::SourceDisplay::from_str(&cfg.source_display),
                link_preview: cfg.link_preview,
                lang,
                allow_rich: true,
            };
            let chat_id: i64 = match cfg.chat_id.parse() {
                Ok(id) => id,
                Err(_) => {
                    warn!(chat_id = %cfg.chat_id, feed = %cfg.feed_url, "invalid chat_id, skipping subscription");
                    return Ok(FeedStatus::Ok);
                }
            };
            let chat_title = db::get_chat(&state.db, &cfg.chat_id)
                .await
                .ok()
                .flatten()
                .and_then(|c| c.title)
                .unwrap_or_else(|| cfg.chat_id.clone());

            // A filter-config DB error is not "no filter": defer the entry instead of pushing blocked content.
            let filter_cfg = match db::get_feed_filter(&state.db, &cfg.chat_id, &cfg.feed_url).await
            {
                Ok(cfg) => cfg,
                Err(e) => {
                    warn!(feed = %cfg.feed_url, error = %e, "feed filter read failed, deferring feed");
                    note_platform_failure(
                        stats,
                        &cfg.feed_url,
                        format!("filter config read failed: {:#}", e),
                    )
                    .await;
                    return Ok(FeedStatus::Failed);
                }
            };
            let filter_keywords = filter_cfg.keyword_list();

            let wanted_ids: Vec<String> = fr.entries.iter().map(fetcher::entry_id).collect();
            let known_sent = match db::sent_entry_ids_in_window(
                &state.db,
                &cfg.chat_id,
                &cfg.feed_url,
                &wanted_ids,
            )
            .await
            {
                Ok(s) => s,
                Err(e) => {
                    warn!(
                        feed = %cfg.feed_url,
                        error = %e,
                        "sent-entry batch query failed after fetch, deferring feed"
                    );
                    note_platform_failure(
                        stats,
                        &cfg.feed_url,
                        format!("sent-entry query failed: {:#}", e),
                    )
                    .await;
                    return Ok(FeedStatus::Failed);
                }
            };
            let outbox_ids =
                match db::outbox_entry_ids(&state.db, &cfg.chat_id, &cfg.feed_url).await {
                    Ok(s) => s,
                    Err(e) => {
                        warn!(
                            feed = %cfg.feed_url,
                            error = %e,
                            "outbox batch query failed after fetch, deferring feed"
                        );
                        note_platform_failure(
                            stats,
                            &cfg.feed_url,
                            format!("outbox query failed: {:#}", e),
                        )
                        .await;
                        return Ok(FeedStatus::Failed);
                    }
                };
            let deadline =
                tokio::time::Instant::now() + std::time::Duration::from_secs(FEED_DEADLINE_SECS);
            let mut storage_notice_sent = false;
            let selection = pending::select_pending(
                &fr.entries,
                &known_sent,
                &outbox_ids,
                &filter_cfg,
                &filter_keywords,
                lang,
                deadline,
            );
            if selection.deferred {
                warn!(
                    feed = %cfg.feed_url,
                    "feed filtering deadline reached, remaining entries deferred to next cycle"
                );
            }
            let mut deferred = selection.deferred;
            db::mark_entries_sent(
                &state.db,
                &cfg.chat_id,
                &cfg.feed_url,
                &selection.filtered_ids,
            )
            .await?;
            let pending = selection.entries;
            drop(known_sent);
            drop(outbox_ids);

            // Save ETag/Last-Modified only when all entries drained; a premature 304 permanently swallows deferred entries.
            for entry in pending {
                if tokio::time::Instant::now() >= deadline {
                    warn!(
                        feed = %cfg.feed_url,
                        "feed processing deadline reached, remaining entries deferred to next cycle"
                    );
                    deferred = true;
                    break;
                }
                let eid = fetcher::entry_id(entry);
                match entry_already_handled(state, &cfg.chat_id, &cfg.feed_url, &eid).await {
                    Ok(EntryCheck::Handled) => {
                        debug!(feed = %cfg.feed_url, entry_id = %eid, "entry already handled, skipping");
                        continue;
                    }
                    Ok(EntryCheck::MarkFailed) => {
                        deferred = true;
                        break;
                    }
                    Ok(EntryCheck::NotHandled) => {}
                    Err(e) => {
                        warn!(
                            feed = %cfg.feed_url,
                            entry_id = %eid,
                            error = %e,
                            "entry dedup recheck failed, deferring remaining entries"
                        );
                        deferred = true;
                        break;
                    }
                }
                let prep = match prepare_entry_for_send(
                    state,
                    bot,
                    &cfg,
                    lang,
                    owner_id,
                    &chat_title,
                    &feed_title,
                    entry,
                    &fr,
                    opts,
                    allow_trusted_private,
                    &eid,
                    &mut storage_notice_sent,
                )
                .await?
                {
                    Ok(p) => p,
                    Err(policy::FlowAction::Continue) => continue,
                    Err(policy::FlowAction::DeferContinue) => {
                        deferred = true;
                        continue;
                    }
                    Err(policy::FlowAction::DeferBreak) => {
                        deferred = true;
                        break;
                    }
                };
                let EntryPrep {
                    prepared,
                    dl_retry_note,
                    notify_warnings,
                    notify_oversized,
                    oversized,
                } = prep;
                let meta = fr.metas.get(&eid);

                let action = send_and_handle(&SendAndHandleCtx {
                    state,
                    bot,
                    sub: &sub,
                    cfg: &cfg,
                    lang,
                    owner_id,
                    chat_id,
                    chat_title: &chat_title,
                    feed_title: &feed_title,
                    entry,
                    entry_id: &eid,
                    opts,
                    prepared: &prepared,
                    meta,
                    notify_warnings: &notify_warnings,
                    notify_oversized,
                    oversized: &oversized,
                    dl_retry_note: &dl_retry_note,
                })
                .await?;
                match action {
                    policy::FlowAction::Continue => {}
                    policy::FlowAction::DeferContinue => {
                        deferred = true;
                    }
                    policy::FlowAction::DeferBreak => {
                        deferred = true;
                        break;
                    }
                }
            }

            if !deferred {
                if let Err(e) = db::update_fetch_headers(
                    &state.db,
                    sub.id,
                    fr.http_etag.as_deref(),
                    fr.http_last_modified.as_deref(),
                )
                .await
                {
                    warn!(feed = %sub.feed_url, error = %e, "fetch header update failed");
                }
            }
        }
        Err(FeedFetchError::Deferred) => {
            note_platform_failure(stats, &sub.feed_url, "fetch deferred".to_string()).await;
            return Ok(FeedStatus::Failed);
        }
        Err(FeedFetchError::Failed(e)) => {
            feed_failed = true;
            handle_fetch_failure(state, bot, &sub, lang, &e, stats).await?;
        }
    }

    Ok(if feed_failed {
        FeedStatus::Failed
    } else {
        FeedStatus::Ok
    })
}

fn platform_of_url(feed_url: &str) -> Option<&'static str> {
    crate::platforms::platform_for_url(feed_url).map(|p| p.id)
}

async fn note_platform_failure(stats: &PlatRoundStats, feed_url: &str, msg: String) {
    if let Some(p) = platform_of_url(feed_url) {
        stats.last_err.lock().await.insert(p, msg);
    }
}

fn cooldown_active(stored: Option<&str>, now: i64) -> bool {
    stored
        .and_then(|s| s.parse::<i64>().ok())
        .is_some_and(|until| until > now)
}

async fn platform_cooldown_active(state: &AppState, platform: &'static str) -> bool {
    let key = db::setting_key::platform_cooldown(platform);
    match db::get_setting(&state.db, &key).await {
        Ok(v) => cooldown_active(v.as_deref(), Timestamp::now().as_second()),
        Err(e) => {
            warn!(platform = platform, error = %e, "platform cooldown read failed, proceeding");
            false
        }
    }
}

fn marks_cookie_expired(error: &anyhow::Error, err_msg: &str) -> bool {
    let mut auth_expired = false;
    let mut source_forbidden = false;
    for cause in error.chain() {
        match cause.downcast_ref::<crate::platforms::PlatformError>() {
            Some(crate::platforms::PlatformError::AuthExpired { .. }) => auth_expired = true,
            Some(crate::platforms::PlatformError::SourceForbidden { .. }) => {
                source_forbidden = true;
            }
            _ => {}
        }
    }
    auth_expired || (!source_forbidden && err_msg.to_lowercase().contains("cookie"))
}

async fn maybe_notify_platform_down(bot: &Client, state: &AppState, platform: &str, err_msg: &str) {
    let health_key = db::setting_key::platform_health(platform);
    let flipped = match db::flip_setting_once(&state.db, &health_key, "down").await {
        Ok(f) => f,
        Err(e) => {
            warn!(platform = platform, error = %e, "platform down flip failed, alert may be lost this round");
            return;
        }
    };
    if !flipped {
        return;
    }

    let label = crate::platforms::find_platform(platform)
        .map(|p| p.label)
        .unwrap_or(platform);

    let delivered = notify_admins_html(bot, state, |lang| {
        i18n::fill(
            i18n::t(lang, "notif_platform_down"),
            &[label, &crate::push::escape_html(err_msg)],
        )
    })
    .await;
    if !delivered {
        if let Err(e) = db::set_setting(&state.db, &health_key, "ok").await {
            warn!(platform = platform, error = %e, "failed to restore health bit after undelivered alert");
        } else {
            warn!(
                platform = platform,
                "platform-down alert undelivered; will retry next round"
            );
        }
    }
}

async fn maybe_notify_platform_recovered(bot: &Client, state: &AppState, platform: &str) {
    let health_key = db::setting_key::platform_health(platform);
    let was_down = matches!(
        db::get_setting(&state.db, &health_key).await,
        Ok(Some(v)) if v == "down"
    );
    if !was_down {
        return;
    }

    let flipped = match db::flip_setting_once(&state.db, &health_key, "ok").await {
        Ok(f) => f,
        Err(e) => {
            warn!(platform = platform, error = %e, "platform recovery flip failed");
            return;
        }
    };
    if !flipped {
        return;
    }

    db::set_setting(
        &state.db,
        &db::setting_key::cookie_expired_notified(platform),
        "0",
    )
    .await
    .ok();

    let label = crate::platforms::find_platform(platform)
        .map(|p| p.label)
        .unwrap_or(platform);
    let delivered = notify_admins_html(bot, state, |lang| {
        i18n::fill(i18n::t(lang, "notif_platform_recovered"), &[label])
    })
    .await;
    if !delivered {
        if let Err(e) = db::set_setting(&state.db, &health_key, "down").await {
            warn!(platform = platform, error = %e, "failed to restore health bit after undelivered recovery");
        } else {
            warn!(
                platform = platform,
                "platform-recovered alert undelivered; will retry next round"
            );
        }
    }
}

pub async fn register_outbox_retry_job(
    sched: &JobScheduler,
    state: AppState,
    bot: Client,
    probe_bot: Client,
) -> anyhow::Result<()> {
    sched
        .add(Job::new_async(EVERY_5_MINUTES_CRON, move |_uuid, _l| {
            let state = state.clone();
            let bot = bot.clone();
            let probe_bot = probe_bot.clone();
            Box::pin(async move {
                if let Err(e) = run_outbox_retry(&state, &bot, &probe_bot).await {
                    error!(error = %e, "outbox retry cycle failed");
                }
            })
        })?)
        .await?;
    Ok(())
}

fn outbox_backoff_secs(attempts: i64) -> i64 {
    match attempts {
        0 => 60,
        1 => 300,
        2 => 900,
        3 => 1800,
        4 => 3600,
        _ => 7200,
    }
}

const OUTBOX_ABANDON_SECS: i64 = 72 * 3600;
const OUTBOX_UNATTEMPTED_MAX_SECS: i64 = 7 * 24 * 3600;

const OUTBOX_BATCH_LIMIT: i64 = 25;

fn migrated_chat_id_from_error(e: &anyhow::Error) -> Option<String> {
    let Some(vaegram::Error::Rpc(rpc)) = e.downcast_ref::<vaegram::Error>() else {
        return None;
    };
    if rpc.name != "CHAT_MIGRATE" {
        return None;
    }
    let channel_id = rpc.value?;
    Some(vaegram::utils::get_channel_id(i64::from(channel_id)).to_string())
}

async fn bump_send_failure(ctx: &SendFailureCtx<'_>) -> Option<i64> {
    let cfg = ctx.cfg;
    match db::bump_send_failure(
        &ctx.state.db,
        ctx.sub.id,
        &cfg.chat_id,
        &cfg.feed_url,
        MAX_SEND_FAILURES,
    )
    .await
    {
        Ok(count) => count,
        Err(e) => {
            warn!(feed = %cfg.feed_url, error = %e, "send-failure counter update failed");
            None
        }
    }
}

async fn disable_after_send_failures(
    ctx: &SendFailureCtx<'_>,
    failures: Option<i64>,
    err_str: &str,
) -> policy::FlowAction {
    if failures.is_none() {
        return policy::FlowAction::Continue;
    }
    let state = ctx.state;
    let cfg = ctx.cfg;
    match db::disable_subscription_if_send_failures_reached(
        &state.db,
        ctx.sub.id,
        &cfg.chat_id,
        &cfg.feed_url,
        MAX_SEND_FAILURES,
    )
    .await
    {
        Ok(Some(failures)) => {
            let name = if ctx.feed_title.is_empty() {
                &cfg.feed_url
            } else {
                ctx.feed_title
            };
            let msg = i18n::fill(
                i18n::t(ctx.lang, "notif_send_failed_disabled"),
                &[&push::escape_html(name), &failures.to_string()],
            );
            notify_owner_html(ctx.bot, state, &cfg.chat_id, &msg).await;
            warn!(
                feed = %cfg.feed_url,
                failures,
                error = %err_str,
                "source auto-disabled after repeated send failures"
            );
            policy::FlowAction::DeferBreak
        }
        Ok(None) => policy::FlowAction::Continue,
        Err(e) => {
            warn!(feed = %cfg.feed_url, error = %e, "failed to auto-disable after send failures");
            policy::FlowAction::Continue
        }
    }
}

async fn clear_send_failure(state: &AppState, chat_id: &str, feed_url: &str) {
    if let Err(e) =
        db::delete_setting(&state.db, &db::setting_key::send_fail(chat_id, feed_url)).await
    {
        debug!(feed = %feed_url, error = %e, "failed to clear send-failure counter");
    }
}

async fn drop_outbox_row(state: &AppState, row_id: i64) {
    match db::outbox_delete(&state.db, row_id).await {
        Ok(()) => {
            if let Err(e) =
                db::delete_setting(&state.db, &db::setting_key::outbox_media_lost(row_id)).await
            {
                warn!(row_id, error = %e, "outbox: failed to clear media-lost flag");
            }
        }
        Err(e) => {
            warn!(row_id, error = %e, "outbox: failed to delete entry; keeping related flags")
        }
    }
}

async fn default_owner_lang(state: &AppState, chat_id: &str) -> Lang {
    match db::get_chat_owner(&state.db, chat_id).await {
        Ok(Some(owner)) => owner_lang(state, owner).await,
        _ => Lang::En,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeliveredUnmarkedAction {
    NotRemembered,
    Dropped,
    MarkFailed,
}

// Previously delivered but unmarked entries must be marked and dropped before any timeout or
// media-abandon decision; otherwise the owner gets a false abandonment notice.
async fn resolve_delivered_unmarked(
    state: &AppState,
    row: &db::OutboxRow,
) -> DeliveredUnmarkedAction {
    if !state
        .is_delivered_unmarked(&row.chat_id, &row.feed_url, &row.entry_id)
        .await
    {
        return DeliveredUnmarkedAction::NotRemembered;
    }
    match db::mark_entry_sent(&state.db, &row.chat_id, &row.feed_url, &row.entry_id).await {
        Ok(()) => {
            state
                .forget_delivered_unmarked(&row.chat_id, &row.feed_url, &row.entry_id)
                .await;
            info!(entry_id = %row.entry_id, feed = %row.feed_url, "outbox entry previously delivered; marked sent and dropped");
            DeliveredUnmarkedAction::Dropped
        }
        Err(e) => {
            warn!(entry_id = %row.entry_id, feed = %row.feed_url, error = %e, "outbox entry previously delivered but mark still fails; skipping send");
            DeliveredUnmarkedAction::MarkFailed
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutboxAbandonTimeout {
    Unattempted7d,
    Attempted72h,
}

impl OutboxAbandonTimeout {
    fn notification_key(self) -> &'static str {
        match self {
            Self::Unattempted7d => "notif_timeout_7d",
            Self::Attempted72h => "notif_timeout_72h",
        }
    }

    fn log_reason(self) -> &'static str {
        match self {
            Self::Unattempted7d => "7d without delivery attempt",
            Self::Attempted72h => "72h of retries",
        }
    }
}

fn outbox_abandon_timeout(
    created_at: i64,
    first_attempt_at: Option<i64>,
    attempts: i64,
    now: i64,
) -> Option<OutboxAbandonTimeout> {
    if attempts <= 0 {
        return (now - created_at >= OUTBOX_UNATTEMPTED_MAX_SECS)
            .then_some(OutboxAbandonTimeout::Unattempted7d);
    }
    let anchor = first_attempt_at.unwrap_or(created_at);
    (now - anchor >= OUTBOX_ABANDON_SECS).then_some(OutboxAbandonTimeout::Attempted72h)
}

async fn abandon_outbox_row(
    bot: &Client,
    state: &AppState,
    row: &db::OutboxRow,
    reason_key: &str,
) -> bool {
    // Mark first: if the write fails, the row stays queued and is retried next tick without
    // sending the same abandonment notice again.
    if let Err(e) = db::mark_entry_sent(&state.db, &row.chat_id, &row.feed_url, &row.entry_id).await
    {
        warn!(entry_id = %row.entry_id, error = %e, "outbox: failed to mark abandoned entry as sent; keeping the row");
        return false;
    }
    let lang = default_owner_lang(state, &row.chat_id).await;
    let entry_link = extract_entry_link_from_json(&row.entry_json);
    let msg = push_fail_msg(
        lang,
        i18n::t(lang, "notif_abandoned"),
        &row.feed_title,
        i18n::t(lang, reason_key),
        "label_source",
        entry_link.as_deref().unwrap_or(""),
    );
    notify_owner_html(bot, state, &row.chat_id, &msg).await;
    drop_outbox_row(state, row.id).await;
    true
}

async fn outbox_notice_context(
    state: &AppState,
    row: &db::OutboxRow,
) -> (String, Lang, Option<i64>) {
    let chat_title = db::get_chat(&state.db, &row.chat_id)
        .await
        .ok()
        .flatten()
        .and_then(|c| c.title.or(c.username))
        .unwrap_or_else(|| row.chat_id.clone());
    let (lang, owner_id) = match db::get_chat_owner(&state.db, &row.chat_id).await {
        Ok(Some(owner)) => (owner_lang(state, owner).await, Some(owner)),
        _ => (Lang::En, None),
    };
    (chat_title, lang, owner_id)
}

fn outbox_recheck_deliverable(result: &anyhow::Result<Option<bool>>) -> bool {
    matches!(result, Ok(Some(true)))
}

async fn maybe_notify_outbox_media_lost(
    bot: &Client,
    state: &AppState,
    row: &db::OutboxRow,
    original: usize,
    remaining: usize,
) {
    let key = db::setting_key::outbox_media_lost(row.id);
    match db::get_setting(&state.db, &key).await {
        Ok(Some(_)) => return,
        Ok(None) => {}
        Err(e) => {
            warn!(entry_id = %row.entry_id, error = %e, "outbox media-lost flag read failed, skipping notice");
            return;
        }
    }
    let lang = match db::get_chat_owner(&state.db, &row.chat_id).await {
        Ok(Some(owner)) => owner_lang(state, owner).await,
        Ok(None) => {
            warn!(chat_id = %row.chat_id, "cannot notify media loss: chat has no owner");
            return;
        }
        Err(e) => {
            warn!(chat_id = %row.chat_id, error = %e, "cannot notify media loss: owner lookup failed");
            return;
        }
    };
    let mut msg = i18n::fill(
        i18n::t(lang, "notif_outbox_media_expired"),
        &[
            &original.to_string(),
            &remaining.to_string(),
            &push::escape_html(&row.feed_title),
        ],
    );
    let entry_link = extract_entry_link_from_json(&row.entry_json);
    push_line(
        &mut msg,
        lang,
        "label_source",
        entry_link.as_deref().unwrap_or(""),
    );
    notify_owner_html(bot, state, &row.chat_id, &msg).await;
    if let Err(e) = db::set_setting(&state.db, &key, "1").await {
        warn!(entry_id = %row.entry_id, error = %e, "outbox media-lost flag write failed, notice may repeat");
    }
}

async fn run_outbox_retry(
    state: &AppState,
    bot: &Client,
    probe_bot: &Client,
) -> anyhow::Result<()> {
    if state
        .outbox_retry_active
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::Acquire,
            std::sync::atomic::Ordering::Acquire,
        )
        .is_err()
    {
        return Ok(());
    }
    let _guard = crate::state::ActiveFlagGuard(state.outbox_retry_active.clone());
    if let Err(e) = crate::get_me_probe(probe_bot).await {
        warn!(error = %e, "telegram unreachable, skipping outbox retry");
        return Ok(());
    }

    let now = Timestamp::now().as_second();
    let allowed_owner_ids = state.config.allowed_owner_ids();
    match db::delete_ineligible_owner_outbox_before(
        &state.db,
        now.saturating_sub(OUTBOX_UNATTEMPTED_MAX_SECS),
        &allowed_owner_ids,
    )
    .await
    {
        Ok(0) => {}
        Ok(n) => debug!(
            count = n,
            "silently removed outbox rows for ineligible owners"
        ),
        Err(e) => warn!(error = %e, "failed to purge ineligible-owner outbox rows"),
    }
    let due_ids =
        db::outbox_due_ids(&state.db, now, OUTBOX_BATCH_LIMIT, &allowed_owner_ids).await?;
    let expired_ids = match db::outbox_expired_undeliverable_ids(
        &state.db,
        now.saturating_sub(OUTBOX_UNATTEMPTED_MAX_SECS),
        now.saturating_sub(OUTBOX_ABANDON_SECS),
        OUTBOX_BATCH_LIMIT,
        &allowed_owner_ids,
    )
    .await
    {
        Ok(ids) => ids,
        Err(e) => {
            warn!(error = %e, "outbox: expired undeliverable query failed");
            Vec::new()
        }
    };
    if due_ids.is_empty() && expired_ids.is_empty() {
        return Ok(());
    }
    if due_ids.len() as i64 == OUTBOX_BATCH_LIMIT {
        warn!(
            batch = OUTBOX_BATCH_LIMIT,
            "outbox retry batch is full; a backlog may be forming"
        );
    }

    let due_count = due_ids.len();
    let round_started = std::time::Instant::now();
    let mut sent = 0usize;
    let mut retried = 0usize;
    let mut abandoned = 0usize;
    let mut dropped = 0usize;
    let mut skipped = 0usize;

    for id in due_ids {
        let row = match db::outbox_get(&state.db, id).await {
            Ok(Some(row)) => row,
            Ok(None) => {
                dropped += 1;
                continue;
            }
            Err(e) => {
                warn!(outbox_id = id, error = %e, "outbox: row fetch failed, skipping");
                skipped += 1;
                continue;
            }
        };
        match db::is_entry_sent(&state.db, &row.chat_id, &row.feed_url, &row.entry_id).await {
            Ok(true) => {
                info!(entry_id = %row.entry_id, feed = %row.feed_url, "outbox entry already sent, dropping");
                drop_outbox_row(state, row.id).await;
                dropped += 1;
                continue;
            }
            Ok(false) => {}
            Err(e) => {
                warn!(entry_id = %row.entry_id, error = %e, "outbox: is_entry_sent check failed, skipping this round (fail-closed)");
                skipped += 1;
                continue;
            }
        }
        match resolve_delivered_unmarked(state, &row).await {
            DeliveredUnmarkedAction::Dropped => {
                drop_outbox_row(state, row.id).await;
                dropped += 1;
                continue;
            }
            DeliveredUnmarkedAction::MarkFailed => {
                skipped += 1;
                continue;
            }
            DeliveredUnmarkedAction::NotRemembered => {}
        }

        let row_now = Timestamp::now().as_second();
        if let Some(timeout) =
            outbox_abandon_timeout(row.created_at, row.first_attempt_at, row.attempts, row_now)
        {
            warn!(
                entry_id = %row.entry_id,
                feed = %row.feed_url,
                attempts = row.attempts,
                reason = timeout.log_reason(),
                "outbox entry abandoned after timeout"
            );
            if abandon_outbox_row(bot, state, &row, timeout.notification_key()).await {
                abandoned += 1;
            } else {
                skipped += 1;
            }
            continue;
        }

        let entry: feed_rs::model::Entry = match serde_json::from_str(&row.entry_json) {
            Ok(e) => e,
            Err(e) => {
                error!(entry_id = %row.entry_id, error = %e, "outbox: failed to deserialize entry");
                if abandon_outbox_row(bot, state, &row, "notif_entry_unreadable").await {
                    abandoned += 1;
                } else {
                    skipped += 1;
                }
                continue;
            }
        };

        let all_media: Vec<crate::media::MediaItem> = if row.media_json.trim().is_empty() {
            warn!(entry_id = %row.entry_id, "outbox: media_json is empty");
            Vec::new()
        } else {
            serde_json::from_str(&row.media_json).unwrap_or_else(|e| {
                warn!(entry_id = %row.entry_id, error = %e, "outbox: media_json deserialize failed");
                Vec::new()
            })
        };
        let had_media = !all_media.is_empty();
        let original_count = all_media.len();
        let media_items: Vec<crate::media::MediaItem> =
            all_media.into_iter().filter(|m| m.path.exists()).collect();
        let media_lost = had_media && media_items.len() < original_count;

        let lang = default_owner_lang(state, &row.chat_id).await;
        let opts = push::RenderOpts {
            mode: ContentMode::from_str(&row.content_mode),
            source: push::SourceDisplay::from_str(&row.source_display),
            link_preview: row.link_preview,
            lang,
            allow_rich: false,
        };

        if opts.mode == ContentMode::MediaOnly && media_items.is_empty() {
            let reason = if had_media {
                "notif_media_expired"
            } else {
                "notif_media_unreadable"
            };
            warn!(
                entry_id = %row.entry_id,
                feed = %row.feed_url,
                "outbox entry abandoned: MediaOnly without sendable media"
            );
            if abandon_outbox_row(bot, state, &row, reason).await {
                abandoned += 1;
            } else {
                skipped += 1;
            }
            continue;
        }

        if media_lost {
            if !media_items.is_empty() {
                warn!(
                    entry_id = %row.entry_id,
                    feed = %row.feed_url,
                    original = original_count,
                    remaining = media_items.len(),
                    "outbox retry: some media files expired, sending with reduced media"
                );
            } else {
                warn!(
                    entry_id = %row.entry_id,
                    feed = %row.feed_url,
                    original = original_count,
                    "outbox retry: all media files expired, sending as text"
                );
            }
        }
        let chat_id: i64 = match row.chat_id.parse() {
            Ok(id) => id,
            Err(_) => {
                warn!(chat_id = %row.chat_id, entry_id = %row.entry_id, "outbox: invalid chat_id, dropping entry");
                drop_outbox_row(state, row.id).await;
                dropped += 1;
                continue;
            }
        };
        let author = row.author.as_deref();

        match db::is_entry_sent(&state.db, &row.chat_id, &row.feed_url, &row.entry_id).await {
            Ok(true) => {
                info!(entry_id = %row.entry_id, feed = %row.feed_url, "outbox entry sent between fetch and send, dropping");
                drop_outbox_row(state, row.id).await;
                dropped += 1;
                continue;
            }
            Ok(false) => {}
            Err(e) => {
                warn!(entry_id = %row.entry_id, error = %e, "outbox: second is_entry_sent check failed, skipping this round (fail-closed)");
                skipped += 1;
                continue;
            }
        }

        if media_lost {
            maybe_notify_outbox_media_lost(bot, state, &row, original_count, media_items.len())
                .await;
        }

        let outbox_meta: Option<crate::entrymeta::EntryMeta> = if row.meta_json.is_empty() {
            None
        } else {
            serde_json::from_str(&row.meta_json).ok()
        };
        let meta_ref = outbox_meta.as_ref();

        let deliverable =
            db::subscription_deliverable(&state.db, &row.chat_id, &row.feed_url).await;
        if !outbox_recheck_deliverable(&deliverable) {
            match deliverable {
                Ok(state_now) => warn!(
                    entry_id = %row.entry_id,
                    feed = %row.feed_url,
                    deliverable = ?state_now,
                    "outbox: subscription no longer deliverable, skipping this round"
                ),
                Err(e) => warn!(
                    entry_id = %row.entry_id,
                    feed = %row.feed_url,
                    error = %e,
                    "outbox: deliverability recheck failed, skipping this round (fail-closed)"
                ),
            }
            skipped += 1;
            continue;
        }

        let result = if media_items.is_empty() {
            push::send_text_only(
                bot,
                chat_id,
                &entry,
                &row.feed_title,
                author,
                opts,
                meta_ref,
            )
            .await
        } else {
            push::send_entry_with_media(
                bot,
                &state.db,
                chat_id,
                push::PushCtx {
                    entry: &entry,
                    feed_title: &row.feed_title,
                    author,
                    opts,
                    caption_above_media: row.caption_above_media,
                    media: &media_items,
                    meta: meta_ref,
                },
            )
            .await
        };

        match result {
            Ok(send_outcome) => {
                info!(entry_id = %row.entry_id, feed = %row.feed_url, "outbox retry succeeded");
                let needs_notice = send_outcome.text_partial
                    || send_outcome.media_failed
                    || send_outcome.uncertain;
                let (chat_title, lang, owner_id) = if needs_notice {
                    outbox_notice_context(state, &row).await
                } else {
                    (String::new(), Lang::En, None)
                };
                let entry_link = fetcher::entry_link(&entry).unwrap_or_default();
                let effects = SendSuccessCtx {
                    bot,
                    state,
                    chat_id: &row.chat_id,
                    feed_url: &row.feed_url,
                    entry_id: &row.entry_id,
                    chat_title: &chat_title,
                    lang,
                };
                let marked = apply_send_success(
                    &effects,
                    &send_outcome,
                    &SendSuccessExtras {
                        owner_id,
                        feed_title: &row.feed_title,
                        entry_link: &entry_link,
                        download_warnings: &[],
                        oversized: &[],
                        notify_oversized: false,
                        dl_retry_note: "",
                        outbox_row_id: Some(row.id),
                    },
                    "outbox: failed to mark entry sent (may re-push on re-subscribe)",
                )
                .await;
                if marked {
                    sent += 1;
                } else {
                    skipped += 1;
                }
            }
            Err(e) => {
                if let Some(new_id) = migrated_chat_id_from_error(&e) {
                    match db::migrate_chat_id(&state.db, &row.chat_id, &new_id).await {
                        Ok(()) => {
                            info!(
                                old_chat_id = %row.chat_id,
                                new_chat_id = %new_id,
                                "outbox row migrated after send error"
                            );
                            skipped += 1;
                            continue;
                        }
                        Err(me) => warn!(
                            old_chat_id = %row.chat_id,
                            new_chat_id = %new_id,
                            error = %me,
                            "outbox chat id migration failed"
                        ),
                    }
                }
                if crate::sendpolicy::is_ambiguous_send_error(&e) {
                    warn!(
                        entry_id = %row.entry_id,
                        feed = %row.feed_url,
                        error = %e,
                        "outbox retry outcome uncertain; not resending"
                    );
                    sent += 1;
                    let (chat_title, lang, owner_id) = outbox_notice_context(state, &row).await;
                    let entry_link = fetcher::entry_link(&entry).unwrap_or_default();
                    let outcome = push::SendOutcome {
                        entry_link: Some(entry_link.clone()),
                        uncertain: true,
                        ..push::SendOutcome::default()
                    };
                    let effects = SendSuccessCtx {
                        bot,
                        state,
                        chat_id: &row.chat_id,
                        feed_url: &row.feed_url,
                        entry_id: &row.entry_id,
                        chat_title: &chat_title,
                        lang,
                    };
                    let _ = apply_send_success(
                        &effects,
                        &outcome,
                        &SendSuccessExtras {
                            owner_id,
                            feed_title: &row.feed_title,
                            entry_link: &entry_link,
                            download_warnings: &[],
                            oversized: &[],
                            notify_oversized: false,
                            dl_retry_note: "",
                            outbox_row_id: Some(row.id),
                        },
                        "outbox: failed to mark entry sent (may re-push on re-subscribe)",
                    )
                    .await;
                    continue;
                }
                let attempts = row.attempts.saturating_add(1);
                retried += 1;
                let backoff = outbox_backoff_secs(attempts);
                let retry_now = Timestamp::now().as_second();
                let next_retry = retry_now + backoff;
                warn!(
                    entry_id = %row.entry_id,
                    feed = %row.feed_url,
                    attempts = attempts,
                    next_in_secs = backoff,
                    error = %e,
                    "outbox retry failed"
                );
                if let Err(e) = db::outbox_update_retry(
                    &state.db,
                    row.id,
                    attempts,
                    next_retry,
                    retry_now,
                    &format!("{:#}", e),
                )
                .await
                {
                    warn!(entry_id = %row.entry_id, error = %e, "outbox: failed to update retry state");
                }
            }
        }
    }
    for id in expired_ids {
        let row = match db::outbox_get(&state.db, id).await {
            Ok(Some(row)) => row,
            Ok(None) => {
                dropped += 1;
                continue;
            }
            Err(e) => {
                warn!(outbox_id = id, error = %e, "outbox: expired row fetch failed, skipping");
                skipped += 1;
                continue;
            }
        };
        match db::is_entry_sent(&state.db, &row.chat_id, &row.feed_url, &row.entry_id).await {
            Ok(true) => {
                drop_outbox_row(state, row.id).await;
                dropped += 1;
                continue;
            }
            Ok(false) => {}
            Err(e) => {
                warn!(entry_id = %row.entry_id, error = %e, "outbox: expired is_entry_sent check failed, skipping (fail-closed)");
                skipped += 1;
                continue;
            }
        }
        match resolve_delivered_unmarked(state, &row).await {
            DeliveredUnmarkedAction::Dropped => {
                drop_outbox_row(state, row.id).await;
                dropped += 1;
                continue;
            }
            DeliveredUnmarkedAction::MarkFailed => {
                skipped += 1;
                continue;
            }
            DeliveredUnmarkedAction::NotRemembered => {}
        }
        let row_now = Timestamp::now().as_second();
        let Some(timeout) =
            outbox_abandon_timeout(row.created_at, row.first_attempt_at, row.attempts, row_now)
        else {
            continue;
        };
        warn!(
            entry_id = %row.entry_id,
            feed = %row.feed_url,
            attempts = row.attempts,
            reason = timeout.log_reason(),
            "outbox entry abandoned while undeliverable after timeout"
        );
        if abandon_outbox_row(bot, state, &row, timeout.notification_key()).await {
            abandoned += 1;
        } else {
            skipped += 1;
        }
    }
    info!(
        due = due_count,
        sent,
        retried,
        abandoned,
        dropped,
        skipped,
        elapsed_ms = round_started.elapsed().as_millis() as u64,
        "outbox retry: summary"
    );
    Ok(())
}

fn extract_entry_link_from_json(entry_json: &str) -> Option<String> {
    serde_json::from_str::<feed_rs::model::Entry>(entry_json)
        .ok()
        .and_then(|e| fetcher::entry_link(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_expiry_classification_ignores_source_forbidden_details() {
        let forbidden = crate::platforms::source_forbidden("X", 403, "cookie challenge");
        assert!(!marks_cookie_expired(
            &forbidden,
            &format!("{:#}", forbidden)
        ));
        let expired = crate::platforms::auth_expired("X", "HTTP 401");
        assert!(marks_cookie_expired(&expired, &format!("{:#}", expired)));
        assert!(marks_cookie_expired(
            &anyhow::anyhow!("Weibo cookie invalid"),
            "Weibo cookie invalid"
        ));
        let missing =
            "X feeds require an admin-configured login credential (admin: configure it from the bot menu)";
        assert!(!marks_cookie_expired(&anyhow::anyhow!(missing), missing));
        let weibo_missing = "weibo feeds require an admin-configured login credential (admin: configure it from the bot menu)";
        assert!(!marks_cookie_expired(
            &anyhow::anyhow!(weibo_missing),
            weibo_missing
        ));
    }

    #[test]
    fn delivered_but_unpersisted_defers_header_updates() {
        assert_eq!(
            success_persistence_action(true),
            policy::FlowAction::Continue
        );
        assert_eq!(
            success_persistence_action(false),
            policy::FlowAction::DeferContinue
        );
    }

    #[test]
    fn outbox_deliverability_recheck_requires_explicit_true() {
        assert!(outbox_recheck_deliverable(&Ok(Some(true))));
        assert!(!outbox_recheck_deliverable(&Ok(Some(false))));
        assert!(!outbox_recheck_deliverable(&Ok(None)));
        assert!(!outbox_recheck_deliverable(&Err(anyhow::anyhow!(
            "database is locked"
        ))));
    }

    #[test]
    fn outbox_abandon_timeout_distinguishes_unattempted_and_retried_windows() {
        let now = 1_000_000_000;
        assert_eq!(
            outbox_abandon_timeout(now - 5 * 24 * 3600, None, 0, now),
            None
        );
        assert_eq!(
            outbox_abandon_timeout(now - OUTBOX_UNATTEMPTED_MAX_SECS + 1, None, 0, now),
            None
        );
        let unattempted =
            outbox_abandon_timeout(now - OUTBOX_UNATTEMPTED_MAX_SECS, None, 0, now).unwrap();
        assert_eq!(unattempted, OutboxAbandonTimeout::Unattempted7d);
        assert_eq!(unattempted.notification_key(), "notif_timeout_7d");
        assert_eq!(unattempted.log_reason(), "7d without delivery attempt");

        let attempted = outbox_abandon_timeout(
            now - 10 * 24 * 3600,
            Some(now - OUTBOX_ABANDON_SECS),
            5,
            now,
        )
        .unwrap();
        assert_eq!(attempted, OutboxAbandonTimeout::Attempted72h);
        assert_eq!(attempted.notification_key(), "notif_timeout_72h");
        assert_eq!(attempted.log_reason(), "72h of retries");

        assert_eq!(
            outbox_abandon_timeout(
                now - 10 * 24 * 3600,
                Some(now - OUTBOX_ABANDON_SECS + 1),
                2,
                now
            ),
            None
        );
        assert_eq!(
            outbox_abandon_timeout(now - OUTBOX_ABANDON_SECS, None, 1, now),
            Some(OutboxAbandonTimeout::Attempted72h)
        );
    }

    #[test]
    fn stale_zero_counts_up_and_warns_on_multiples() {
        assert_eq!(stale_zero_next(0), (1, false));
        assert_eq!(stale_zero_next(18), (19, false));
        assert_eq!(stale_zero_next(STALE_ZERO_WARN_ROUNDS - 1), (20, true));
        assert_eq!(stale_zero_next(39), (40, true));
        assert_eq!(stale_zero_next(40), (41, false));
        assert_eq!(stale_zero_next(60), (61, false));
    }

    #[test]
    fn cooldown_active_compares_timestamp() {
        assert!(cooldown_active(Some("100"), 99));
        assert!(!cooldown_active(Some("100"), 100));
        assert!(!cooldown_active(Some("not-a-number"), 0));
        assert!(!cooldown_active(None, 0));
    }

    #[test]
    fn fetch_retry_delay_covers_only_transient_failures() {
        let status = |code: u16| {
            anyhow::Error::new(crate::fetcher::HttpStatusError {
                status: code,
                message: format!("HTTP {code}"),
            })
        };
        assert_eq!(
            fetch_retry_delay(&anyhow::anyhow!("dns resolve failed: https://example.com")),
            Some(FETCH_RETRY_DELAY)
        );
        assert_eq!(
            fetch_retry_delay(&status(429)),
            Some(FETCH_RATE_LIMIT_RETRY_DELAY)
        );
        assert_eq!(
            fetch_retry_delay(&status(500)),
            Some(FETCH_SERVER_ERROR_RETRY_DELAY)
        );
        assert_eq!(
            fetch_retry_delay(&status(503)),
            Some(FETCH_SERVER_ERROR_RETRY_DELAY)
        );
        for code in [400, 401, 403, 404, 304] {
            assert_eq!(fetch_retry_delay(&status(code)), None, "HTTP {code}");
        }
        for message in [
            "parse failed: https://example.com",
            "too many redirects (>5): https://example.com",
            "redirect without Location header",
            "blocked: private/loopback address: http://127.0.0.1/",
            "Weibo cookie expired: HTTP 401",
            "weibo API returned an error: bad request",
        ] {
            assert_eq!(
                fetch_retry_delay(&anyhow::anyhow!("{message}")),
                None,
                "{message}"
            );
        }
    }

    #[tokio::test]
    async fn fetch_retry_delay_treats_reqwest_connect_errors_as_transient() {
        crate::install_ring_crypto_provider();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap();
        let err = client
            .get(format!("http://{}/", addr))
            .send()
            .await
            .expect_err("closed port must refuse the connection");
        assert!(err.is_connect());
        assert_eq!(
            fetch_retry_delay(&anyhow::Error::new(err)),
            Some(FETCH_RETRY_DELAY)
        );
    }
}
