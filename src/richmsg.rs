//! Rich message sending (MTProto sendMessage with InputRichMessage).
use std::path::{Path, PathBuf};

use vaegram::raw::{base, functions, types};
use vaegram::types::{Message, Upload};
use vaegram::Client;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RichSendStage {
    Prepare,
    Send,
}

#[derive(Debug)]
pub struct RichSendError {
    stage: RichSendStage,
    source: anyhow::Error,
}

impl RichSendError {
    pub fn prepare(source: anyhow::Error) -> Self {
        Self {
            stage: RichSendStage::Prepare,
            source,
        }
    }

    pub fn send(source: anyhow::Error) -> Self {
        Self {
            stage: RichSendStage::Send,
            source,
        }
    }

    pub fn stage(&self) -> RichSendStage {
        self.stage
    }

    pub fn source(&self) -> &anyhow::Error {
        &self.source
    }

    // A failure before messages.SendMessage is always undelivered, even when the inner error class is ambiguous.
    pub fn is_ambiguous_failure(&self) -> bool {
        self.stage == RichSendStage::Send
            && crate::sendpolicy::is_ambiguous_send_error(&self.source)
    }
}

impl std::fmt::Display for RichSendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.source)
    }
}

impl std::error::Error for RichSendError {}

static RICH_UNSUPPORTED_UNTIL_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn is_unsupported() -> bool {
    now_ms() < RICH_UNSUPPORTED_UNTIL_MS.load(std::sync::atomic::Ordering::Relaxed)
}

fn is_unsupported_error(err: &anyhow::Error) -> bool {
    matches!(
        err.downcast_ref::<vaegram::Error>(),
        Some(vaegram::Error::Rpc(rpc)) if rpc.name == "RICH_MESSAGE_UNSUPPORTED"
    )
}

pub fn note_send_error(err: &anyhow::Error) {
    if !is_unsupported_error(err) {
        return;
    }
    let now = now_ms();
    let until = now.saturating_add(24 * 3600 * 1000);
    let previous = RICH_UNSUPPORTED_UNTIL_MS.swap(until, std::sync::atomic::Ordering::Relaxed);
    if previous <= now {
        tracing::warn!(
            error = %format!("{:#}", err),
            cooldown_secs = 24 * 3600,
            "rich messages unsupported; temporarily disabling the rich path"
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RichMediaKind {
    Photo,
    Video,
    Document,
}

#[derive(Debug, Clone)]
pub struct RichMedia {
    pub id: String,
    pub kind: RichMediaKind,
    pub path: PathBuf,
    pub filename: String,
    pub thumbnail: Option<PathBuf>,
    pub width: u32,
    pub height: u32,
    pub duration: Option<u32>,
    pub disable_content_type_detection: bool,
}

fn random_i64() -> i64 {
    let uuid = uuid::Uuid::new_v4();
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&uuid.as_bytes()[..8]);
    i64::from_le_bytes(bytes)
}

fn mime_for_name(name: &str, kind: RichMediaKind) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "svg" => "image/svg+xml",
        "heic" => "image/heic",
        "avif" => "image/avif",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "3gp" => "video/3gpp",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "ogg" | "oga" => "audio/ogg",
        "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "rar" => "application/vnd.rar",
        "7z" => "application/x-7z-compressed",
        "gz" => "application/gzip",
        "tar" => "application/x-tar",
        "txt" => "text/plain",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "json" => "application/json",
        "xml" => "application/xml",
        _ => match kind {
            RichMediaKind::Photo => "image/jpeg",
            RichMediaKind::Video => "video/mp4",
            RichMediaKind::Document => "application/octet-stream",
        },
    }
}

async fn upload_rich_file(bot: &Client, path: &Path) -> anyhow::Result<base::InputFile> {
    let file = tokio::fs::File::open(path).await?;
    let size = file.metadata().await?.len();
    let name = crate::media::logical_file_name(path);
    let uploaded = bot.upload_stream(file, size, &name).await?;
    Ok(uploaded.into_raw())
}

async fn upload_rich_photo(bot: &Client, path: &Path) -> anyhow::Result<base::InputFile> {
    let (name, bytes) = crate::media::read_photo_upload(path).await?;
    let uploaded = bot.upload_file(Upload::bytes(&name, &bytes)).await?;
    Ok(uploaded.into_raw())
}

