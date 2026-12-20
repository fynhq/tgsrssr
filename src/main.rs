#![forbid(unsafe_code)]

mod callback_protocol;
mod callbacks;
mod cleanup;
mod commands;
mod config;
mod db;
mod entrymeta;
mod errors;
mod fetcher;
mod fsutil;
mod htmlentities;
mod htmltable;
mod htmltext;
mod httpfollow;
mod i18n;
mod langpref;
mod limits;
mod logging;
mod media;
mod notify;
mod platforms;
mod push;
mod richmsg;
mod scheduler;
mod sendpolicy;
mod ssrf;
mod state;
mod timeutil;
mod ui;

use crate::errors::ResponseResult;
use tokio_cron_scheduler::{Job, JobScheduler};
use tracing::{debug, error, info, warn};
use vaegram::types::{BotCommand, BotCommandScope, CallbackQuery, ChatMemberUpdated, Message};
use vaegram::Client;

use commands::Command;
use config::Config;
use i18n::Lang;
use state::AppState;

// reqwest 0.13 uses rustls-no-provider; install ring before any client is built.
fn install_ring_crypto_provider() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    install_ring_crypto_provider();

    let cfg = Config::from_env()?;

    let _log_guard = logging::init_logging(&cfg.log_dir)?;

    info!("starting tgsrssr v{}", commands::VERSION);

    if cfg.rss_proxy.is_some() {
        info!(
            "RSS proxy enabled: SSRF veto allows a local DNS lookup failure to proceed via the proxy; platform APIs skip local DNS checks behind the proxy. Scope the proxy ACL accordingly."
        );
    }
    if cfg.bot_proxy.is_some() {
        info!("Telegram proxy enabled (BOT_PROXY); RSS traffic keeps using RSS_PROXY/RSS_NO_PROXY");
    }
    if !cfg.rss_trusted_private_hosts.is_empty() {
        tracing::warn!(
            hosts = ?cfg.rss_trusted_private_hosts,
            scope = ?cfg.rss_trusted_private_scope,
            "trusted private feed hosts enabled: an explicit private-network bypass for the admin/trusted users, NOT a general private allowlist"
        );
    }

    std::fs::create_dir_all(cfg.media_dir.join("outbound"))?;

    let db_pool = db::connect(&cfg.db_path).await?;
    info!(db = %cfg.db_path.display(), "database connected");
    match db::normalize_telegram_entry_ids(&db_pool).await {
        Ok(0) => {}
        Ok(rows) => info!(rows, "normalized legacy Telegram entry ids"),
        Err(e) => {
            tracing::warn!(error = %e, "legacy Telegram entry id normalization failed; first fetch may re-push the visible window")
        }
    }

    if let Some(parent) = cfg.session_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let (client, bot_username) = establish_bot(&cfg).await?;
    let bot = client.clone();
    let probe_bot = client.clone();

    let state = AppState::new(cfg.clone(), db_pool.clone(), bot_username)?;

    platforms::migrate_legacy_cookies(&state).await;
    platforms::load_persisted_cookies(&state).await;

    cleanup::run_startup_cleanup(&cfg, &db_pool).await;
    state.media_budget.invalidate();

    let all_cmds: Vec<BotCommand> = Command::bot_commands()
        .into_iter()
        .filter(|c| !is_hidden_from_menu(&c.command))
        .collect();
    let user_cmds: Vec<BotCommand> = all_cmds
        .iter()
        .filter(|c| !is_admin_only_command(&c.command))
        .cloned()
        .collect();
    let private_scope = BotCommandScope::AllPrivateChats;
    for (lang, list) in menu_variants(&user_cmds) {
        let mut req = bot.set_bot_commands(list).scope(private_scope.clone());
        if let Some(l) = &lang {
            req = req.language_code(l.clone());
        }
        if let Err(e) = req.await {
            error!(
                menu = "private",
                lang = %lang.unwrap_or_else(|| "en".into()),
                error = %e,
                "failed to set bot command menu"
            );
        }
    }
    // Admin-scope menus resolve the admin peer; retry once the admin is first seen if startup resolution fails.
    let admin_menu_ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
        apply_admin_scope_menu(&bot, cfg.admin_user_id, &all_cmds).await,
    ));
    for (scope_desc, scope) in [
        ("groups", BotCommandScope::AllGroupChats),
        ("default", BotCommandScope::Default),
    ] {
        for lang in menu_language_codes().map(Some).chain([None]) {
            let mut req = bot.delete_bot_commands().scope(scope.clone());
            if let Some(code) = lang {
                req = req.language_code(code);
            }
            if let Err(e) = req.await {
                error!(
                    menu = scope_desc,
                    lang = lang.unwrap_or("en"),
                    error = %e,
                    "failed to clear bot command menu"
                );
            }
        }
    }

    let mut sched = JobScheduler::new().await?;
    scheduler::register_fetch_job(&sched, state.clone(), bot.clone(), probe_bot.clone()).await?;
    scheduler::register_heal_job(&sched, state.clone(), probe_bot.clone()).await?;
    register_cleanup_job(&sched, state.clone()).await?;
    scheduler::register_outbox_retry_job(&sched, state.clone(), bot.clone(), probe_bot.clone())
        .await?;
    register_pending_ops_sweep_job(&sched, state.clone(), bot.clone()).await?;
    sched.start().await?;
    info!("scheduler started");

    let msg_bot = bot.clone();
    let msg_state = state.clone();
    let msg_admin_cmds = all_cmds.clone();
    let msg_admin_id = cfg.admin_user_id;
    let msg_admin_menu_ready = admin_menu_ready.clone();
    client.on_message(vaegram::filters::all(), move |msg| {
        let bot = msg_bot.clone();
        let state = msg_state.clone();
        let admin_cmds = msg_admin_cmds.clone();
        let admin_menu_ready = msg_admin_menu_ready.clone();
        async move {
            let from_admin = msg.from_user.as_ref().is_some_and(|u| u.id == msg_admin_id);
            let result = handle_message(bot.clone(), msg, state).await;
            if from_admin
                && !admin_menu_ready.load(std::sync::atomic::Ordering::Acquire)
                && apply_admin_scope_menu(&bot, msg_admin_id, &admin_cmds).await
            {
                admin_menu_ready.store(true, std::sync::atomic::Ordering::Release);
            }
            result
        }
    });

    let cb_bot = bot.clone();
    let cb_state = state.clone();
    client.on_callback_query(vaegram::filters::all(), move |query| {
        let bot = cb_bot.clone();
        let state = cb_state.clone();
        async move { handle_callback_query(bot, query, state).await }
    });

    let mcm_state = state.clone();
    client.on_my_chat_member(vaegram::filters::all(), move |update| {
        let state = mcm_state.clone();
        async move { handle_my_chat_member_update(update, state).await }
    });

    client.on_error(|err| async move {
        error!(
            kind = ?err.kind,
            chat_id = ?err.chat_id,
            message_id = ?err.message_id,
            user_id = ?err.user_id,
            error = %err.error,
            "telegram handler failed"
        );
    });

    client.on_event(|event| match event {
        vaegram::enums::ClientEvent::UpdatesDropped {
            count,
            unrecoverable,
            ..
        } => {
            warn!(count, unrecoverable, "vaegram dropped queued updates");
        }
        vaegram::enums::ClientEvent::StorageFailed { error, .. } => {
            let error = error.to_string();
            warn!(%error, "vaegram session storage failed");
        }
        vaegram::enums::ClientEvent::ConnectFailed { dc, error, .. } => {
            warn!(dc, error = %error, "telegram transfer connection failed");
        }
        other => tracing::debug!(?other, "vaegram client event"),
    });

    let run = client.run();
    tokio::pin!(run);
    let mut run_failure: Option<vaegram::Error> = None;
    tokio::select! {
        result = &mut run => {
            if let Err(e) = result {
                error!(error = %e, "dispatcher stopped unexpectedly");
                run_failure = Some(e);
            }
        }
        signal = wait_for_shutdown_signal() => {
            info!(signal, "shutdown signal received, stopping dispatcher");
            client.stop();
            if let Err(e) = (&mut run).await {
                debug!(error = %e, "dispatcher ended after stop");
            }
        }
    }

    info!("shutting down scheduler");
    if let Err(e) = sched.shutdown().await {
        tracing::warn!(error = %e, "scheduler shutdown returned an error");
    }
    client.close().await;

    if let Some(e) = run_failure {
        anyhow::bail!("telegram dispatcher stopped: {}", e);
    }
    Ok(())
}

