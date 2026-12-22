//! Command handlers, parsing and permission/ownership checks.
mod fetch;

use crate::errors::ResponseResult;
use vaegram::enums::ParseMode;
use vaegram::types::{BotCommand, Message, MessageOrigin};
use vaegram::Client;

use crate::db;
use crate::fetcher;
use crate::i18n::{self, Lang};
use crate::push::{self, ContentMode};
use crate::state::AppState;
use crate::try_or_reply;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Start,
    Set,
    List,
    Sub,
    Test,
    Find,
    Cookies,
    Loget,
    About,
}

const COMMAND_SPECS: &[(&str, Command, &str)] = &[
    ("start", Command::Start, "Help"),
    ("set", Command::Set, "Subscriptions"),
    ("list", Command::List, "Subscription list"),
    ("sub", Command::Sub, "Add subscription"),
    ("test", Command::Test, "Test push"),
    ("find", Command::Find, "Find message source"),
    ("cookies", Command::Cookies, "Platform login"),
    ("loget", Command::Loget, "Get logs"),
    ("about", Command::About, "About"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandParseError {
    UnknownCommand,
    WrongBotName,
}

impl Command {
    pub fn parse(text: &str, bot_username: &str) -> Result<Self, CommandParseError> {
        let first = text.split(' ').next().unwrap_or_default();
        let mut split = first.split('@');
        let command = split.next().unwrap_or_default();
        match split.next() {
            Some(bot) if bot.eq_ignore_ascii_case(bot_username) => {}
            Some(_) => return Err(CommandParseError::WrongBotName),
            None => {}
        }
        COMMAND_SPECS
            .iter()
            .find(|(name, _, _)| {
                command.len() == name.len() + 1 && command.strip_prefix('/') == Some(*name)
            })
            .map(|(_, command, _)| *command)
            .ok_or(CommandParseError::UnknownCommand)
    }

    pub fn bot_commands() -> Vec<BotCommand> {
        COMMAND_SPECS
            .iter()
            .map(|(cmd, _, desc)| BotCommand::new(*cmd, *desc))
            .collect()
    }
}

pub fn menu_desc(lang: Lang, cmd: &str) -> Option<&'static str> {
    if lang == Lang::En {
        return None;
    }
    Some(match cmd.trim_start_matches('/') {
        "start" => i18n::t(lang, "cmd_menu.start"),
        "set" => i18n::t(lang, "cmd_menu.set"),
        "list" => i18n::t(lang, "cmd_menu.list"),
        "sub" => i18n::t(lang, "cmd_menu.sub"),
        "test" => i18n::t(lang, "cmd_menu.test"),
        "find" => i18n::t(lang, "cmd_menu.find"),
        "cookies" => i18n::t(lang, "cmd_menu.cookies"),
        "loget" => i18n::t(lang, "cmd_menu.loget"),
        "about" => i18n::t(lang, "cmd_menu.about"),
        _ => return None,
    })
}

fn cmd_args(msg: &Message) -> String {
    let text = msg.text();
    match text.find(char::is_whitespace) {
        Some(idx) => text[idx..].trim().to_string(),
        None => String::new(),
    }
}

pub use crate::push::no_preview;

pub async fn handle_command(
    bot: Client,
    msg: Message,
    cmd: Command,
    state: AppState,
) -> ResponseResult<()> {
    let user_id = msg.from_user.as_ref().map(|u| u.id).unwrap_or(0);

    if !state.config.is_allowed(user_id) {
        return Ok(());
    }

    if !crate::ui::is_private_chat(&msg.chat) {
        return Ok(());
    }

    let args = cmd_args(&msg);
    let lang = user_lang(&state, user_id, Some(&msg)).await;

    if matches!(cmd, Command::Cookies | Command::Loget) && !state.config.is_admin(user_id) {
        return Ok(());
    }

    if matches!(cmd, Command::Sub | Command::Test)
        && !crate::limits::allow_command(
            state.config.is_admin(user_id),
            &state.command_rate_limiter,
            user_id,
        )
    {
        bot.send_message(
            msg.chat.id,
            i18n::fill(
                i18n::t(lang, "cmd_rate_limited"),
                &[&crate::limits::COMMANDS_PER_MINUTE.to_string()],
            ),
        )
        .await?;
        return Ok(());
    }

    match cmd {
        Command::Start => handle_start(&bot, &msg, &state, user_id).await?,
        Command::Set => handle_set(&bot, &msg, &state, &args, user_id, lang).await?,
        Command::List => handle_list(&bot, &msg, &state, &args, lang).await?,
        Command::Sub => handle_sub(&bot, &msg, &state, &args, lang).await?,
        Command::Test => handle_test(&bot, &msg, &state, &args, lang).await?,
        Command::Find => handle_find(&bot, &msg, &state, &args, lang).await?,
        Command::Cookies => handle_cookies(&bot, &msg, &state, lang).await?,
        Command::Loget => handle_loget(&bot, &msg, &state, &args, lang).await?,
        Command::About => send_about(&bot, msg.chat.id, lang).await?,
    }
    Ok(())
}

pub async fn user_lang(state: &AppState, user_id: i64, msg: Option<&Message>) -> Lang {
    let code = msg
        .and_then(|m| m.from_user.as_ref())
        .and_then(|u| u.language_code.as_deref());
    crate::langpref::resolve_lang(state, user_id, code).await
}

pub const VERSION: &str = env!("APP_VERSION");

pub const REPO_URL: &str = "https://github.com/fynhq/tgsrssr";

fn about_text(lang: Lang) -> String {
    let version_link = format!(r#"<a href="{REPO_URL}">v{VERSION}</a>"#);
    i18n::t(lang, "start_text").replace("{}", &version_link)
}

async fn send_about(bot: &Client, chat_id: i64, lang: Lang) -> ResponseResult<()> {
    bot.send_message(chat_id, about_text(lang))
        .parse_mode(ParseMode::Html)
        .link_preview_options(no_preview())
        .await?;
    Ok(())
}

async fn handle_start(
    bot: &Client,
    msg: &Message,
    state: &AppState,
    user_id: i64,
) -> ResponseResult<()> {
    let code = msg
        .from_user
        .as_ref()
        .and_then(|u| u.language_code.as_deref());
    let detected = Lang::from_language_code(code);
    let key = Lang::setting_key(user_id);
    let lang = match db::get_setting(&state.db, &key).await {
        Ok(Some(v)) => Lang::from_db_value(&v),
        Ok(None) => {
            let _ = db::set_setting(&state.db, &key, detected.db_value()).await;
            detected
        }
        Err(e) => {
            tracing::warn!(user_id = user_id, error = %e, "language preference read failed, using detected value without persisting");
            detected
        }
    };
    send_about(bot, msg.chat.id, lang).await
}

async fn handle_set(
    bot: &Client,
    msg: &Message,
    state: &AppState,
    args: &str,
    user_id: i64,
    lang: Lang,
) -> ResponseResult<()> {
    let args = args.trim();
    if args.is_empty() {
        crate::ui::render_channel_list(
            bot,
            crate::ui::PageTarget::Send(msg.chat.id),
            state,
            user_id,
            0,
            lang,
        )
        .await?;
    } else {
        let chat_id = try_or_reply!(
            bot,
            msg.chat.id,
            lang,
            resolve_chat_id(state, args, user_id, lang).await
        );
        crate::ui::render_channel_page(
            bot,
            crate::ui::PageTarget::Send(msg.chat.id),
            &chat_id,
            state,
            0,
            0,
            lang,
        )
        .await?;
    }
    Ok(())
}

async fn send_chunks(bot: &Client, chat_id: i64, chunks: &[String]) -> ResponseResult<()> {
    let mut first_msg: Option<i32> = None;
    for (i, chunk) in chunks.iter().enumerate() {
        match crate::push::send_chunk_with_retry(bot, chat_id, chunk, false, first_msg).await {
            Ok(m) => {
                if first_msg.is_none() {
                    first_msg = Some(m.id);
                }
            }
            Err(e) => {
                tracing::warn!(
                    chat_id = chat_id,
                    failed_chunk = i,
                    total_chunks = chunks.len(),
                    error = %format!("{:#}", e),
                    "chunked reply failed; remaining chunks skipped"
                );
                break;
            }
        }
    }
    Ok(())
}

async fn handle_list(
    bot: &Client,
    msg: &Message,
    state: &AppState,
    args: &str,
    lang: Lang,
) -> ResponseResult<()> {
    let target = match resolve_target_input(args) {
        Some(t) => t,
        None => {
            bot.send_message(msg.chat.id, i18n::t(lang, "list_usage"))
                .parse_mode(ParseMode::Html)
                .await?;
            return Ok(());
        }
    };
    let user_id = msg.from_user.as_ref().map(|u| u.id).unwrap_or(0);
    let chat_id = try_or_reply!(
        bot,
        msg.chat.id,
        lang,
        resolve_chat_id(state, &target, user_id, lang).await
    );
    let subs = try_or_reply!(
        bot,
        msg.chat.id,
        lang,
        db::get_subscriptions(&state.db, &chat_id).await
    );

    let chat = try_or_reply!(
        bot,
        msg.chat.id,
        lang,
        db::get_chat(&state.db, &chat_id).await
    );
    let title =
        crate::ui::chat_display_title(chat.as_ref().and_then(|c| c.title.as_deref()), &chat_id);

    if subs.is_empty() {
        let title_html = push::format_chat_title_html(&title, &chat_id);
        let chat_html = push::format_chat_id_html(&chat_id);
        let text = i18n::fill(i18n::t(lang, "list_empty"), &[&title_html, &chat_html]);
        bot.send_message(msg.chat.id, text)
            .parse_mode(ParseMode::Html)
            .await?;
        return Ok(());
    }

    let header = push::channel_header_text(lang, "list_header", &title, &chat_id, &subs);
    let paused_suffix = i18n::t(lang, "list_paused_suffix");
    let lines: Vec<String> = subs
        .iter()
        .enumerate()
        .map(|(i, sub)| {
            let name = sub.feed_title.as_deref().unwrap_or(&sub.feed_url);
            let status = if sub.active == 0 { paused_suffix } else { "" };
            format!(
                "{}. <a href=\"{}\">{}</a>{}\n",
                i + 1,
                push::escape_attr(&sub.feed_url),
                push::escape_html(name),
                status
            )
        })
        .collect();

    let mut text = header;
    for line in lines {
        text.push_str(&line);
    }
    let chunks = crate::htmltext::split_html(&text, push::CHUNK_LIMIT);
    let chunks = if chunks.is_empty() {
        vec![text]
    } else {
        chunks
    };

    send_chunks(bot, msg.chat.id, &chunks).await?;
    Ok(())
}

async fn handle_sub(
    bot: &Client,
    msg: &Message,
    state: &AppState,
    args: &str,
    lang: Lang,
) -> ResponseResult<()> {
    let parts: Vec<&str> = args.split_whitespace().collect();

    let (channel_input, urls): (String, &[&str]) =
        if !parts.is_empty() && looks_like_chat_ref(parts[0]) {
            (parts[0].to_string(), &parts[1..])
        } else {
            bot.send_message(msg.chat.id, i18n::t(lang, "sub_usage"))
                .parse_mode(ParseMode::Html)
                .await?;
            return Ok(());
        };

    let user_id = msg.from_user.as_ref().map(|u| u.id).unwrap_or(0);
    let allow_trusted_private = state.config.trusted_private_allowed(user_id);
    let chat_id = try_or_reply!(
        bot,
        msg.chat.id,
        lang,
        resolve_chat_id(state, &channel_input, user_id, lang).await
    );
    try_or_reply!(
        bot,
        msg.chat.id,
        lang,
        db::ensure_chat_config(&state.db, &chat_id).await
    );

    let mut normalized: Vec<String> = Vec::new();
    let mut scheme_rejected = false;
    for url_raw in urls {
        let url_raw = url_raw.trim();
        if url_raw.is_empty() {
            continue;
        }
        let lower = url_raw.to_ascii_lowercase();
        if !lower.starts_with("http://") && !lower.starts_with("https://") {
            scheme_rejected = true;
            continue;
        }
        let normalized_url = fetcher::normalize_feed_url(url_raw);
        if !normalized.iter().any(|u| u == &normalized_url) {
            normalized.push(normalized_url);
        }
    }
    if normalized.is_empty() {
        if scheme_rejected {
            bot.send_message(msg.chat.id, i18n::t(lang, "test_bad_url"))
                .await?;
        } else {
            bot.send_message(msg.chat.id, i18n::t(lang, "sub_no_valid"))
                .await?;
        }
        return Ok(());
    }
    if normalized.len() > crate::limits::MAX_URLS_PER_SUB {
        bot.send_message(
            msg.chat.id,
            i18n::fill(
                i18n::t(lang, "sub_too_many_urls"),
                &[&crate::limits::MAX_URLS_PER_SUB.to_string()],
            ),
        )
        .parse_mode(ParseMode::Html)
        .await?;
        return Ok(());
    }

    let admission = state.user_sub_lock(user_id).await;
    let _admission_guard = admission.lock().await;

    let existing_urls = try_or_reply!(
        bot,
        msg.chat.id,
        lang,
        db::subscription_urls_for_chat(&state.db, &chat_id).await
    );
    let new_urls: Vec<&String> = normalized
        .iter()
        .filter(|u| !existing_urls.iter().any(|e| e == *u))
        .collect();
    let chat_count = try_or_reply!(
        bot,
        msg.chat.id,
        lang,
        db::count_subscriptions_for_chat(&state.db, &chat_id).await
    );
    let chat_cap = state.config.max_subscriptions_per_chat;
    if !new_urls.is_empty()
        && !crate::limits::within_cap(chat_cap, chat_count, new_urls.len() as i64)
    {
        bot.send_message(
            msg.chat.id,
            i18n::fill(
                i18n::t(lang, "sub_limit_chat"),
                &[&chat_count.to_string(), &chat_cap.to_string()],
            ),
        )
        .parse_mode(ParseMode::Html)
        .await?;
        return Ok(());
    }
    if !state.config.is_admin(user_id) {
        let owned_urls = try_or_reply!(
            bot,
            msg.chat.id,
            lang,
            db::subscription_urls_for_user_owner(&state.db, user_id).await
        );
        let user_cap = state.config.max_subscriptions_per_user;
        if !new_urls.is_empty()
            && !crate::limits::within_cap(user_cap, owned_urls.len() as i64, new_urls.len() as i64)
        {
            bot.send_message(
                msg.chat.id,
                i18n::fill(
                    i18n::t(lang, "sub_limit_user"),
                    &[&owned_urls.len().to_string(), &user_cap.to_string()],
                ),
            )
            .parse_mode(ParseMode::Html)
            .await?;
            return Ok(());
        }
        let platform_cap = state.config.max_platform_subscriptions_per_user;
        if platform_cap > 0 {
            let current_platform = owned_urls
                .iter()
                .filter(|u| crate::platforms::platform_for_url(u).is_some())
                .count() as i64;
            let new_platform = new_urls
                .iter()
                .filter(|u| crate::platforms::platform_for_url(u).is_some())
                .count() as i64;
            if !new_urls.is_empty()
                && !crate::limits::within_cap(platform_cap, current_platform, new_platform)
            {
                bot.send_message(
                    msg.chat.id,
                    i18n::fill(
                        i18n::t(lang, "sub_limit_platform"),
                        &[&current_platform.to_string(), &platform_cap.to_string()],
                    ),
                )
                .parse_mode(ParseMode::Html)
                .await?;
                return Ok(());
            }
        }
    }

    let mut results: Vec<String> = Vec::new();
    let mut added = 0usize;

    for url_str in &normalized {
        let url_str = url_str.as_str();

        let existing = match db::get_subscription_by_url(&state.db, &chat_id, url_str).await {
            Ok(v) => v,
            Err(e) => {
                results.push(i18n::fill(
                    i18n::t(lang, "sub_check_failed"),
                    &[&push::escape_html(&format!("{:#}", e))],
                ));
                continue;
            }
        };
        if let Some(ref sub) = existing {
            if sub.active == 1 {
                let display_title = sub
                    .feed_title
                    .clone()
                    .unwrap_or_else(|| url_str.to_string());
                let url_attr = push::escape_attr(url_str);
                let title_html = push::escape_html(&display_title);
                results.push(i18n::fill(
                    i18n::t(lang, "sub_already"),
                    &[&url_attr, &title_html],
                ));
                continue;
            }
        }
        let was_inactive = existing.is_some();

        let fr = match fetch::fetch_command_feed(
            state,
            &chat_id,
            url_str,
            lang,
            allow_trusted_private,
            fetcher::Enrichment::None,
        )
        .await
        {
            Ok(fr) => fr,
            Err(e) => {
                results.push(fetch::sub_error_text(lang, e));
                continue;
            }
        };
        let title = fr.feed_title.clone();

        let ids: Vec<String> = fr.entries.iter().map(fetcher::entry_id).collect();
        if let Err(e) =
            db::add_subscription_with_sent(&state.db, &chat_id, url_str, title.as_deref(), &ids)
                .await
        {
            results.push(i18n::fill(
                i18n::t(lang, "sub_add_failed"),
                &[&push::escape_html(&format!("{:#}", e))],
            ));
            continue;
        }

        let display_title = title.unwrap_or_else(|| url_str.to_string());
        added += 1;
        let suffix = if was_inactive {
            i18n::t(lang, "sub_reenabled")
        } else {
            ""
        };
        results.push(format!(
            "• <a href=\"{}\">{}</a>{}",
            push::escape_attr(url_str),
            push::escape_html(&display_title),
            suffix
        ));
    }

    let chat = try_or_reply!(
        bot,
        msg.chat.id,
        lang,
        db::get_chat(&state.db, &chat_id).await
    );
    let title =
        crate::ui::chat_display_title(chat.as_ref().and_then(|c| c.title.as_deref()), &chat_id);

    let title_html = push::escape_html(&title);
    let header = if added > 0 {
        let added_s = added.to_string();
        i18n::fill(i18n::t(lang, "sub_added"), &[&added_s, &title_html])
    } else {
        i18n::fill(i18n::t(lang, "sub_status"), &[&title_html])
    };
    let text = format!("{}\n{}", header, results.join("\n"));
    let text = push::normalize_blockquote_fold(&text);

    let chunks = crate::htmltext::split_html(&text, push::CHUNK_LIMIT);
    let chunks = if chunks.is_empty() {
        vec![text]
    } else {
        chunks
    };
    send_chunks(bot, msg.chat.id, &chunks).await?;
    Ok(())
}

async fn test_report(bot: &Client, chat: i64, progress_id: i32, text: String) {
    match bot.edit_message_text(chat, progress_id, text.clone()).await {
        Ok(_) => {}
        Err(e) => match crate::ui::edit_failure_action(&e) {
            crate::ui::EditFailureAction::AlreadyApplied => {}
            crate::ui::EditFailureAction::Stop => {
                tracing::warn!(
                    chat_id = chat, message_id = progress_id, error = %e,
                    "/test: result edit outcome uncertain or transient; not falling back to a new message"
                );
            }
            crate::ui::EditFailureAction::SendNew => {
                tracing::info!(
                    chat_id = chat, message_id = progress_id, error = %e,
                    "/test: result edit rejected, sending a new message"
                );
                if let Err(e) = bot
                    .send_message(chat, text)
                    .link_preview_options(no_preview())
                    .await
                {
                    tracing::warn!(chat_id = chat, error = %e, "/test: result fallback send failed");
                }
            }
        },
    }
}

async fn handle_test(
    bot: &Client,
    msg: &Message,
    state: &AppState,
    args: &str,
    lang: Lang,
) -> ResponseResult<()> {
    let parts: Vec<&str> = args.split_whitespace().collect();

    let (channel_input, rest): (String, &[&str]) =
        if !parts.is_empty() && looks_like_chat_ref(parts[0]) {
            (parts[0].to_string(), &parts[1..])
        } else {
            bot.send_message(msg.chat.id, i18n::t(lang, "test_usage"))
                .parse_mode(ParseMode::Html)
                .await?;
            return Ok(());
        };

    if rest.is_empty() {
        bot.send_message(msg.chat.id, i18n::t(lang, "test_usage"))
            .parse_mode(ParseMode::Html)
            .await?;
        return Ok(());
    }

    let user_id = msg.from_user.as_ref().map(|u| u.id).unwrap_or(0);
    let allow_trusted_private = state.config.trusted_private_allowed(user_id);
    let chat_id = try_or_reply!(
        bot,
        msg.chat.id,
        lang,
        resolve_chat_id(state, &channel_input, user_id, lang).await
    );

    let raw_feed_url = rest[0].to_string();
    let scheme_lower = raw_feed_url.to_ascii_lowercase();
    if !scheme_lower.starts_with("http://") && !scheme_lower.starts_with("https://") {
        bot.send_message(msg.chat.id, i18n::t(lang, "test_bad_url"))
            .await?;
        return Ok(());
    }
    let feed_url = fetcher::normalize_feed_url(&raw_feed_url);
    if let Err(e) = fetch::validate_command_source(state, &chat_id, &feed_url).await {
        bot.send_message(msg.chat.id, fetch::test_error_text(lang, e))
            .parse_mode(ParseMode::Html)
            .await?;
        return Ok(());
    }
    let entry_index: usize = match rest.get(1) {
        None => 0,
        Some(s) => match s.parse::<usize>() {
            Ok(n) => n,
            Err(_) => {
                bot.send_message(
                    msg.chat.id,
                    i18n::fill(i18n::t(lang, "test_bad_index"), &[&push::escape_html(s)]),
                )
                .parse_mode(ParseMode::Html)
                .await?;
                return Ok(());
            }
        },
    };

    tracing::info!(
        user_id = user_id, channel = %channel_input, feed_url = %feed_url,
        entry_index = entry_index, target_chat = %chat_id,
        "/test: start"
    );
    let test_started = std::time::Instant::now();

    let progress_msg = bot
        .send_message(
            msg.chat.id,
            i18n::fill(i18n::t(lang, "test_fetching"), &[&feed_url]),
        )
        .link_preview_options(no_preview())
        .await?;
    let progress_id = progress_msg.id;

    let fetch_started = std::time::Instant::now();
    let platform = crate::platforms::platform_for_url(&feed_url);
    let supports_target_enrichment = platform.is_some_and(|p| p.enrichment);
    let first_enrichment = if supports_target_enrichment {
        fetcher::Enrichment::None
    } else {
        fetcher::Enrichment::Full
    };
    let mut fr = match fetch::fetch_command_feed_unchecked(
        state,
        &feed_url,
        lang,
        allow_trusted_private,
        first_enrichment,
    )
    .await
    {
        Ok(fr) => fr,
        Err(e) => {
            if let fetch::CommandFetchError::FetchFailed(ref err) = e {
                tracing::warn!(feed_url = %feed_url, error = %err, "/test: fetch failed");
            }
            test_report(
                bot,
                msg.chat.id,
                progress_id,
                fetch::test_error_text(lang, e),
            )
            .await;
            return Ok(());
        }
    };
    let fetch_elapsed_ms = fetch_started.elapsed().as_millis() as u64;

    tracing::info!(
        feed_url = %feed_url, entries = fr.entries.len(),
        feed_title = ?fr.feed_title,
        "/test: fetch ok"
    );
    tracing::info!(
        target: "tgsrssr::test",
        raw_feed_url = %raw_feed_url, feed_url = %feed_url,
        platform = platform.map(|p| p.id).unwrap_or("rss"),
        elapsed_ms = fetch_elapsed_ms,
        entries = fr.entries.len(), feed_title = ?fr.feed_title,
        not_modified = fr.not_modified, metas = fr.metas.len(),
        http_etag = fr.http_etag.is_some(),
        http_last_modified = fr.http_last_modified.is_some(),
        "/test: fetch details"
    );

    let target_id = match fr.entries.get(entry_index) {
        Some(e) => fetcher::entry_id(e),
        None => {
            test_report(
                bot,
                msg.chat.id,
                progress_id,
                i18n::fill(
                    i18n::t(lang, "test_index_oob"),
                    &[&fr.entries.len().to_string(), &entry_index.to_string()],
                ),
            )
            .await;
            return Ok(());
        }
    };
    if supports_target_enrichment {
        let enrich_started = std::time::Instant::now();
        match fetch::fetch_command_feed_unchecked(
            state,
            &feed_url,
            lang,
            allow_trusted_private,
            fetcher::Enrichment::Target(target_id.clone()),
        )
        .await
        {
            Ok(new_fr)
                if new_fr
                    .entries
                    .iter()
                    .any(|e| fetcher::entry_id(e) == target_id) =>
            {
                fr = new_fr;
                tracing::info!(
                    target: "tgsrssr::test",
                    elapsed_ms = enrich_started.elapsed().as_millis() as u64,
                    entry_id = %target_id,
                    entries = fr.entries.len(),
                    "/test: target enrichment refetch ok"
                );
            }
            Ok(_) => tracing::warn!(
                entry_id = %target_id,
                "/test: target entry missing from enrichment refetch; using list data"
            ),
            Err(e) => {
                if let fetch::CommandFetchError::FetchFailed(ref err) = e {
                    tracing::warn!(feed_url = %feed_url, error = %err, "/test: target enrichment refetch failed; using list data");
                } else {
                    tracing::warn!(feed_url = %feed_url, "/test: target enrichment refetch failed; using list data");
                }
            }
        }
    }
    let entry = match fr
        .entries
        .iter()
        .find(|e| fetcher::entry_id(e) == target_id)
    {
        Some(e) => e,
        None => {
            test_report(
                bot,
                msg.chat.id,
                progress_id,
                i18n::fill(
                    i18n::t(lang, "test_index_oob"),
                    &[&fr.entries.len().to_string(), &entry_index.to_string()],
                ),
            )
            .await;
            return Ok(());
        }
    };

    let body_len = entry
        .content
        .as_ref()
        .and_then(|c| c.body.as_ref())
        .map(|b| b.len())
        .unwrap_or(0);
    let content_type_str = entry
        .content
        .as_ref()
        .map(|c| c.content_type.as_str())
        .unwrap_or("(none)");
    let meta = fr.metas.get(&fetcher::entry_id(entry));
    let has_poll = meta.and_then(|m| m.poll.as_ref()).is_some();
    let rt_img_count = meta.map(|m| m.retweet_images.len()).unwrap_or(0);
    tracing::info!(
        entry_id = %entry.id, entry_title = ?entry.title,
        content_type = content_type_str, body_len = body_len,
        has_poll = has_poll, rt_img_count = rt_img_count,
        prerendered = meta.map(|m| m.prerendered_html).unwrap_or(false),
        "/test: entry selected"
    );
    tracing::info!(
        target: "tgsrssr::test",
        entry_index = entry_index,
        entry_id = %entry.id,
        entry_link = ?fetcher::entry_link(entry),
        entry_title = ?entry.title.as_ref().map(|t| t.content.as_str()),
        published = ?entry.published, updated = ?entry.updated,
        author = ?fetcher::entry_author(entry),
        authors = entry.authors.len(), links = entry.links.len(),
        content_type = content_type_str, body_len = body_len,
        has_poll = has_poll, poll_options = meta.and_then(|m| m.poll.as_ref()).map(|p| p.options.len()),
        rt_img_count = rt_img_count,
        prerendered = meta.map(|m| m.prerendered_html).unwrap_or(false),
        "/test: entry details"
    );

    let mut config_warnings: Vec<String> = Vec::new();
    let subs = match db::get_subscriptions(&state.db, &chat_id).await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(
                user_id = user_id,
                chat_id = %chat_id,
                error = format!("{:#}", e),
                "test: failed to read subscriptions; using defaults"
            );
            config_warnings.push(
                i18n::t(lang, "test_config_read_failed").replace("{:#}", &format!("{:#}", e)),
            );
            Vec::new()
        }
    };
    let sub = subs.iter().find(|s| s.feed_url == feed_url);
    let feed_title = sub
        .and_then(|s| s.feed_title.clone())
        .or_else(|| fr.feed_title.clone())
        .unwrap_or_default();
    let eff = match db::get_effective_config(&state.db, &chat_id, &feed_url).await {
        Ok(e) => Some(e),
        Err(e) => {
            tracing::warn!(
                user_id = user_id,
                chat_id = %chat_id,
                error = format!("{:#}", e),
                "test: failed to read effective config; using defaults"
            );
            config_warnings.push(
                i18n::t(lang, "test_config_read_failed").replace("{:#}", &format!("{:#}", e)),
            );
            None
        }
    };
    if !config_warnings.is_empty() {
        bot.send_message(msg.chat.id, config_warnings.join("\n"))
            .link_preview_options(no_preview())
            .await
            .ok();
    }
    let caption_above_media = eff.as_ref().map(|e| e.caption_above_media).unwrap_or(false);
    let opts = match &eff {
        Some(e) => push::RenderOpts {
            mode: ContentMode::from_str(&e.content_mode),
            source: push::SourceDisplay::from_str(&e.source_display),
            link_preview: e.link_preview,
            lang,
            allow_rich: true,
        },
        None => push::RenderOpts {
            mode: ContentMode::TitleLink,
            source: push::SourceDisplay::Source,
            link_preview: true,
            lang,
            allow_rich: true,
        },
    };

    tracing::info!(
        mode = ?opts.mode, source = ?opts.source, link_preview = opts.link_preview,
        caption_above_media = caption_above_media, subscribed = sub.is_some(),
        "/test: effective config"
    );
    tracing::info!(
        target: "tgsrssr::test",
        subscribed = sub.is_some(),
        sub_id = ?sub.map(|s| s.id),
        title_overridden = ?sub.map(|s| s.title_overridden),
        config_source = if eff.is_some() { "effective" } else { "defaults" },
        content_mode_raw = ?eff.as_ref().map(|e| e.content_mode.as_str()),
        source_display_raw = ?eff.as_ref().map(|e| e.source_display.as_str()),
        link_preview_raw = eff.as_ref().map(|e| e.link_preview),
        caption_above_media_raw = eff.as_ref().map(|e| e.caption_above_media),
        resolved_mode = ?opts.mode,
        resolved_source = ?opts.source,
        resolved_link_preview = opts.link_preview,
        resolved_caption_above_media = caption_above_media,
        allow_rich = opts.allow_rich,
        feed_title = ?feed_title,
        config_warnings = config_warnings.len(),
        "/test: config details"
    );

    let target_chat: i64 = match chat_id.parse() {
        Ok(id) => id,
        Err(_) => {
            test_report(
                bot,
                msg.chat.id,
                progress_id,
                i18n::fill(i18n::t(lang, "test_bad_chat"), &[&chat_id]),
            )
            .await;
            return Ok(());
        }
    };

    let media_started = std::time::Instant::now();
    let prepared = if opts.mode.skip_media() {
        tracing::info!("/test: skip_media=true, no media fetch");
        crate::media::PreparedMedia::empty()
    } else {
        crate::media::prepare_entry_media(
            state,
            entry,
            meta,
            lang,
            &feed_url,
            opts.mode.single_media(),
            allow_trusted_private,
        )
        .await
    };

    tracing::info!(
        media_items = prepared.items.len(),
        warnings = prepared.warnings.len(),
        oversized_videos = prepared.oversized_videos.len(),
        "/test: media prepared"
    );
    tracing::info!(
        target: "tgsrssr::test",
        elapsed_ms = media_started.elapsed().as_millis() as u64,
        skip_media = opts.mode.skip_media(),
        single_media = opts.mode.single_media(),
        items = prepared.items.len(),
        warnings = prepared.warnings.len(),
        oversized_videos = prepared.oversized_videos.len(),
        setup_failed = prepared.setup_failed,
        "/test: media details"
    );
    for (index, item) in prepared.items.iter().enumerate() {
        tracing::info!(
            target: "tgsrssr::test",
            index = index,
            kind = ?item.kind,
            width = item.width,
            height = item.height,
            size = item.size,
            gif = item.is_gif,
            retweet = item.is_retweet,
            has_thumbnail = item.thumb_path.is_some(),
            duration_secs = ?item.duration_secs,
            path = %item.path.display(),
            "/test: media item"
        );
    }
    for (index, warning) in prepared.warnings.iter().enumerate() {
        tracing::info!(target: "tgsrssr::test", index = index, warning = %warning.text, "/test: media warning");
    }
    for (index, oversized) in prepared.oversized_videos.iter().enumerate() {
        tracing::info!(target: "tgsrssr::test", index = index, size = ?oversized.size, "/test: oversized video");
    }

    if prepared.setup_failed {
        test_report(
            bot,
            msg.chat.id,
            progress_id,
            i18n::t(lang, "test_media_storage").to_string(),
        )
        .await;
        return Ok(());
    }

    if opts.mode == ContentMode::MediaOnly && prepared.items.is_empty() {
        test_report(
            bot,
            msg.chat.id,
            progress_id,
            i18n::t(lang, "test_media_only_empty").to_string(),
        )
        .await;
        return Ok(());
    }

    let author = fetcher::entry_author(entry);
    if prepared.items.is_empty() {
        tracing::info!("/test: text-only path (no media items)");
    } else {
        tracing::info!(media_count = prepared.items.len(), "/test: rich media path");
    }
    let poll_present = push::extract_poll(meta).is_some();
    if let Some((question, options, is_multi)) = push::extract_poll(meta) {
        tracing::info!(
            question = %question, options = options.len(),
            is_multi = is_multi,
            "/test: poll extracted, sending"
        );
    } else {
        tracing::info!("/test: no poll in entry");
    }
    let send_started = std::time::Instant::now();
    tracing::info!(
        target: "tgsrssr::test",
        target_chat = target_chat,
        path = if prepared.items.is_empty() { "text" } else { "media" },
        media_count = prepared.items.len(),
        allow_rich = opts.allow_rich,
        caption_above_media = caption_above_media,
        "/test: send start"
    );
    let result = push::send_entry_with_media(
        bot,
        &state.db,
        target_chat,
        push::PushCtx {
            entry,
            feed_title: &feed_title,
            author: author.as_deref(),
            opts,
            caption_above_media,
            media: &prepared.items,
            meta,
        },
    )
    .await;

    match result {
        Ok(outcome) => {
            tracing::info!(
                target: "tgsrssr::test",
                elapsed_ms = send_started.elapsed().as_millis() as u64,
                delivered = ?outcome.delivered_tg_link,
                delivered_message_id = ?outcome.delivered_message_id,
                entry_link = ?outcome.entry_link,
                media_failed = outcome.media_failed,
                poll_failed = outcome.poll_failed,
                text_only = outcome.text_only,
                text_partial = outcome.text_partial,
                "/test: send outcome"
            );
            if prepared.items.is_empty() {
                match outcome.delivered_message_id {
                    Some(id) => tracing::info!(msg_id = id, "/test: text sent"),
                    None => {
                        tracing::info!("/test: nothing to send (format_entry_parts returned None)")
                    }
                }
            }
            if poll_present {
                if outcome.poll_failed {
                    tracing::warn!(chat_id = target_chat, "/test: poll send FAILED");
                } else {
                    tracing::info!("/test: poll sent ok");
                }
            }
            tracing::info!(
                delivered = ?outcome.delivered_tg_link,
                media_failed = outcome.media_failed,
                text_partial = outcome.text_partial,
                "/test: done ok"
            );
            let mut text = if outcome.uncertain {
                i18n::t(lang, "test_send_uncertain").to_string()
            } else {
                i18n::t(lang, "test_sent").to_string()
            };
            if outcome.media_failed {
                text.push_str(i18n::t(lang, "test_media_failed"));
            }
            if !prepared.warnings.is_empty() {
                let warnings = prepared
                    .warnings
                    .iter()
                    .map(|w| w.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                text.push_str(&i18n::fill(i18n::t(lang, "test_warnings"), &[&warnings]));
            }
            test_report(bot, msg.chat.id, progress_id, text).await;
        }
        Err(e) => {
            tracing::info!(
                target: "tgsrssr::test",
                elapsed_ms = send_started.elapsed().as_millis() as u64,
                error = %e,
                "/test: send error"
            );
            tracing::warn!(chat_id = target_chat, feed_url = %feed_url, error = %e, "/test: push FAILED");
            test_report(
                bot,
                msg.chat.id,
                progress_id,
                i18n::t(lang, "test_push_failed").replace("{:#}", &format!("{:#}", e)),
            )
            .await;
        }
    }
    tracing::info!(
        target: "tgsrssr::test",
        elapsed_ms = test_started.elapsed().as_millis() as u64,
        "/test: complete"
    );
    Ok(())
}

async fn handle_cookies(
    bot: &Client,
    msg: &Message,
    state: &AppState,
    lang: Lang,
) -> ResponseResult<()> {
    crate::ui::render_cookies_panel(bot, crate::ui::PageTarget::Send(msg.chat.id), state, lang)
        .await?;
    Ok(())
}

pub async fn handle_find(
    bot: &Client,
    msg: &Message,
    state: &AppState,
    args: &str,
    lang: Lang,
) -> ResponseResult<()> {
    let link = args.trim();
    let user_id = msg.from_user.as_ref().map(|u| u.id).unwrap_or(0);

    let target: Option<(String, i64)> = if !link.is_empty() {
        match parse_tg_message_link(link) {
            Some((chat_ref, message_id)) => {
                if let Some(cid) = normalize_chat_id(&chat_ref) {
                    match db::can_manage_chat(&state.db, user_id, &cid).await {
                        Ok(true) => {}
                        Ok(false) => {
                            bot.send_message(msg.chat.id, i18n::t(lang, "find_not_yours"))
                                .await?;
                            return Ok(());
                        }
                        Err(e) => {
                            bot.send_message(
                                msg.chat.id,
                                i18n::t(lang, "find_query_failed").replacen(
                                    "{:#}",
                                    &format!("{:#}", e),
                                    1,
                                ),
                            )
                            .await?;
                            return Ok(());
                        }
                    }
                    Some((cid, message_id))
                } else {
                    let username = chat_ref.trim_start_matches('@');
                    let chats = match db::list_chats(&state.db, user_id).await {
                        Ok(c) => c,
                        Err(e) => {
                            bot.send_message(
                                msg.chat.id,
                                i18n::t(lang, "find_query_failed").replacen(
                                    "{:#}",
                                    &format!("{:#}", e),
                                    1,
                                ),
                            )
                            .await?;
                            return Ok(());
                        }
                    };
                    match chats.iter().find(|c| {
                        c.username
                            .as_deref()
                            .map(|u| u.eq_ignore_ascii_case(username))
                            .unwrap_or(false)
                    }) {
                        Some(c) => Some((c.chat_id.clone(), message_id)),
                        None => {
                            bot.send_message(msg.chat.id, i18n::t(lang, "find_not_registered"))
                                .await?;
                            return Ok(());
                        }
                    }
                }
            }
            None => {
                bot.send_message(msg.chat.id, i18n::t(lang, "find_bad_link"))
                    .parse_mode(ParseMode::Html)
                    .await?;
                return Ok(());
            }
        }
    } else {
        match msg.forward_origin.as_deref() {
            Some(MessageOrigin::Channel {
                chat, message_id, ..
            }) => {
                let cid = chat.id.to_string();
                match db::can_manage_chat(&state.db, user_id, &cid).await {
                    Ok(true) => {}
                    Ok(false) => {
                        bot.send_message(msg.chat.id, i18n::t(lang, "find_not_yours"))
                            .await?;
                        return Ok(());
                    }
                    Err(e) => {
                        bot.send_message(
                            msg.chat.id,
                            i18n::t(lang, "find_query_failed").replacen(
                                "{:#}",
                                &format!("{:#}", e),
                                1,
                            ),
                        )
                        .await?;
                        return Ok(());
                    }
                }
                Some((cid, i64::from(*message_id)))
            }
            Some(_) => {
                bot.send_message(msg.chat.id, i18n::t(lang, "find_not_channel"))
                    .await?;
                return Ok(());
            }
            None => {
                bot.send_message(msg.chat.id, i18n::t(lang, "find_usage"))
                    .parse_mode(ParseMode::Html)
                    .await?;
                return Ok(());
            }
        }
    };

    let Some((chat_id, message_id)) = target else {
        return Ok(());
    };

    match db::find_sent_message(&state.db, &chat_id, message_id).await {
        Ok(Some(row)) => {
            let mut text = i18n::fill(
                i18n::t(lang, "find_source"),
                &[&push::escape_html(&row.feed_url)],
            );
            if let Some(el) = &row.entry_link {
                let href = push::escape_attr(el);
                let label = push::escape_html(el);
                text.push_str(&i18n::fill(i18n::t(lang, "find_entry"), &[&href, &label]));
            }
            text.push_str(&i18n::fill(
                i18n::t(lang, "find_entry_id"),
                &[&push::escape_html(&row.entry_id)],
            ));
            text.push_str(&i18n::fill(
                i18n::t(lang, "find_sent_at"),
                &[&push::escape_html(&row.created_at)],
            ));
            bot.send_message(msg.chat.id, text)
                .parse_mode(ParseMode::Html)
                .link_preview_options(no_preview())
                .await?;
        }
        Ok(None) => {
            let is_forwarded_group_member = link.is_empty() && msg.media_group_id.is_some();
            if !is_forwarded_group_member {
                bot.send_message(msg.chat.id, i18n::t(lang, "find_not_found"))
                    .await?;
            }
        }
        Err(e) => {
            tracing::warn!(chat_id = %chat_id, message_id = message_id, error = %e, "find_sent_message query failed");
            bot.send_message(msg.chat.id, i18n::t(lang, "find_db_error"))
                .await?;
        }
    }
    Ok(())
}

fn parse_tg_message_link(link: &str) -> Option<(String, i64)> {
    let u = url::Url::parse(link).ok()?;
    let host = u.host_str()?.to_lowercase();
    if host != "t.me" && host != "telegram.me" {
        return None;
    }
    let segs: Vec<&str> = u.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segs.len() < 2 {
        return None;
    }
    let (chat_ref, msg_seg) = if segs[0] == "c" && segs.len() >= 3 {
        (segs[1].to_string(), segs[2])
    } else {
        (segs[0].to_string(), segs[1])
    };
    let message_id: i64 = msg_seg.parse().ok()?;
    Some((chat_ref, message_id))
}

pub use crate::push::retire_prompt;

async fn load_sub_owned(
    bot: &Client,
    state: &AppState,
    user_id: i64,
    sub_id: i64,
    chat: i64,
    prompt_msg_id: i32,
    lang: Lang,
) -> Option<db::SubRow> {
    let sub = match db::get_subscription_by_id(&state.db, sub_id).await {
        Ok(Some(s)) => Some(s),
        Ok(None) => None,
        Err(e) => {
            retire_prompt(
                bot,
                chat,
                prompt_msg_id,
                &i18n::t(lang, "load_sub_db_err").replace("{:#}", &format!("{:#}", e)),
            )
            .await;
            return None;
        }
    };
    let Some(sub) = sub else {
        retire_prompt(bot, chat, prompt_msg_id, i18n::t(lang, "load_sub_gone")).await;
        return None;
    };
    match db::can_manage_chat(&state.db, user_id, &sub.chat_id).await {
        Ok(true) => {}
        Ok(false) => {
            retire_prompt(bot, chat, prompt_msg_id, i18n::t(lang, "load_sub_no_perm")).await;
            return None;
        }
        Err(e) => {
            retire_prompt(
                bot,
                chat,
                prompt_msg_id,
                &i18n::t(lang, "load_sub_db_err").replace("{:#}", &format!("{:#}", e)),
            )
            .await;
            return None;
        }
    }
    Some(sub)
}

pub async fn handle_pending_op(
    bot: &Client,
    msg: &Message,
    state: &AppState,
    op: crate::state::PendingOp,
    text: &str,
) -> ResponseResult<()> {
    let text = text.trim();
    let user_id = msg.from_user.as_ref().map(|u| u.id).unwrap_or(0);
    let lang = user_lang(state, user_id, Some(msg)).await;

    let op_name = match &op {
        crate::state::PendingOp::RenameSub { .. } => "rename_sub",
        crate::state::PendingOp::SetCookie { .. } => "set_cookie",
        crate::state::PendingOp::SetFilterKeywords { .. } => "set_filter_keywords",
    };
    tracing::debug!(
        op = op_name,
        user_id = user_id,
        empty = text.is_empty(),
        "consuming pending op"
    );

    match op {
        crate::state::PendingOp::RenameSub {
            sub_id,
            prompt_msg_id,
            panel_msg_id,
            ch_page,
            chlist_page,
            ..
        } => {
            if text.is_empty() || text.chars().count() > 100 {
                retire_prompt(
                    bot,
                    msg.chat.id,
                    prompt_msg_id,
                    i18n::t(lang, "rename_invalid"),
                )
                .await;
                return Ok(());
            }
            let Some(_sub) = load_sub_owned(
                bot,
                state,
                user_id,
                sub_id,
                msg.chat.id,
                prompt_msg_id,
                lang,
            )
            .await
            else {
                return Ok(());
            };
            match db::rename_subscription(&state.db, sub_id, text).await {
                Ok(_) => {
                    tracing::info!(sub_id = sub_id, user_id = user_id, "subscription renamed");
                    retire_prompt(
                        bot,
                        msg.chat.id,
                        prompt_msg_id,
                        &i18n::fill(i18n::t(lang, "rename_ok"), &[text]),
                    )
                    .await;
                    crate::ui::render_feed_page(
                        bot,
                        crate::ui::PageTarget::EditMessage(msg.chat.id, panel_msg_id),
                        sub_id,
                        state,
                        ch_page,
                        chlist_page,
                        lang,
                    )
                    .await?;
                }
                Err(e) => {
                    retire_prompt(
                        bot,
                        msg.chat.id,
                        prompt_msg_id,
                        &i18n::t(lang, "rename_failed").replace("{:#}", &format!("{:#}", e)),
                    )
                    .await;
                }
            }
        }
        crate::state::PendingOp::SetCookie {
            platform,
            prompt_msg_id,
            panel_msg_id,
            ..
        } => {
            if !state.config.is_admin(user_id) {
                retire_prompt(bot, msg.chat.id, prompt_msg_id, i18n::t(lang, "cancelled")).await;
                return Ok(());
            }
            let label = crate::platforms::find_platform(&platform)
                .map(|p| p.label)
                .unwrap_or(&platform);
            if text.is_empty() {
                retire_prompt(
                    bot,
                    msg.chat.id,
                    prompt_msg_id,
                    &i18n::fill(i18n::t(lang, "cookie_empty"), &[label]),
                )
                .await;
                return Ok(());
            }
            if text.chars().count() > crate::limits::MAX_COOKIE_CHARS {
                let limit = crate::limits::MAX_COOKIE_CHARS.to_string();
                retire_prompt(
                    bot,
                    msg.chat.id,
                    prompt_msg_id,
                    &i18n::fill(i18n::t(lang, "cookie_too_long"), &[&limit]),
                )
                .await;
                return Ok(());
            }
            match crate::platforms::update_cookie(state, &platform, text).await {
                Ok(_) => {
                    tracing::info!(platform = %platform, user_id = user_id, "cookie updated");
                    retire_prompt(
                        bot,
                        msg.chat.id,
                        prompt_msg_id,
                        &i18n::fill(i18n::t(lang, "cookie_ok"), &[label]),
                    )
                    .await;
                    crate::ui::render_cookies_panel(
                        bot,
                        crate::ui::PageTarget::EditMessage(msg.chat.id, panel_msg_id),
                        state,
                        lang,
                    )
                    .await?;
                }
                Err(e) => {
                    retire_prompt(
                        bot,
                        msg.chat.id,
                        prompt_msg_id,
                        &i18n::t(lang, "cookie_save_failed").replace("{:#}", &format!("{:#}", e)),
                    )
                    .await;
                }
            }
        }
        crate::state::PendingOp::SetFilterKeywords {
            sub_id,
            prompt_msg_id,
            panel_msg_id,
            ch_page,
            chlist_page,
            ..
        } => {
            if text.is_empty() {
                retire_prompt(bot, msg.chat.id, prompt_msg_id, i18n::t(lang, "fkw_empty")).await;
                return Ok(());
            }
            let Some(sub) = load_sub_owned(
                bot,
                state,
                user_id,
                sub_id,
                msg.chat.id,
                prompt_msg_id,
                lang,
            )
            .await
            else {
                return Ok(());
            };
            let keywords = if text == "清空" || text.eq_ignore_ascii_case("clear") {
                String::new()
            } else {
                if text.chars().count() > crate::limits::MAX_FILTER_KEYWORDS_CHARS {
                    let limit = crate::limits::MAX_FILTER_KEYWORDS_CHARS.to_string();
                    retire_prompt(
                        bot,
                        msg.chat.id,
                        prompt_msg_id,
                        &i18n::fill(i18n::t(lang, "fkw_too_long"), &[&limit]),
                    )
                    .await;
                    return Ok(());
                }
                if !db::FilterConfig::has_any_keyword(text) {
                    retire_prompt(
                        bot,
                        msg.chat.id,
                        prompt_msg_id,
                        i18n::t(lang, "fkw_invalid"),
                    )
                    .await;
                    return Ok(());
                }
                text.to_string()
            };
            let save_res = if keywords.is_empty() {
                db::clear_feed_filter(&state.db, &sub.chat_id, &sub.feed_url).await
            } else {
                db::set_feed_filter_keywords(&state.db, &sub.chat_id, &sub.feed_url, &keywords)
                    .await
            };
            match save_res {
                Ok(_) => {
                    tracing::info!(
                        sub_id = sub_id,
                        user_id = user_id,
                        cleared = keywords.is_empty(),
                        "filter keywords updated"
                    );
                    let status = if keywords.is_empty() {
                        i18n::t(lang, "fkw_cleared").to_string()
                    } else {
                        i18n::fill(i18n::t(lang, "fkw_ok"), &[&keywords])
                    };
                    retire_prompt(bot, msg.chat.id, prompt_msg_id, &status).await;
                    crate::ui::render_feed_filter(
                        bot,
                        crate::ui::PageTarget::EditMessage(msg.chat.id, panel_msg_id),
                        sub_id,
                        state,
                        ch_page,
                        chlist_page,
                        lang,
                    )
                    .await?;
                }
                Err(e) => {
                    retire_prompt(
                        bot,
                        msg.chat.id,
                        prompt_msg_id,
                        &i18n::t(lang, "fkw_save_failed").replace("{:#}", &format!("{:#}", e)),
                    )
                    .await;
                }
            }
        }
    }
    Ok(())
}

fn looks_like_chat_ref(s: &str) -> bool {
    s.starts_with('@')
        || s.parse::<i64>().map(|v| v > 0).unwrap_or(false)
        || (s.starts_with('-') && s[1..].parse::<i64>().is_ok())
}

fn resolve_target_input(args: &str) -> Option<String> {
    let args = args.trim();
    (!args.is_empty()).then(|| args.to_string())
}

// t.me/c links carry a positive bare id that omits the -100 channel prefix.
fn normalize_chat_id(input: &str) -> Option<String> {
    match input.parse::<i64>() {
        Ok(v) if v > 0 => Some(format!("-100{}", v)),
        _ => None,
    }
}

async fn resolve_chat_id(
    state: &AppState,
    input: &str,
    user_id: i64,
    lang: Lang,
) -> anyhow::Result<String> {
    let input = input.trim();

    let normalized = normalize_chat_id(input).unwrap_or_else(|| input.to_string());
    if normalized.parse::<i64>().is_ok() {
        let owned = db::can_manage_chat(&state.db, user_id, &normalized).await?;
        if !owned {
            anyhow::bail!("{}", i18n::t(lang, "resolve_no_perm"));
        }
        return Ok(normalized);
    }

    let username = input.trim_start_matches('@');
    let chats = db::list_chats(&state.db, user_id).await?;
    for chat in &chats {
        if chat
            .username
            .as_deref()
            .map(|u| u.eq_ignore_ascii_case(username))
            .unwrap_or(false)
        {
            return Ok(chat.chat_id.clone());
        }
    }

    anyhow::bail!(
        "{}",
        i18n::fill(i18n::t(lang, "resolve_not_found"), &[input])
    )
}

async fn handle_loget(
    bot: &Client,
    msg: &Message,
    state: &AppState,
    args: &str,
    lang: Lang,
) -> ResponseResult<()> {
    let date = args.trim();
    if date.len() != 10
        || !date.chars().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                c == '-'
            } else {
                c.is_ascii_digit()
            }
        })
    {
        bot.send_message(msg.chat.id, i18n::t(lang, "loget_usage"))
            .parse_mode(ParseMode::Html)
            .await?;
        return Ok(());
    }

    let filename = format!("rss-bot.log.{}", date);
    let path = state.config.log_dir.join(&filename);

    if !path.exists() {
        bot.send_message(
            msg.chat.id,
            i18n::fill(i18n::t(lang, "loget_not_exist"), &[date]),
        )
        .await?;
        return Ok(());
    }

    let file = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(error = %e, path = %path.display(), "loget: open failed");
            bot.send_message(msg.chat.id, i18n::t(lang, "loget_read_failed"))
                .await?;
            return Ok(());
        }
    };
    let len = match file.metadata().await {
        Ok(meta) => meta.len(),
        Err(e) => {
            tracing::warn!(error = %e, path = %path.display(), "loget: metadata failed");
            bot.send_message(msg.chat.id, i18n::t(lang, "loget_read_failed"))
                .await?;
            return Ok(());
        }
    };
    drop(file);

    if len == 0 {
        bot.send_message(
            msg.chat.id,
            i18n::fill(i18n::t(lang, "loget_empty"), &[date]),
        )
        .await?;
        return Ok(());
    }
    const MAX_LOG_UPLOAD_BYTES: u64 = 50 * 1024 * 1024;
    if len > MAX_LOG_UPLOAD_BYTES {
        bot.send_message(
            msg.chat.id,
            i18n::fill(
                i18n::t(lang, "loget_too_large"),
                &[&(len / (1024 * 1024)).to_string()],
            ),
        )
        .await?;
        return Ok(());
    }

    bot.send_document(msg.chat.id, path.as_path())
        .file_name(filename)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn about_text_links_version_to_repo() {
        let expected = format!(r#"<a href="{REPO_URL}">v{VERSION}</a>"#);
        for lang in Lang::ALL {
            let text = about_text(lang);
            assert!(
                text.contains(&expected),
                "missing version link for {lang:?}"
            );
            assert!(!text.contains("{}"), "placeholder left in {lang:?} text");
        }
    }

    #[test]
    fn menu_desc_is_localized_for_every_non_english_language() {
        for lang in Lang::ALL {
            for c in Command::bot_commands() {
                let desc = menu_desc(lang, &c.command);
                if lang == Lang::En {
                    assert_eq!(
                        desc, None,
                        "English must use the derive text: {}",
                        c.command
                    );
                } else {
                    assert!(
                        desc.is_some(),
                        "missing {lang:?} menu description for {}",
                        c.command
                    );
                }
            }
        }
        assert_eq!(menu_desc(Lang::Zh, "/set"), menu_desc(Lang::Zh, "set"));
        assert_eq!(menu_desc(Lang::Zh, "/set"), Some("订阅管理"));
        assert_eq!(menu_desc(Lang::Zh, "/nope"), None);
        assert_eq!(menu_desc(Lang::En, "/set"), None);
    }

    #[test]
    fn command_parse_matches_expected_semantics() {
        assert_eq!(Command::parse("/sub https://a", "bot"), Ok(Command::Sub));
        assert_eq!(
            Command::parse("/sub@bot https://a", "BOT"),
            Ok(Command::Sub)
        );
        assert_eq!(Command::parse("/about", ""), Ok(Command::About));
        assert_eq!(
            Command::parse("/sub@other https://a", "bot"),
            Err(CommandParseError::WrongBotName)
        );
        assert_eq!(
            Command::parse("/nope", "bot"),
            Err(CommandParseError::UnknownCommand)
        );
        assert_eq!(
            Command::parse("/START", "bot"),
            Err(CommandParseError::UnknownCommand)
        );
        assert_eq!(
            Command::parse("hello", "bot"),
            Err(CommandParseError::UnknownCommand)
        );
        assert_eq!(
            Command::parse("/sub\targ", "bot"),
            Err(CommandParseError::UnknownCommand)
        );
        let cmds: Vec<(String, String)> = Command::bot_commands()
            .into_iter()
            .map(|c| (c.command, c.description))
            .collect();
        assert_eq!(cmds.first().map(|c| c.0.as_str()), Some("start"));
        assert_eq!(cmds.last().map(|c| c.0.as_str()), Some("about"));
        assert!(cmds
            .iter()
            .any(|(c, d)| c == "cookies" && d == "Platform login"));
    }

    #[test]
    fn chat_ref_accepts_usernames_and_numeric_ids() {
        assert!(looks_like_chat_ref("@channel"));
        assert!(looks_like_chat_ref("-1001234567890"));
        assert!(looks_like_chat_ref("123456789"));
        assert!(!looks_like_chat_ref("channel"));
        assert!(!looks_like_chat_ref("-abc"));
        assert!(!looks_like_chat_ref(""));
        assert!(!looks_like_chat_ref("https://example.com/feed"));
    }
}
