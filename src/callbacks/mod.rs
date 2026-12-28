//! Callback routing, ownership guard and pending-op prompts.
use tracing::{debug, error, info, warn};
use vaegram::enums::{ChatMemberStatus, ChatType, ParseMode};
use vaegram::types::{
    CallbackQuery, ChatMemberUpdated, InlineKeyboardButton, InlineKeyboardMarkup,
};
use vaegram::Client;

use crate::db;
use crate::errors::ResponseResult;
use crate::i18n::{self, Lang};
use crate::langpref::resolve_lang;
use crate::state::AppState;
use crate::ui::{
    callback_message_location, is_private_chat, render_channel_list, render_channel_page,
    render_feed_filter, render_feed_page, render_language_picker, PageTarget,
};

use crate::callback_protocol::GuardTarget;
use settings::{
    load_chat_config_checked, render_feed_interval, render_feed_mode, render_feed_source,
    render_settings_interval, render_settings_mode, render_settings_page, render_settings_source,
};

pub mod settings;
pub mod unsub;

mod dispatch;

pub(crate) use crate::callback_protocol::{data, wire};

fn toast_text(text: String) -> String {
    const MAX: usize = 200;
    if crate::htmltext::utf16_len(&text) <= MAX {
        return text;
    }
    format!(
        "{}…",
        crate::htmltext::take_utf16_prefix(&text, MAX.saturating_sub(1))
    )
}

pub(super) struct CallbackCtx<'a> {
    pub bot: &'a Client,
    pub q: &'a CallbackQuery,
    pub state: &'a AppState,
    pub lang: Lang,
    pub qid: i64,
    pub args: data::CallbackArgs<'a>,
    pub op: data::CallbackOp,
    pub guard_chat_id: Option<&'a str>,
}

tokio::task_local! {
    static CALLBACK_ANSWERED: std::sync::Arc<std::sync::atomic::AtomicBool>;
}

// Telegram accepts only the first answer per callback; late ones are wasted RPCs.
pub(crate) fn answer_cb<'a>(
    bot: &'a Client,
    qid: i64,
) -> vaegram::methods::AnswerCallbackQuery<'a> {
    let _ =
        CALLBACK_ANSWERED.try_with(|flag| flag.store(true, std::sync::atomic::Ordering::Relaxed));
    bot.answer_callback_query(qid)
}

pub(crate) fn is_callback_answered() -> bool {
    CALLBACK_ANSWERED
        .try_with(|flag| flag.load(std::sync::atomic::Ordering::Relaxed))
        .unwrap_or(false)
}