fn parse_bot_proxy(raw: Option<&str>) -> anyhow::Result<Option<vaegram::connection::Proxy>> {
    let Some(raw) = raw else { return Ok(None) };
    let proxy: vaegram::connection::Proxy = raw.trim().parse().map_err(|e| {
        anyhow::anyhow!(
            "invalid BOT_PROXY (expected http://, socks5://, socks5h://, or an MTProxy link): {e}"
        )
    })?;
    Ok(Some(proxy))
}

fn session_location(
    cfg: &Config,
) -> anyhow::Result<(std::path::PathBuf, String, std::path::PathBuf)> {
    let session = &cfg.session_path;
    let workdir = session
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let name = session
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("TG_SESSION_PATH must name a session file"))?;
    let file = workdir.join(format!("{name}.session"));
    Ok((workdir.to_path_buf(), name.to_string(), file))
}

fn client_builder(cfg: &Config) -> anyhow::Result<vaegram::ClientBuilder> {
    let (workdir, name, _) = session_location(cfg)?;
    let mut builder = vaegram::Client::builder(name, cfg.tg_api_id, cfg.tg_api_hash.clone())
        .bot_token(cfg.token.clone())
        .workdir(workdir)
        .request_timeout(std::time::Duration::from_secs(600))
        .flood_sleep_threshold(std::time::Duration::ZERO)
        .max_flood_sleeps(0)
        .ordered(true);
    if let Some(proxy) = parse_bot_proxy(cfg.bot_proxy.as_deref())? {
        builder = builder.proxy(proxy);
    }
    Ok(builder)
}