async fn build_rich_file(
    bot: &Client,
    peer: &base::InputPeer,
    item: &RichMedia,
) -> anyhow::Result<base::InputRichFile> {
    match item.kind {
        RichMediaKind::Photo => {
            let file = upload_rich_photo(bot, &item.path).await?;
            let media = base::InputMedia::InputMediaUploadedPhoto(Box::new(
                types::InputMediaUploadedPhoto {
                    spoiler: false,
                    live_photo: false,
                    file,
                    stickers: None,
                    ttl_seconds: None,
                    video: None,
                },
            ));
            let stored = bot
                .invoke(&functions::messages::UploadMedia {
                    business_connection_id: None,
                    peer: peer.clone(),
                    media,
                })
                .await?;
            let base::MessageMedia::MessageMediaPhoto(photo_media) = stored else {
                anyhow::bail!("uploadMedia returned no photo for rich media {}", item.id);
            };
            let Some(base::Photo::Photo(photo)) = photo_media.photo else {
                anyhow::bail!("uploadMedia returned no photo for rich media {}", item.id);
            };
            let input_photo = base::InputPhoto::InputPhoto(Box::new(types::InputPhoto {
                id: photo.id,
                access_hash: photo.access_hash,
                file_reference: photo.file_reference,
            }));
            Ok(base::InputRichFile::InputRichFilePhoto(Box::new(
                types::InputRichFilePhoto {
                    id: item.id.clone(),
                    photo: input_photo,
                },
            )))
        }
        RichMediaKind::Video | RichMediaKind::Document => {
            let file = upload_rich_file(bot, &item.path).await?;
            let thumb = match &item.thumbnail {
                Some(thumb_path) => Some(upload_rich_file(bot, thumb_path).await?),
                None => None,
            };
            let mut attributes = Vec::new();
            if item.kind == RichMediaKind::Video {
                attributes.push(base::DocumentAttribute::DocumentAttributeVideo(Box::new(
                    types::DocumentAttributeVideo {
                        round_message: false,
                        supports_streaming: true,
                        nosound: false,
                        duration: f64::from(crate::media::clamp_duration(
                            item.duration.unwrap_or(0),
                        )),
                        w: item.width.min(i32::MAX as u32) as i32,
                        h: item.height.min(i32::MAX as u32) as i32,
                        preload_prefix_size: None,
                        video_start_ts: None,
                        video_codec: None,
                        display_metadata: None,
                    },
                )));
            }
            attributes.push(base::DocumentAttribute::DocumentAttributeFilename(
                Box::new(types::DocumentAttributeFilename {
                    file_name: item.filename.clone(),
                }),
            ));
            let media = base::InputMedia::InputMediaUploadedDocument(Box::new(
                types::InputMediaUploadedDocument {
                    nosound_video: false,
                    force_file: item.disable_content_type_detection,
                    spoiler: false,
                    file,
                    thumb,
                    mime_type: mime_for_name(&item.filename, item.kind).into(),
                    attributes,
                    stickers: None,
                    video_cover: None,
                    video_timestamp: None,
                    ttl_seconds: None,
                },
            ));
            let stored = bot
                .invoke(&functions::messages::UploadMedia {
                    business_connection_id: None,
                    peer: peer.clone(),
                    media,
                })
                .await?;
            let base::MessageMedia::MessageMediaDocument(doc_media) = stored else {
                anyhow::bail!(
                    "uploadMedia returned no document for rich media {}",
                    item.id
                );
            };
            let Some(base::Document::Document(document)) = doc_media.document else {
                anyhow::bail!(
                    "uploadMedia returned no document for rich media {}",
                    item.id
                );
            };
            let input_document =
                base::InputDocument::InputDocument(Box::new(types::InputDocument {
                    id: document.id,
                    access_hash: document.access_hash,
                    file_reference: document.file_reference,
                }));
            Ok(base::InputRichFile::InputRichFileDocument(Box::new(
                types::InputRichFileDocument {
                    id: item.id.clone(),
                    document: input_document,
                },
            )))
        }
    }
}