pub async fn handle_callback(bot: Client, q: CallbackQuery, state: AppState) -> ResponseResult<()> {
    let qid = q.id;
    let data = if q.data.is_empty() {
        answer_cb(&bot, qid).await.ok();
        return Ok(());
    } else {
        q.data.clone()
    };

    let user_id = q.from_user.id;
    if !state.config.is_allowed(user_id) {
        answer_cb(&bot, qid).await.ok();
        return Ok(());
    }
    if !callback_message_location(&q)
        .map(|(chat, _)| is_private_chat(chat))
        .unwrap_or(false)
    {
        answer_cb(&bot, qid).await.ok();
        return Ok(());
    }

    let lang = resolve_lang(&state, user_id, q.from_user.language_code.as_deref()).await;

    // Callback data is client-controlled and forgeable; ownership must be verified (no admin bypass) before any management op.
    let cb = match data::CallbackData::parse(&data) {
        Some(cb) => cb,
        None => {
            tracing::warn!("malformed or unknown callback data rejected (fail-closed)");
            answer_cb(&bot, qid).await.ok();
            return Ok(());
        }
    };
    let guard_chat_id: Option<String> = match cb.op.guard_target() {
        GuardTarget::Chat => match cb.args.id {
            Some(id) => Some(id.to_string()),
            None => {
                tracing::warn!(op = %cb.op.as_str(), "callback missing its chat id (fail-closed)");
                answer_cb(&bot, qid).await.ok();
                return Ok(());
            }
        },
        GuardTarget::Sub => match cb.args.sub_id() {
            Some(sub_id) => match db::get_subscription_by_id(&state.db, sub_id).await {
                Ok(Some(s)) => Some(s.chat_id),
                Ok(None) => None,
                Err(e) => {
                    tracing::warn!(
                        user_id = user_id,
                        op = %cb.op.as_str(),
                        error = %e,
                        "ownership guard: subscription lookup failed, rejecting (fail-closed)"
                    );
                    answer_cb(&bot, qid)
                        .text(i18n::t(lang, "op_failed_retry"))
                        .await
                        .ok();
                    return Ok(());
                }
            },
            None => {
                tracing::warn!(op = %cb.op.as_str(), "callback missing its subscription id (fail-closed)");
                answer_cb(&bot, qid).await.ok();
                return Ok(());
            }
        },
        GuardTarget::None => None,
    };
    if let Some(gcid) = &guard_chat_id {
        let allowed = match db::can_manage_chat(&state.db, user_id, gcid).await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(
                    user_id = user_id,
                    op = %cb.op.as_str(),
                    target_chat = %gcid,
                    error = %e,
                    "ownership guard: permission lookup failed, rejecting (fail-closed)"
                );
                answer_cb(&bot, qid)
                    .text(i18n::t(lang, "op_failed_retry"))
                    .await
                    .ok();
                return Ok(());
            }
        };
        if !allowed {
            tracing::warn!(
                user_id = user_id,
                op = %cb.op.as_str(),
                target_chat = %gcid,
                "ownership guard rejected callback"
            );
            answer_cb(&bot, qid)
                .text(i18n::t(lang, "no_permission"))
                .await
                .ok();
            return Ok(());
        }
    }

    let ctx = CallbackCtx {
        bot: &bot,
        q: &q,
        state: &state,
        lang,
        qid,
        args: cb.args,
        op: cb.op,
        guard_chat_id: guard_chat_id.as_deref(),
    };
    let answered = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let res: ResponseResult<()> = CALLBACK_ANSWERED
        .scope(answered.clone(), async {
        match cb.op {
        op if op.is_config_op() => dispatch::config(&ctx).await?,
        op if op.is_source_op() => dispatch::source(&ctx).await?,
        data::CallbackOp::Channel => {
            if let Some(target) = cb.args.id {
                render_channel_page(&bot, PageTarget::Edit(&q), target, &state, cb.args.ch_page, cb.args.chlist_page, lang).await?;
            }
        }
        data::CallbackOp::ChannelList => {
            render_channel_list(&bot, PageTarget::Edit(&q), &state, user_id, cb.args.page, lang).await?;
        }
        data::CallbackOp::Language => {
            let Some(code) = cb.args.value else {
                render_language_picker(&bot, PageTarget::Edit(&q), lang, cb.args.chlist_page).await?;
                return Ok(());
            };
            let Some(next) = Lang::from_code(code) else {
                answer_cb(&bot, qid)
                    .text(i18n::t(lang, "op_failed_retry"))
                    .await
                    .ok();
                return Ok(());
            };
            let key = Lang::setting_key(user_id);
            if let Err(e) = db::set_setting(&state.db, &key, next.db_value()).await {
                tracing::warn!(user_id = user_id, error = %e, "language picker: preference write failed");
                answer_cb(&bot, qid).text(i18n::t(lang, "op_failed_retry")).await.ok();
                return Ok(());
            }
            let toast = i18n::t(next, "lang_switched");
            answer_cb(&bot, q.id).text(toast).await.ok();
            render_channel_list(&bot, PageTarget::Edit(&q), &state, user_id, cb.args.chlist_page, next).await?;
        }
        data::CallbackOp::Unsub => {
            if let Some(sub_id) = cb.args.sub_id() {
                unsub::handle_unsub_callback(&bot, &q, &state, sub_id, cb.args.page, cb.args.ch_page, cb.args.chlist_page, lang).await?;
            }
        }
        data::CallbackOp::UnsubPage => {
            if let Some(cid) = cb.args.id {
                unsub::render_unsub_panel(&bot, PageTarget::Edit(&q), cid, &state, cb.args.page, cb.args.ch_page, cb.args.chlist_page, lang).await?;
            }
        }
        data::CallbackOp::UnsubAllAsk => {
            if let Some(cid) = cb.args.id {
                unsub::render_unsub_all_confirm(&bot, PageTarget::Edit(&q), cid, &state, cb.args.page, cb.args.ch_page, cb.args.chlist_page, lang).await?;
            }
        }
        data::CallbackOp::UnsubAll => {
            if let Some(cid) = cb.args.id {
                unsub::handle_unsub_all_callback(&bot, &q, &state, cid, cb.args.ch_page, cb.args.page, cb.args.chlist_page, lang).await?;
            }
        }
        data::CallbackOp::CancelOp => {
            if let Some((chat, msg_id)) = callback_message_location(&q) {
                let chat_id = chat.id;
                let key = (chat_id, q.from_user.id);
                let removed_op = {
                    let mut ops = state.pending_ops.lock().await;
                    let owns_op = ops.get(&key).is_some_and(|op| {
                        op.prompt_msg_id() == msg_id || op.panel_msg_id() == msg_id
                    });
                    if owns_op {
                        ops.remove(&key)
                    } else {
                        None
                    }
                };
                answer_cb(&bot, qid).await.ok();
                if let Some(op) = removed_op {
                    crate::push::retire_prompt(
                        &bot,
                        chat_id,
                        op.prompt_msg_id(),
                        i18n::t(lang, "cancelled"),
                    )
                    .await;
                }
                if bot
                    .edit_message_text(chat_id, msg_id, i18n::t(lang, "closed"))
                    .reply_markup(InlineKeyboardMarkup::new(
                        Vec::<Vec<InlineKeyboardButton>>::new(),
                    ))
                    .await
                    .is_err()
                {
                    bot.delete_messages(chat_id, &[msg_id]).await.ok();
                }
            }
        }
        data::CallbackOp::Cookies => {
            if !state.config.is_admin(user_id) {
                answer_cb(&bot, qid).await.ok();
            } else if let Some(pid) = cb.args.value {
                if let Some(p) = crate::platforms::find_platform(pid) {
                    if !p.needs_cookie {
                        answer_cb(&bot, qid)
                            .text(i18n::fill(i18n::t(lang, "ck_no_need"), &[p.label]))
                            .await.ok();
                    } else {
                    let Some((chat, panel_msg_id)) = callback_message_location(&q) else {
                        answer_cb(&bot, qid).await.ok();
                        return Ok(());
                    };
                    let chat = chat.id;
                    answer_cb(&bot, qid).await.ok();
                    let prompt_text = i18n::fill(i18n::t(lang, "ck_prompt"), &[p.label]);
                    let platform_id = p.id.to_string();
                    start_pending_op(&bot, &state, chat, user_id, prompt_text, false, lang, |prompt_msg_id| {
                        crate::state::PendingOp::SetCookie {
                            platform: platform_id,
                            prompt_msg_id,
                            panel_msg_id,
                            lang,
                            created_at: std::time::Instant::now(),
                        }
                    }).await?;
                    }
                } else {
                    tracing::warn!(platform = %pid, "ck: unknown platform id in callback");
                    answer_cb(&bot, qid).text(i18n::t(lang, "ck_unknown")).await.ok();
                }
            }
        }
        _ => {
            answer_cb(&bot, qid).await.ok();
        }
        }
        Ok(())
        })
        .await;

    if !answered.load(std::sync::atomic::Ordering::Relaxed) {
        bot.answer_callback_query(qid).await.ok();
    }

    if let Err(e) = &res {
        tracing::warn!(user_id = user_id, op = %cb.op.as_str(), error = %e, "callback dispatch failed (spinner cleared)");
    }
    res
}