async fn get_me_probe(bot: &Client) -> vaegram::Result<vaegram::types::User> {
    match tokio::time::timeout(std::time::Duration::from_secs(15), bot.get_me()).await {
        Ok(result) => result,
        Err(_) => Err(vaegram::Error::Timeout),
    }
}

async fn establish_bot(cfg: &Config) -> anyhow::Result<(Client, String)> {
    let client = connect_bot(cfg).await?;
    match wait_for_bot_api(&client).await {
        Ok(username) => Ok((client, username)),
        Err(e) if e.downcast_ref::<SessionRejected>().is_some() => {
            warn!(
                error = %e,
                "stored Telegram session was rejected; re-logging in once with BOT_TOKEN"
            );
            client.close().await;
            let (_, _, path) = session_location(cfg)?;
            if discard_session_file(&path)? {
                warn!(session = %path.display(), "removed rejected Telegram session file");
            }
            let client = connect_bot(cfg).await?;
            let username = wait_for_bot_api(&client).await?;
            Ok((client, username))
        }
        Err(e) => Err(e),
    }
}

fn discard_session_file(path: &std::path::Path) -> anyhow::Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => anyhow::bail!(
            "failed to remove rejected Telegram session file {}: {}",
            path.display(),
            e
        ),
    }
}

async fn connect_bot(cfg: &Config) -> anyhow::Result<Client> {
    let mut attempt = 0u32;
    loop {
        attempt = attempt.saturating_add(1);
        match client_builder(cfg)?.start().await {
            Ok(client) => return Ok(client),
            Err(e) if is_fatal_bot_auth_error(&e) => {
                anyhow::bail!("Telegram rejected the bot credentials: {}", e);
            }
            Err(e) => {
                let delay = startup_retry_delay(attempt);
                if attempt <= 3 || attempt.is_multiple_of(10) {
                    warn!(
                        attempt = attempt,
                        delay_secs = delay.as_secs(),
                        error = %e,
                        "telegram connect failed, retrying"
                    );
                } else {
                    debug!(attempt = attempt, error = %e, "telegram connect failed, retrying");
                }
                tokio::time::sleep(delay).await;
            }
        }
    }
}