pub async fn send_rich_message(
    bot: &Client,
    chat_id: i64,
    html: String,
    media: Vec<RichMedia>,
) -> Result<Message, RichSendError> {
    if html.trim().is_empty() && media.is_empty() {
        return Err(RichSendError::prepare(anyhow::anyhow!(
            "empty rich message"
        )));
    }
    let peer = bot
        .resolve_peer(chat_id)
        .await
        .map_err(|e| RichSendError::prepare(anyhow::Error::new(e)))?;
    let files = if media.is_empty() {
        None
    } else {
        let mut files = Vec::with_capacity(media.len());
        for item in &media {
            files.push(
                build_rich_file(bot, &peer, item)
                    .await
                    .map_err(RichSendError::prepare)?,
            );
        }
        Some(files)
    };
    let rich = types::InputRichMessageHTML {
        rtl: false,
        noautolink: false,
        html,
        files,
    };
    let request = functions::messages::SendMessage {
        no_webpage: false,
        silent: false,
        background: false,
        clear_draft: false,
        noforwards: false,
        update_stickersets_order: false,
        invert_media: false,
        allow_paid_floodskip: false,
        peer,
        reply_to: None,
        message: String::new(),
        random_id: random_i64(),
        reply_markup: None,
        entities: None,
        schedule_date: None,
        schedule_repeat_period: None,
        send_as: None,
        quick_reply_shortcut: None,
        effect: None,
        allow_paid_stars: None,
        suggested_post: None,
        rich_message: Some(base::InputRichMessage::InputRichMessageHTML(Box::new(rich))),
    };
    let updates = bot
        .invoke(&request)
        .await
        .map_err(|e| RichSendError::send(anyhow::Error::new(e)))?;
    let sent = types::Message::new(0, vaegram::utils::get_peer(chat_id), 0, String::new());
    let message = Message::from_updates(bot, updates, sent)
        .map_err(|e| RichSendError::send(anyhow::Error::new(e)))?;
    Ok(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_stage_failure_is_never_ambiguous() {
        assert!(
            !RichSendError::prepare(anyhow::Error::new(vaegram::Error::Timeout))
                .is_ambiguous_failure()
        );
        assert!(
            RichSendError::send(anyhow::Error::new(vaegram::Error::Timeout)).is_ambiguous_failure()
        );
        let unexpected =
            || anyhow::Error::new(vaegram::Error::Unexpected("Telegram sent no message back"));
        assert!(!RichSendError::prepare(unexpected()).is_ambiguous_failure());
        assert!(RichSendError::send(unexpected()).is_ambiguous_failure());
    }

    #[test]
    fn only_rich_message_unsupported_triggers_the_cooldown() {
        let unsupported = anyhow::Error::new(vaegram::Error::Rpc(vaegram::RpcError::new(
            400,
            "RICH_MESSAGE_UNSUPPORTED",
            None,
        )));
        assert!(is_unsupported_error(&unsupported));
        let forbidden = anyhow::Error::new(vaegram::Error::Rpc(vaegram::RpcError::new(
            403,
            "CHAT_WRITE_FORBIDDEN",
            None,
        )));
        assert!(!is_unsupported_error(&forbidden));
        assert!(!is_unsupported_error(&anyhow::anyhow!("boom")));
    }

    #[test]
    fn mime_lookup_covers_common_rich_media_names() {
        assert_eq!(
            mime_for_name("photo.JPG", RichMediaKind::Photo),
            "image/jpeg"
        );
        assert_eq!(mime_for_name("clip.mp4", RichMediaKind::Video), "video/mp4");
        assert_eq!(
            mime_for_name("report.pdf", RichMediaKind::Document),
            "application/pdf"
        );
        assert_eq!(
            mime_for_name("blob", RichMediaKind::Document),
            "application/octet-stream"
        );
    }

    #[tokio::test]
    async fn empty_rich_message_is_rejected_before_any_network_call() {
        let (client, _recorder) = vaegram::Client::recording();
        let err = send_rich_message(&client, 42, "   ".to_string(), Vec::new())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("empty rich message"));
        assert!(!err.is_ambiguous_failure());
        assert_eq!(err.stage(), RichSendStage::Prepare);
    }

    #[test]
    fn prepare_stage_timeout_is_not_ambiguous_but_send_stage_is() {
        let timeout = || anyhow::Error::new(vaegram::Error::Timeout);
        assert!(!RichSendError::prepare(timeout()).is_ambiguous_failure());
        assert!(RichSendError::send(timeout()).is_ambiguous_failure());
        let fatal = || {
            anyhow::Error::new(vaegram::Error::Rpc(vaegram::RpcError::new(
                400,
                "PEER_ID_INVALID",
                None,
            )))
        };
        assert!(!RichSendError::send(fatal()).is_ambiguous_failure());
        assert!(!RichSendError::prepare(fatal()).is_ambiguous_failure());
    }
}