pub(super) async fn fetch_sub_or_toast(
    state: &AppState,
    bot: &Client,
    qid: i64,
    id: i64,
    lang: Lang,
) -> Option<db::SubRow> {
    match db::get_subscription_by_id(&state.db, id).await {
        Ok(Some(sub)) => Some(sub),
        Ok(None) => {
            answer_cb(bot, qid)
                .text(i18n::t(lang, "sub_not_found"))
                .await
                .ok();
            None
        }
        Err(e) => {
            answer_cb(bot, qid)
                .text(toast_text(i18n::t_err(lang, "op_failed", &e)))
                .await
                .ok();
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn start_pending_op(
    bot: &Client,
    state: &AppState,
    chat: i64,
    user_id: i64,
    prompt_text: String,
    html: bool,
    lang: Lang,
    make_op: impl FnOnce(i32) -> crate::state::PendingOp,
) -> ResponseResult<()> {
    let mut req = bot.send_message(chat, prompt_text);
    if html {
        req = req.parse_mode(ParseMode::Html);
    }
    // Never hold the pending-ops lock across a network await; one stalled send would freeze every chat.
    let prompt = match req.await {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(chat_id = chat, user_id, error = %e, "pending-op prompt send failed");
            bot.send_message(chat, i18n::t(lang, "op_failed_retry"))
                .await
                .ok();
            return Err(e);
        }
    };
    let mut ops = state.pending_ops.lock().await;
    let old = ops.insert((chat, user_id), make_op(prompt.id));
    drop(ops);
    if let Some(old) = old {
        crate::push::retire_prompt(
            bot,
            chat,
            old.prompt_msg_id(),
            i18n::t(lang, "new_op_started"),
        )
        .await;
    }
    Ok(())
}

pub async fn handle_my_chat_member(
    update: ChatMemberUpdated,
    state: AppState,
) -> ResponseResult<()> {
    let chat = update.chat;
    let kind = chat.kind;
    let is_channel = kind == ChatType::Channel;
    let is_group = kind == ChatType::Group;
    let is_supergroup = kind == ChatType::Supergroup;
    if !(is_channel || is_group || is_supergroup) {
        return Ok(());
    }
    let chat_id = chat.id.to_string();
    let chat_type = crate::db::chat_type_str(is_channel, is_group, is_supergroup);
    let inviter = update.from_user.id;
    let inviter_id = inviter.to_string();

    match update.new_chat_member.as_ref().map(|m| m.status) {
        Some(
            ChatMemberStatus::Member | ChatMemberStatus::Administrator | ChatMemberStatus::Owner,
        ) => {
            if !state.config.is_allowed(inviter) {
                warn!(
                    chat_id = %chat_id,
                    inviter = %inviter,
                    "ignoring bot add by a non-whitelisted user"
                );
                return Ok(());
            }
            if let Err(e) = db::upsert_chat(
                &state.db,
                &chat_id,
                chat_type,
                chat.title.as_deref(),
                chat.username.as_deref(),
                Some(&inviter_id),
            )
            .await
            {
                error!(chat_id = %chat_id, error = %e, "failed to upsert chat");
            } else {
                info!(chat_id = %chat_id, added_by = %inviter_id, "chat registered");
            }
        }
        Some(ChatMemberStatus::Left | ChatMemberStatus::Banned) | None => {
            // A bot-removal event must soft-disable, not purge; purge is an unauthenticated data-loss path.
            match db::disable_chat_and_clear_outbox(&state.db, &chat_id).await {
                Ok(true) => {
                    info!(
                        chat_id = %chat_id,
                        actor = %inviter_id,
                        "bot removed — chat soft-disabled, data retained"
                    );
                }
                Ok(false) => {
                    debug!(chat_id = %chat_id, actor = %inviter_id, "bot removed from an unregistered chat");
                }
                Err(e) => {
                    error!(chat_id = %chat_id, error = %e, "failed to soft-disable chat");
                }
            }
        }
        _ => {}
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn callback_answer_flag_is_visible_after_scope() {
        let bot = Client::offline();
        let answered = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        CALLBACK_ANSWERED
            .scope(answered.clone(), async {
                assert!(!is_callback_answered());
                let _ = answer_cb(&bot, 1).await;
                assert!(is_callback_answered());
            })
            .await;
        assert!(answered.load(std::sync::atomic::Ordering::Relaxed));
        assert!(!is_callback_answered());

        let untouched = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        CALLBACK_ANSWERED.scope(untouched.clone(), async {}).await;
        assert!(!untouched.load(std::sync::atomic::Ordering::Relaxed));
    }
}