fn is_fatal_bot_auth_error(e: &vaegram::Error) -> bool {
    match e {
        vaegram::Error::InvalidSession(_) => true,
        vaegram::Error::InvalidArgument(what) => what.contains("token") || what.contains("api_id"),
        vaegram::Error::Rpc(rpc) => {
            rpc.code == 401
                || (rpc.code == 400
                    && (rpc.name.contains("API_ID")
                        || rpc.name.contains("TOKEN")
                        || rpc.name.contains("API_HASH")))
        }
        _ => false,
    }
}

async fn wait_for_shutdown_signal() -> &'static str {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => tokio::select! {
                _ = tokio::signal::ctrl_c() => "SIGINT",
                _ = sigterm.recv() => "SIGTERM",
            },
            Err(e) => {
                tracing::warn!(error = %e, "failed to install SIGTERM handler, only Ctrl-C will stop the bot");
                let _ = tokio::signal::ctrl_c().await;
                "SIGINT"
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        "SIGINT"
    }
}

async fn handle_message(bot: Client, msg: Message, state: AppState) -> ResponseResult<()> {
    if let Some(vaegram::types::ServiceAction::MigrateToChatId(new_chat_id)) = msg.service.as_ref()
    {
        let old_id = msg.chat.id.to_string();
        let new_id = new_chat_id.to_string();
        match db::migrate_chat_id(&state.db, &old_id, &new_id).await {
            Ok(()) => {
                info!(old_chat_id = %old_id, new_chat_id = %new_id, "chat id migrated after group upgrade")
            }
            Err(e) => {
                error!(old_chat_id = %old_id, new_chat_id = %new_id, error = format!("{:#}", e), "chat id migration failed")
            }
        }
        return Ok(());
    }

    let text = msg.text();

    let chat_id = msg.chat.id;
    let user_id = msg.from_user.as_ref().map(|u| u.id).unwrap_or(0);
    let is_command = text.starts_with('/');
    let is_channel_forward = matches!(
        msg.forward_origin.as_deref(),
        Some(vaegram::types::MessageOrigin::Channel { .. })
    );
    let pending = {
        let mut pending_ops = state.pending_ops.lock().await;
        let key = (chat_id, user_id);
        let keep_for_media = pending_ops.get(&key).is_some_and(|op| {
            state.config.is_allowed(user_id)
                && !op.is_expired()
                && (msg.media.is_some() || msg.service.is_some())
                && !is_command
                && !is_channel_forward
        });
        if keep_for_media {
            None
        } else {
            pending_ops.remove(&key)
        }
    };
    if let Some(op) = pending {
        let lang = commands::user_lang(&state, user_id, Some(&msg)).await;
        if !state.config.is_allowed(user_id) {
            crate::commands::retire_prompt(
                &bot,
                msg.chat.id,
                op.prompt_msg_id(),
                i18n::t(lang, "cancelled"),
            )
            .await;
            return Ok(());
        }
        let expired = op.is_expired();
        if expired {
            let prompt_msg_id = op.prompt_msg_id();
            crate::commands::retire_prompt(
                &bot,
                msg.chat.id,
                prompt_msg_id,
                i18n::t(lang, "timeout_cancelled"),
            )
            .await;
        } else if is_command || is_channel_forward {
            let prompt_msg_id = op.prompt_msg_id();
            crate::commands::retire_prompt(
                &bot,
                msg.chat.id,
                prompt_msg_id,
                i18n::t(lang, "cancelled"),
            )
            .await;
        } else {
            return commands::handle_pending_op(&bot, &msg, &state, op, text).await;
        }
    }

    if should_implicit_find(
        state.config.is_allowed(user_id),
        crate::ui::is_private_chat(&msg.chat),
        is_channel_forward,
    ) {
        let lang = commands::user_lang(&state, user_id, Some(&msg)).await;
        return commands::handle_find(&bot, &msg, &state, "", lang).await;
    }

    match Command::parse(text, &state.bot_username) {
        Ok(cmd) => commands::handle_command(bot, msg, cmd, state).await,
        Err(_) => Ok(()),
    }
}

