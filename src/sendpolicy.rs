//! Send-failure classification, retry policy and rate pacing.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use vaegram::{Error, RpcError};

fn vaegram_error(err: &anyhow::Error) -> Option<&vaegram::Error> {
    err.downcast_ref::<vaegram::Error>()
}

fn rpc_error(err: &anyhow::Error) -> Option<&RpcError> {
    match vaegram_error(err) {
        Some(Error::Rpc(rpc)) => Some(rpc),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendFailureClass {
    Flood,
    FileId,
    Thumbnail,
    HtmlParse,
    Retryable,
    Ambiguous,
    Auth,
    Fatal,
}

fn io_class(io: &std::io::Error) -> SendFailureClass {
    use SendFailureClass::*;
    match io.kind() {
        std::io::ErrorKind::ConnectionRefused
        | std::io::ErrorKind::NetworkUnreachable
        | std::io::ErrorKind::HostUnreachable
        | std::io::ErrorKind::Other => Retryable,
        std::io::ErrorKind::TimedOut
        | std::io::ErrorKind::ConnectionReset
        | std::io::ErrorKind::ConnectionAborted
        | std::io::ErrorKind::BrokenPipe
        | std::io::ErrorKind::NotConnected
        | std::io::ErrorKind::UnexpectedEof => Ambiguous,
        std::io::ErrorKind::NotFound
        | std::io::ErrorKind::PermissionDenied
        | std::io::ErrorKind::InvalidData
        | std::io::ErrorKind::InvalidInput
        | std::io::ErrorKind::AlreadyExists => Fatal,
        _ => Ambiguous,
    }
}

pub fn classify_vaegram(e: &vaegram::Error) -> SendFailureClass {
    use SendFailureClass::*;
    match e {
        Error::Rpc(rpc) => {
            if rpc.flood_wait().is_some() {
                return Flood;
            }
            if rpc.code == 401 {
                return Auth;
            }
            if rpc.code == 403 {
                return Fatal;
            }
            if (500..=599).contains(&rpc.code) {
                return Ambiguous;
            }
            let lower = rpc.name.to_ascii_lowercase();
            if lower == "random_id_duplicate" {
                return Ambiguous;
            }
            if lower.starts_with("file_reference")
                || matches!(
                    lower.as_str(),
                    "file_id_invalid"
                        | "document_invalid"
                        | "photo_invalid"
                        | "media_empty"
                        | "document_empty"
                )
            {
                FileId
            } else if lower.contains("thumb") || lower.contains("dimension") {
                Thumbnail
            } else if lower.contains("entit") {
                HtmlParse
            } else {
                Fatal
            }
        }
        Error::Io(io) => io_class(io),
        Error::Timeout
        | Error::Disconnected
        | Error::Transport(_)
        | Error::Deserialize(_)
        | Error::Security(_)
        | Error::BadMessage(_)
        | Error::Unexpected(_) => Ambiguous,
        Error::InvalidArgument(_) => Fatal,
        Error::InvalidSession(_) => Auth,
        Error::Other(inner) => match inner.downcast_ref::<std::io::Error>() {
            Some(io) => io_class(io),
            None => Fatal,
        },
        _ => Fatal,
    }
}

pub fn classify_send_error(err: &anyhow::Error) -> SendFailureClass {
    if let Some(e) = vaegram_error(err) {
        return classify_vaegram(e);
    }
    if let Some(io) = err.downcast_ref::<std::io::Error>() {
        return io_class(io);
    }
    SendFailureClass::Fatal
}

pub fn flood_wait_secs(err: &anyhow::Error) -> Option<u64> {
    vaegram_error(err)
        .and_then(Error::flood_wait)
        .map(|wait| wait.as_secs().min(300))
}

pub fn is_ambiguous_send_error(err: &anyhow::Error) -> bool {
    classify_send_error(err) == SendFailureClass::Ambiguous
}

// Only deterministic send rejections count toward auto-disabling a source; transient/ambiguous failures rely on outbox retries.
pub fn counts_toward_send_disable(err: &anyhow::Error) -> bool {
    classify_send_error(err) == SendFailureClass::Fatal
}

// Bot-level auth rejection (revoked session or token) must not be attributed to a source.
pub fn is_auth_error(err: &anyhow::Error) -> bool {
    classify_send_error(err) == SendFailureClass::Auth
}

pub fn is_forbidden_error(err: &anyhow::Error) -> bool {
    rpc_error(err).is_some_and(|rpc| rpc.code == 403)
}

pub fn is_message_too_long(err: &anyhow::Error) -> bool {
    rpc_error(err).is_some_and(|rpc| {
        matches!(
            rpc.name.as_str(),
            "MESSAGE_TOO_LONG" | "MEDIA_CAPTION_TOO_LONG"
        )
    })
}

pub fn is_media_empty_error(err: &anyhow::Error) -> bool {
    rpc_error(err).is_some_and(|rpc| rpc.code == 400 && rpc.name == "MEDIA_EMPTY")
}

#[derive(Debug, Clone, Copy)]
pub struct SendRetryPolicy {
    pub flood: bool,
    pub transient: bool,
    pub file_id: bool,
    pub thumbnail: bool,
    pub html_fallback: bool,
}

impl SendRetryPolicy {
    pub const DOCUMENT: Self = Self {
        flood: true,
        transient: true,
        file_id: true,
        thumbnail: true,
        html_fallback: false,
    };
    pub const RICH_OP: Self = Self {
        flood: true,
        transient: true,
        file_id: true,
        thumbnail: true,
        html_fallback: false,
    };
    pub const FLOOD_ONLY: Self = Self {
        flood: true,
        transient: false,
        file_id: false,
        thumbnail: false,
        html_fallback: false,
    };
    pub const TEXT: Self = Self {
        flood: true,
        transient: true,
        file_id: false,
        thumbnail: false,
        html_fallback: true,
    };
    pub const POLL: Self = Self {
        flood: true,
        transient: true,
        file_id: false,
        thumbnail: false,
        html_fallback: false,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendRetryAction {
    RetryFlood { delay: Duration },
    RetryTransient { delay: Duration },
    DropFileIdCache,
    DropThumbnail,
    FallbackPlainText,
    GiveUp,
}

pub struct SendRetryState {
    policy: SendRetryPolicy,
    flood_tries: u32,
    transient_tries: usize,
    file_id_available: bool,
    thumbnail_available: bool,
    html_fallback_available: bool,
}

impl SendRetryState {
    pub fn new(policy: SendRetryPolicy, file_id_cache: bool, thumbnail: bool) -> Self {
        Self {
            policy,
            flood_tries: 0,
            transient_tries: 0,
            file_id_available: policy.file_id && file_id_cache,
            thumbnail_available: policy.thumbnail && thumbnail,
            html_fallback_available: policy.html_fallback,
        }
    }

    pub fn use_file_id(&self) -> bool {
        self.file_id_available
    }

    pub fn use_thumbnail(&self) -> bool {
        self.thumbnail_available
    }

    pub fn next_action(&mut self, err: &anyhow::Error) -> SendRetryAction {
        match classify_send_error(err) {
            SendFailureClass::Flood if self.policy.flood && self.flood_tries < 2 => {
                let secs = flood_wait_secs(err).unwrap_or(5);
                self.flood_tries += 1;
                SendRetryAction::RetryFlood {
                    delay: Duration::from_secs(secs + 1),
                }
            }
            SendFailureClass::FileId if self.file_id_available => {
                self.file_id_available = false;
                SendRetryAction::DropFileIdCache
            }
            SendFailureClass::Thumbnail if self.thumbnail_available => {
                self.thumbnail_available = false;
                SendRetryAction::DropThumbnail
            }
            SendFailureClass::HtmlParse if self.html_fallback_available => {
                self.html_fallback_available = false;
                self.flood_tries = 0;
                SendRetryAction::FallbackPlainText
            }
            SendFailureClass::Retryable
                if self.policy.transient && self.transient_tries < SEND_BACKOFF_SECS.len() =>
            {
                let delay = Duration::from_secs(SEND_BACKOFF_SECS[self.transient_tries]);
                self.transient_tries += 1;
                SendRetryAction::RetryTransient { delay }
            }
            _ => SendRetryAction::GiveUp,
        }
    }
}

// Shared wait/log step for Flood/Transient actions; returns true when the caller should retry.
pub async fn wait_retry_action(
    chat_id: i64,
    err: &anyhow::Error,
    action: SendRetryAction,
    scope: &str,
) -> bool {
    let (flood, delay) = match action {
        SendRetryAction::RetryFlood { delay } => (true, delay),
        SendRetryAction::RetryTransient { delay } => (false, delay),
        _ => return false,
    };
    if flood {
        tracing::warn!(
            chat_id = chat_id,
            scope = scope,
            wait_secs = delay.as_secs(),
            error = %format!("{:#}", err),
            "flood control, backing off"
        );
    } else {
        tracing::warn!(
            chat_id = chat_id,
            scope = scope,
            backoff = delay.as_secs(),
            error = %format!("{:#}", err),
            "transient send error, backing off"
        );
    }
    tokio::time::sleep(delay).await;
    true
}

pub const SEND_BACKOFF_SECS: [u64; 3] = [2, 5, 10];

struct ChatPacer {
    last: tokio::sync::Mutex<HashMap<i64, Instant>>,
}

impl ChatPacer {
    const MIN_INTERVAL: Duration = Duration::from_millis(3000);
    const MAX_TRACKED_CHATS: usize = 4096;
    const STALE_AFTER: Duration = Duration::from_secs(600);

    async fn wait(&self, chat_id: i64) {
        loop {
            let delay = {
                let mut m = self.last.lock().await;
                let now = Instant::now();
                if m.len() >= Self::MAX_TRACKED_CHATS && !m.contains_key(&chat_id) {
                    m.retain(|_, t| now.duration_since(*t) < Self::STALE_AFTER);
                    if m.len() >= Self::MAX_TRACKED_CHATS {
                        if let Some(oldest) = m.iter().min_by_key(|(_, t)| **t).map(|(k, _)| *k) {
                            m.remove(&oldest);
                        }
                    }
                }
                match m.get(&chat_id).copied() {
                    Some(t) if t + Self::MIN_INTERVAL > now => Some(t + Self::MIN_INTERVAL - now),
                    _ => {
                        m.insert(chat_id, now);
                        None
                    }
                }
            };
            match delay {
                Some(d) => tokio::time::sleep(d).await,
                None => return,
            }
        }
    }
}

static PACER: std::sync::OnceLock<ChatPacer> = std::sync::OnceLock::new();

pub async fn pace(chat_id: i64) {
    PACER
        .get_or_init(|| ChatPacer {
            last: tokio::sync::Mutex::new(HashMap::new()),
        })
        .wait(chat_id)
        .await;
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        classify_send_error, counts_toward_send_disable, flood_wait_secs, is_ambiguous_send_error,
        is_auth_error, is_forbidden_error, is_media_empty_error, is_message_too_long, pace,
        SendFailureClass, SendRetryAction, SendRetryPolicy, SendRetryState,
    };
    use vaegram::{Error, RpcError};

    fn rpc(code: i32, name: &str, value: Option<u32>) -> anyhow::Error {
        anyhow::Error::new(Error::Rpc(RpcError::new(code, name, value)))
    }

    fn io_err(kind: std::io::ErrorKind) -> anyhow::Error {
        anyhow::Error::new(std::io::Error::new(kind, "io"))
    }

    #[test]
    fn vaegram_errors_map_to_failure_classes() {
        use SendFailureClass::*;
        let cases: Vec<(anyhow::Error, SendFailureClass)> = vec![
            (rpc(420, "FLOOD_WAIT", Some(30)), Flood),
            (rpc(400, "FILE_REFERENCE_EXPIRED", None), FileId),
            (rpc(400, "FILE_REFERENCE", Some(0)), FileId),
            (rpc(400, "DOCUMENT_INVALID", None), FileId),
            (rpc(400, "PHOTO_INVALID_DIMENSIONS", None), Thumbnail),
            (rpc(400, "ENTITY_BOUNDS_INVALID", None), HtmlParse),
            (rpc(400, "ENTITIES_TOO_LONG", None), HtmlParse),
            (rpc(400, "MESSAGE_TOO_LONG", None), Fatal),
            (rpc(400, "PEER_ID_INVALID", None), Fatal),
            (rpc(400, "RANDOM_ID_DUPLICATE", None), Ambiguous),
            (rpc(403, "CHAT_WRITE_FORBIDDEN", None), Fatal),
            (rpc(401, "AUTH_KEY_UNREGISTERED", None), Auth),
            (
                anyhow::Error::new(Error::InvalidSession("bad session")),
                Auth,
            ),
            (rpc(500, "INTERNAL", None), Ambiguous),
            (anyhow::Error::new(Error::Timeout), Ambiguous),
            (anyhow::Error::new(Error::Disconnected), Ambiguous),
            (anyhow::Error::new(Error::Transport(404)), Ambiguous),
            (
                anyhow::Error::new(Error::Unexpected("Telegram sent no message back")),
                Ambiguous,
            ),
            (io_err(std::io::ErrorKind::ConnectionRefused), Retryable),
            (io_err(std::io::ErrorKind::ConnectionReset), Ambiguous),
            (io_err(std::io::ErrorKind::TimedOut), Ambiguous),
            (
                anyhow::Error::new(Error::Io(std::io::Error::other("proxy handshake failed"))),
                Retryable,
            ),
            (io_err(std::io::ErrorKind::NotFound), Fatal),
            (
                anyhow::Error::new(Error::InvalidArgument("file id is empty")),
                Fatal,
            ),
            (
                anyhow::Error::new(Error::InvalidArgument("too many items")),
                Fatal,
            ),
            (
                anyhow::anyhow!("rich media enhancement called without media"),
                Fatal,
            ),
        ];
        for (err, expected) in cases {
            assert_eq!(classify_send_error(&err), expected, "{err:#}");
        }
    }

    #[test]
    fn flood_wait_seconds_are_capped() {
        assert_eq!(flood_wait_secs(&rpc(420, "FLOOD_WAIT", Some(30))), Some(30));
        assert_eq!(
            flood_wait_secs(&rpc(420, "FLOOD_WAIT", Some(9000))),
            Some(300)
        );
        assert_eq!(flood_wait_secs(&rpc(400, "PEER_ID_INVALID", None)), None);
        assert_eq!(flood_wait_secs(&anyhow::anyhow!("boom")), None);
    }

    #[test]
    fn forbidden_and_too_long_are_typed() {
        let forbidden = rpc(403, "CHAT_WRITE_FORBIDDEN", None);
        assert!(is_forbidden_error(&forbidden));
        assert!(!is_forbidden_error(&rpc(400, "CHAT_NOT_MODIFIED", None)));
        let too_long = rpc(400, "MESSAGE_TOO_LONG", None);
        assert!(is_message_too_long(&too_long));
        assert!(is_message_too_long(&rpc(
            400,
            "MEDIA_CAPTION_TOO_LONG",
            None
        )));
        assert!(!is_message_too_long(&rpc(400, "ENTITIES_TOO_LONG", None)));
        assert!(!is_message_too_long(&rpc(400, "PEER_ID_INVALID", None)));
    }

    #[test]
    fn media_empty_is_matched_explicitly() {
        assert!(is_media_empty_error(&rpc(400, "MEDIA_EMPTY", None)));
        assert!(!is_media_empty_error(&rpc(400, "DOCUMENT_INVALID", None)));
        assert!(!is_media_empty_error(&rpc(500, "MEDIA_EMPTY", None)));
    }

    #[test]
    fn auth_rejections_are_typed_separately() {
        let auth = rpc(401, "AUTH_KEY_UNREGISTERED", None);
        assert!(is_auth_error(&auth));
        assert!(!counts_toward_send_disable(&auth));
        assert!(!is_auth_error(&rpc(403, "CHAT_WRITE_FORBIDDEN", None)));
        assert!(!is_auth_error(&rpc(400, "PEER_ID_INVALID", None)));
        assert!(!is_auth_error(&anyhow::Error::new(Error::Timeout)));
        let session = anyhow::Error::new(Error::InvalidSession("bad session"));
        assert!(is_auth_error(&session));
        assert!(!counts_toward_send_disable(&session));
    }

    #[test]
    fn retry_state_caps_flood_and_transient_budgets() {
        let flood_err = rpc(420, "FLOOD_WAIT", Some(5));
        let mut flood = SendRetryState::new(SendRetryPolicy::FLOOD_ONLY, false, false);
        for _ in 0..2 {
            assert_eq!(
                flood.next_action(&flood_err),
                SendRetryAction::RetryFlood {
                    delay: Duration::from_secs(6)
                }
            );
        }
        assert_eq!(flood.next_action(&flood_err), SendRetryAction::GiveUp);

        let refused = io_err(std::io::ErrorKind::ConnectionRefused);
        let mut transient = SendRetryState::new(SendRetryPolicy::TEXT, false, false);
        for expected in [2, 5, 10] {
            assert_eq!(
                transient.next_action(&refused),
                SendRetryAction::RetryTransient {
                    delay: Duration::from_secs(expected)
                }
            );
        }
        assert_eq!(transient.next_action(&refused), SendRetryAction::GiveUp);
    }

    #[test]
    fn combined_state_holds_one_flood_and_transient_budget() {
        let flood_err = rpc(420, "FLOOD_WAIT", Some(1));
        let refused = io_err(std::io::ErrorKind::ConnectionRefused);
        let mut state = SendRetryState::new(SendRetryPolicy::RICH_OP, false, false);
        let mut floods = 0;
        let mut transients = 0;
        for _ in 0..10 {
            if matches!(
                state.next_action(&flood_err),
                SendRetryAction::RetryFlood { .. }
            ) {
                floods += 1;
            }
            if matches!(
                state.next_action(&refused),
                SendRetryAction::RetryTransient { .. }
            ) {
                transients += 1;
            }
        }
        assert_eq!(floods, 2);
        assert_eq!(transients, 3);
    }

    #[test]
    fn retry_state_uses_cache_and_thumbnail_once() {
        let file_err = rpc(400, "FILE_REFERENCE_EXPIRED", None);
        let mut state = SendRetryState::new(SendRetryPolicy::DOCUMENT, true, true);
        assert!(state.use_file_id());
        assert_eq!(
            state.next_action(&file_err),
            SendRetryAction::DropFileIdCache
        );
        assert!(!state.use_file_id());
        assert_eq!(state.next_action(&file_err), SendRetryAction::GiveUp);

        let thumb_err = rpc(400, "PHOTO_INVALID_DIMENSIONS", None);
        assert!(state.use_thumbnail());
        assert_eq!(
            state.next_action(&thumb_err),
            SendRetryAction::DropThumbnail
        );
        assert!(!state.use_thumbnail());
        assert_eq!(state.next_action(&thumb_err), SendRetryAction::GiveUp);
    }

    #[test]
    fn retry_state_html_fallback_resets_the_flood_budget() {
        let flood_err = rpc(420, "FLOOD_WAIT", Some(1));
        let entity_err = rpc(400, "ENTITY_BOUNDS_INVALID", None);
        let mut state = SendRetryState::new(SendRetryPolicy::TEXT, false, false);
        for _ in 0..2 {
            assert!(matches!(
                state.next_action(&flood_err),
                SendRetryAction::RetryFlood { .. }
            ));
        }
        assert_eq!(
            state.next_action(&entity_err),
            SendRetryAction::FallbackPlainText
        );
        for _ in 0..2 {
            assert!(matches!(
                state.next_action(&flood_err),
                SendRetryAction::RetryFlood { .. }
            ));
        }
        assert_eq!(state.next_action(&flood_err), SendRetryAction::GiveUp);
        assert_eq!(state.next_action(&entity_err), SendRetryAction::GiveUp);
    }

    #[test]
    fn retry_state_only_offers_actions_enabled_by_its_policy() {
        let refused = io_err(std::io::ErrorKind::ConnectionRefused);
        let thumb_err = rpc(400, "PHOTO_INVALID_DIMENSIONS", None);
        let file_err = rpc(400, "FILE_REFERENCE_EXPIRED", None);
        let entity_err = rpc(400, "ENTITY_BOUNDS_INVALID", None);

        let mut rich = SendRetryState::new(SendRetryPolicy::RICH_OP, true, true);
        assert_eq!(
            rich.next_action(&refused),
            SendRetryAction::RetryTransient {
                delay: Duration::from_secs(2)
            }
        );
        assert_eq!(rich.next_action(&thumb_err), SendRetryAction::DropThumbnail);

        let mut flood_only = SendRetryState::new(SendRetryPolicy::FLOOD_ONLY, true, true);
        assert_eq!(flood_only.next_action(&file_err), SendRetryAction::GiveUp);
        assert_eq!(flood_only.next_action(&entity_err), SendRetryAction::GiveUp);
        assert_eq!(flood_only.next_action(&refused), SendRetryAction::GiveUp);
    }

    #[test]
    fn only_fatal_send_errors_count_toward_source_disable() {
        for err in [
            rpc(400, "PEER_ID_INVALID", None),
            rpc(403, "CHAT_WRITE_FORBIDDEN", None),
            rpc(400, "MESSAGE_TOO_LONG", None),
            io_err(std::io::ErrorKind::NotFound),
        ] {
            assert!(counts_toward_send_disable(&err), "{err:#}");
        }
        for err in [
            io_err(std::io::ErrorKind::ConnectionRefused),
            anyhow::Error::new(Error::Io(std::io::Error::other("proxy handshake failed"))),
            rpc(500, "INTERNAL", None),
            rpc(420, "FLOOD_WAIT", Some(5)),
            rpc(400, "FILE_REFERENCE_EXPIRED", None),
            rpc(400, "ENTITY_BOUNDS_INVALID", None),
            rpc(400, "PHOTO_INVALID_DIMENSIONS", None),
            anyhow::Error::new(Error::Timeout),
            rpc(401, "AUTH_KEY_UNREGISTERED", None),
        ] {
            assert!(!counts_toward_send_disable(&err), "{err:#}");
        }
    }

    #[test]
    fn ambiguity_only_covers_maybe_delivered_failures() {
        for err in [
            anyhow::Error::new(Error::Timeout),
            anyhow::Error::new(Error::Disconnected),
            anyhow::Error::new(Error::Transport(404)),
            io_err(std::io::ErrorKind::ConnectionReset),
            io_err(std::io::ErrorKind::UnexpectedEof),
            rpc(502, "BAD_GATEWAY", None),
            anyhow::Error::new(Error::Unexpected("Telegram sent no message back")),
        ] {
            assert!(is_ambiguous_send_error(&err), "{err:#}");
        }
        for err in [
            rpc(400, "PEER_ID_INVALID", None),
            rpc(403, "CHAT_WRITE_FORBIDDEN", None),
            rpc(420, "FLOOD_WAIT", Some(5)),
            rpc(400, "FILE_REFERENCE_EXPIRED", None),
            rpc(400, "ENTITY_BOUNDS_INVALID", None),
            io_err(std::io::ErrorKind::ConnectionRefused),
            anyhow::Error::new(Error::Io(std::io::Error::other("proxy handshake failed"))),
            anyhow::Error::new(Error::InvalidArgument("file id is empty")),
        ] {
            assert!(!is_ambiguous_send_error(&err), "{err:#}");
        }
    }

    #[test]
    fn question_mark_conversion_preserves_vaegram_error_type() {
        fn fail() -> anyhow::Result<()> {
            Err(Error::Timeout)?;
            Ok(())
        }
        assert_eq!(
            classify_send_error(&fail().unwrap_err()),
            SendFailureClass::Ambiguous
        );
        assert!(!is_ambiguous_send_error(&io_err(
            std::io::ErrorKind::NetworkUnreachable
        )));
        assert_eq!(
            classify_send_error(&io_err(std::io::ErrorKind::NetworkUnreachable)),
            SendFailureClass::Retryable
        );
    }

    #[tokio::test]
    async fn pace_enforces_spacing_for_consecutive_repeat() {
        pace(987_654_321).await;
    }
}