// An allowed private chat forwarding a channel post always means "find the source", even if the
// forwarded text happens to look like a bot command.
fn should_implicit_find(allowed: bool, private_chat: bool, channel_forward: bool) -> bool {
    allowed && private_chat && channel_forward
}

async fn handle_callback_query(
    bot: Client,
    q: CallbackQuery,
    state: AppState,
) -> ResponseResult<()> {
    callbacks::handle_callback(bot, q, state).await
}

async fn handle_my_chat_member_update(
    mcm: ChatMemberUpdated,
    state: AppState,
) -> ResponseResult<()> {
    callbacks::handle_my_chat_member(mcm, state).await
}

const STARTUP_RETRY_MAX_SECS: u64 = 30;

#[derive(Debug)]
struct SessionRejected(String);

impl std::fmt::Display for SessionRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Telegram rejected the bot session (unauthorized): {}",
            self.0
        )
    }
}

impl std::error::Error for SessionRejected {}

fn startup_retry_delay(attempt: u32) -> std::time::Duration {
    std::time::Duration::from_secs((2 * attempt as u64).min(STARTUP_RETRY_MAX_SECS))
}

async fn wait_for_bot_api(bot: &Client) -> anyhow::Result<String> {
    let mut attempt = 0u32;
    loop {
        attempt = attempt.saturating_add(1);
        match get_me_probe(bot).await {
            Ok(me) => {
                let username = me.username.clone().unwrap_or_default();
                info!(username = %username, "bot api ready");
                return Ok(username);
            }
            Err(e) if e.is_unauthorized() => {
                return Err(anyhow::Error::new(SessionRejected(e.to_string())));
            }
            Err(e) => {
                let delay = startup_retry_delay(attempt);
                if attempt <= 3 || attempt.is_multiple_of(10) {
                    warn!(
                        attempt = attempt,
                        delay_secs = delay.as_secs(),
                        error = %e,
                        "bot api not ready, retrying"
                    );
                } else {
                    debug!(attempt = attempt, error = %e, "bot api not ready, retrying");
                }
                tokio::time::sleep(delay).await;
            }
        }
    }
}

const CLEANUP_INTERVAL_MINUTES: u64 = 60;

async fn register_cleanup_job(sched: &JobScheduler, state: AppState) -> anyhow::Result<()> {
    let interval = CLEANUP_INTERVAL_MINUTES;
    let (expr, gate_secs) = ("0 * * * * *".to_string(), Some(interval.saturating_mul(60)));
    let last_run = std::sync::Arc::new(std::sync::Mutex::new(Some(std::time::Instant::now())));

    sched
        .add(Job::new_async(expr.as_str(), move |_uuid, _l| {
            let state = state.clone();
            let last_run = last_run.clone();
            Box::pin(async move {
                if let Some(gate_secs) = gate_secs {
                    let now = std::time::Instant::now();
                    let mut last = match last_run.lock() {
                        Ok(guard) => guard,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    if last.is_some_and(|prev| now.duration_since(prev).as_secs() < gate_secs) {
                        return;
                    }
                    *last = Some(now);
                    drop(last);
                }
                if state
                    .cleanup_active
                    .compare_exchange(
                        false,
                        true,
                        std::sync::atomic::Ordering::Acquire,
                        std::sync::atomic::Ordering::Acquire,
                    )
                    .is_err()
                {
                    return;
                }
                let _guard = crate::state::ActiveFlagGuard(state.cleanup_active.clone());
                let cfg = (*state.config).clone();
                cleanup::run_all_cleanup(&cfg, &state.db).await;
                state.media_budget.invalidate();
            })
        })?)
        .await?;

    info!(interval_min = interval, "cleanup job registered");
    Ok(())
}

async fn register_pending_ops_sweep_job(
    sched: &JobScheduler,
    state: AppState,
    bot: Client,
) -> anyhow::Result<()> {
    let expr = scheduler::EVERY_5_MINUTES_CRON;
    sched
        .add(Job::new_async(expr, move |_uuid, _l| {
            let state = state.clone();
            let bot = bot.clone();
            Box::pin(async move {
                let mut ops = state.pending_ops.lock().await;
                let expired: Vec<((i64, i64), crate::state::PendingOp)> = ops
                    .iter()
                    .filter(|(_, op)| op.is_expired())
                    .map(|(k, op)| (*k, op.clone()))
                    .collect();
                for (key, _) in &expired {
                    ops.remove(key);
                }
                drop(ops);
                for ((chat_id, _user_id), op) in expired {
                    let lang = op.lang();
                    crate::commands::retire_prompt(
                        &bot,
                        chat_id,
                        op.prompt_msg_id(),
                        i18n::t(lang, "timeout_cancelled"),
                    )
                    .await;
                }
            })
        })?)
        .await?;

    info!("pending-ops sweep job registered");
    Ok(())
}

async fn apply_admin_scope_menu(bot: &Client, admin_id: i64, cmds: &[BotCommand]) -> bool {
    let scope = BotCommandScope::Chat(admin_id.into());
    let mut ok = true;
    for (lang, list) in menu_variants(cmds) {
        let mut req = bot.set_bot_commands(list).scope(scope.clone());
        if let Some(l) = &lang {
            req = req.language_code(l.clone());
        }
        if let Err(e) = req.await {
            ok = false;
            error!(
                menu = "admin",
                lang = %lang.unwrap_or_else(|| "en".into()),
                error = %e,
                "failed to set bot command menu"
            );
        }
    }
    ok
}

fn is_hidden_from_menu(cmd: &str) -> bool {
    matches!(cmd.trim_start_matches('/'), "start")
}

fn is_admin_only_command(cmd: &str) -> bool {
    matches!(cmd.trim_start_matches('/'), "cookies" | "loget")
}

fn menu_language_codes() -> impl Iterator<Item = &'static str> {
    Lang::ALL
        .into_iter()
        .filter(|lang| *lang != Lang::En)
        .map(Lang::db_value)
}

type MenuVariant = (Option<String>, Vec<BotCommand>);

fn menu_variants(cmds: &[BotCommand]) -> Vec<MenuVariant> {
    let mut out = Vec::with_capacity(Lang::ALL.len());
    out.push((None, cmds.to_vec()));
    for lang in Lang::ALL {
        if lang == Lang::En {
            continue;
        }
        let localized = cmds
            .iter()
            .map(|c| {
                let desc = commands::menu_desc(lang, &c.command).unwrap_or(c.description.as_str());
                BotCommand::new(c.command.clone(), desc.to_string())
            })
            .collect();
        out.push((Some(lang.db_value().to_string()), localized));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_variants_cover_en_fallback_and_every_translation() {
        let base = vec![
            BotCommand::new("set", "Subscriptions"),
            BotCommand::new("find", "Find message source"),
        ];
        let variants = menu_variants(&base);
        assert_eq!(variants.len(), Lang::ALL.len());

        let (lang, en) = &variants[0];
        assert!(lang.is_none());
        assert_eq!(en[0].description, "Subscriptions");

        for option in Lang::ALL {
            if option == Lang::En {
                continue;
            }
            let (code, localized) = variants
                .iter()
                .find(|(code, _)| code.as_deref() == Some(option.db_value()))
                .unwrap_or_else(|| panic!("missing menu for {option:?}"));
            assert_eq!(code.as_deref(), Some(option.db_value()));
            assert_eq!(localized.len(), base.len());
            for (source, translated) in base.iter().zip(localized) {
                assert_eq!(
                    translated.description,
                    commands::menu_desc(option, &source.command).expect("menu description"),
                    "wrong {option:?} description for {}",
                    source.command
                );
                assert_eq!(translated.command, source.command);
            }
        }

        let (_, zh) = variants
            .iter()
            .find(|(code, _)| code.as_deref() == Some("zh"))
            .expect("zh menu");
        assert_eq!(zh[0].description, "订阅管理");
        assert_eq!(zh[1].description, "查询消息源");
    }

    #[test]
    fn menu_filtering_hides_start_and_admin_commands() {
        assert!(is_hidden_from_menu("/start"));
        assert!(is_hidden_from_menu("start"));
        assert!(!is_hidden_from_menu("/set"));

        assert!(is_admin_only_command("/cookies"));
        assert!(is_admin_only_command("/loget"));
        assert!(is_admin_only_command("cookies"));
        assert!(is_admin_only_command("loget"));
        assert!(!is_admin_only_command("/find"));
        assert!(!is_admin_only_command("/about"));

        let names: Vec<String> = Command::bot_commands()
            .into_iter()
            .map(|c| c.command)
            .collect();
        assert!(names.contains(&"cookies".to_string()));
        assert!(names.contains(&"loget".to_string()));
        assert!(names.contains(&"start".to_string()));

        let all_cmds: Vec<_> = Command::bot_commands()
            .into_iter()
            .filter(|c| !is_hidden_from_menu(&c.command))
            .collect();
        let user_cmds: Vec<_> = all_cmds
            .iter()
            .filter(|c| !is_admin_only_command(&c.command))
            .cloned()
            .collect();
        assert!(!user_cmds.iter().any(|c| c.command == "cookies"));
        assert!(!user_cmds.iter().any(|c| c.command == "loget"));
        assert!(!user_cmds.iter().any(|c| c.command == "start"));
        assert!(all_cmds.iter().any(|c| c.command == "cookies"));
        assert!(all_cmds.iter().any(|c| c.command == "loget"));
        assert_eq!(all_cmds.last().map(|c| c.command.as_str()), Some("about"));
    }

    #[test]
    fn rustls_provider_install_allows_reqwest_client_build() {
        install_ring_crypto_provider();
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("reqwest client builds with the installed provider");
    }

    #[test]
    fn startup_retry_delay_backs_off_and_caps() {
        assert_eq!(startup_retry_delay(1).as_secs(), 2);
        assert_eq!(startup_retry_delay(5).as_secs(), 10);
        assert_eq!(startup_retry_delay(15).as_secs(), 30);
        assert_eq!(startup_retry_delay(u32::MAX).as_secs(), 30);
    }

    #[test]
    fn bot_proxy_accepts_supported_schemes() {
        for proxy in [
            "http://127.0.0.1:8080",
            "socks5://127.0.0.1:1080",
            "socks5h://127.0.0.1:1080",
        ] {
            let parsed = parse_bot_proxy(Some(proxy));
            assert!(parsed.is_ok(), "BOT_PROXY {proxy} should be accepted");
        }
        assert!(parse_bot_proxy(None).unwrap().is_none());
        assert!(parse_bot_proxy(Some("ftp://127.0.0.1:21")).is_err());
    }

    #[test]
    fn discard_session_file_removes_existing_and_ignores_missing() {
        let path =
            std::env::temp_dir().join(format!("tgsrssr_discard_{}.session", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"secret").unwrap();
        assert!(discard_session_file(&path).unwrap());
        assert!(!path.exists());
        assert!(!discard_session_file(&path).unwrap());
    }

    #[test]
    fn implicit_find_requires_allowed_private_channel_forward() {
        assert!(should_implicit_find(true, true, true));
        assert!(!should_implicit_find(false, true, true));
        assert!(!should_implicit_find(true, false, true));
        assert!(!should_implicit_find(true, true, false));
    }
}
