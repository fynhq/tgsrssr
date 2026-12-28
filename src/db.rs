//! SQLite setup, schema helpers and shared row/setting types.
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::SqlitePool;
use std::path::{Path, PathBuf};
use std::time::Duration;

mod outbox;
mod sent;
mod settings;

pub use outbox::*;
pub use sent::*;
pub use settings::*;
mod chats;
mod configs;
mod filters;
mod subs;

pub use chats::*;
pub use configs::*;
pub use filters::*;
pub use subs::*;

pub type Db = SqlitePool;

// Shared settings SQL fragments (single owner for key/value statement shapes).
pub(crate) const SQL_DELETE_SETTING: &str = "DELETE FROM settings WHERE key = ?";
pub(crate) const SQL_DELETE_SETTINGS_PREFIX: &str = "DELETE FROM settings WHERE instr(key, ?) = 1";
pub(crate) const SQL_SETTINGS_UPSERT: &str = r#"INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, datetime('now'))
           ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = datetime('now')"#;

pub(crate) async fn delete_setting_keys_conn(
    conn: &mut sqlx::SqliteConnection,
    keys: &[String],
) -> anyhow::Result<()> {
    for key in keys {
        sqlx::query(SQL_DELETE_SETTING)
            .bind(key)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

pub(crate) async fn delete_settings_prefix_conn(
    conn: &mut sqlx::SqliteConnection,
    prefix: &str,
) -> anyhow::Result<()> {
    sqlx::query(SQL_DELETE_SETTINGS_PREFIX)
        .bind(prefix)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

// Read-then-write transactions need the write lock up front; a deferred BEGIN fails instantly with
// SQLITE_BUSY_SNAPSHOT in WAL mode when another connection commits between the read and the write.
pub(crate) async fn begin_write(
    db: &Db,
) -> Result<sqlx::Transaction<'static, sqlx::Sqlite>, sqlx::Error> {
    db.begin_with("BEGIN IMMEDIATE").await
}

pub(crate) fn push_delivery_owner_filter(
    qb: &mut sqlx::QueryBuilder<sqlx::Sqlite>,
    alias: &str,
    owner_ids: &[i64],
) {
    qb.push(format!("({alias}.added_by IS NULL"));
    if !owner_ids.is_empty() {
        qb.push(format!(" OR {alias}.added_by IN ("));
        {
            let mut separated = qb.separated(", ");
            for id in owner_ids {
                separated.push_bind(id.to_string());
            }
        }
        qb.push(")");
    }
    qb.push(")");
}

pub mod setting_key {
    pub const COOKIE_PREFIX: &str = "cookie:";
    pub const COOKIE_EXPIRED_NOTIFIED_PREFIX: &str = "cookie_expired_notified:";
    pub const PLATFORM_HEALTH_PREFIX: &str = "platform_health:";
    pub const PLATFORM_STREAK_PREFIX: &str = "platform_streak:";
    pub const PLATFORM_COOLDOWN_PREFIX: &str = "platform_cooldown:";
    pub const MEDIA_DL_FAIL_PREFIX: &str = "media_dl_fail:";
    pub const AUTO_DISABLE_NOTIFIED_PREFIX: &str = "auto_disable_notified:";
    pub const STALE_ZERO_PREFIX: &str = "stale_zero:";
    pub const OUTBOX_MEDIA_LOST_PREFIX: &str = "outbox_media_lost:";
    pub const SEND_FAIL_PREFIX: &str = "send_fail:";
    pub const MIGRATION_TELEGRAM_ENTRY_IDS_V1: &str = "migration:telegram_entry_ids_v1";

    pub fn chat_prefix(prefix: &str, chat_id: &str) -> String {
        format!("{prefix}{chat_id}:")
    }
    pub fn lang(user_id: i64) -> String {
        format!("lang:{user_id}")
    }
    pub fn cookie(platform: &str) -> String {
        format!("{}{}", COOKIE_PREFIX, platform)
    }
    pub fn cookie_expired_notified(platform: &str) -> String {
        format!("{}{}", COOKIE_EXPIRED_NOTIFIED_PREFIX, platform)
    }
    pub fn platform_health(platform: &str) -> String {
        format!("{}{}", PLATFORM_HEALTH_PREFIX, platform)
    }
    pub fn platform_streak(platform: &str) -> String {
        format!("{}{}", PLATFORM_STREAK_PREFIX, platform)
    }
    pub fn platform_cooldown(platform: &str) -> String {
        format!("{}{}", PLATFORM_COOLDOWN_PREFIX, platform)
    }
    pub fn media_dl_fail_prefix(chat_id: &str, feed_url: &str) -> String {
        format!(
            "{}{}:{}:{}:",
            MEDIA_DL_FAIL_PREFIX,
            chat_id,
            feed_url.chars().count(),
            feed_url
        )
    }
    pub fn media_dl_fail(chat_id: &str, feed_url: &str, entry_id: &str) -> String {
        format!("{}{}", media_dl_fail_prefix(chat_id, feed_url), entry_id)
    }
    pub fn auto_disable_notified(chat_id: &str, feed_url: &str) -> String {
        format!(
            "{}{}",
            chat_prefix(AUTO_DISABLE_NOTIFIED_PREFIX, chat_id),
            feed_url
        )
    }
    pub fn stale_zero(chat_id: &str, feed_url: &str) -> String {
        format!("{}{}", chat_prefix(STALE_ZERO_PREFIX, chat_id), feed_url)
    }
    pub fn outbox_media_lost(outbox_id: i64) -> String {
        format!("{}{}", OUTBOX_MEDIA_LOST_PREFIX, outbox_id)
    }
    pub fn send_fail(chat_id: &str, feed_url: &str) -> String {
        format!("{}{}", chat_prefix(SEND_FAIL_PREFIX, chat_id), feed_url)
    }
}

pub const DEFAULT_INTERVAL_MINUTES: i64 = 30;
pub const DEFAULT_CONTENT_MODE: &str = "title_link";
pub const DEFAULT_SOURCE_DISPLAY: &str = "source";
pub const DEFAULT_CAPTION_ABOVE_MEDIA: i64 = 0;
pub const DEFAULT_LINK_PREVIEW: i64 = 1;
pub const MAX_INTERVAL_MINUTES: i64 = 1440;

fn effective_config_columns() -> String {
    format!(
        "COALESCE(f.interval_minutes, c.interval_minutes, {}) AS interval_minutes, \
         COALESCE(f.content_mode, c.content_mode, '{}') AS content_mode, \
         COALESCE(f.source_display, c.source_display, '{}') AS source_display, \
         COALESCE(f.caption_above_media, c.caption_above_media, {}) AS caption_above_media, \
         COALESCE(f.link_preview, c.link_preview, {}) AS link_preview, \
         f.interval_minutes IS NOT NULL AS iv_overridden, \
         f.content_mode IS NOT NULL AS cm_overridden, \
         f.source_display IS NOT NULL AS sd_overridden, \
         f.caption_above_media IS NOT NULL AS cp_overridden, \
         f.link_preview IS NOT NULL AS lp_overridden",
        DEFAULT_INTERVAL_MINUTES,
        DEFAULT_CONTENT_MODE,
        DEFAULT_SOURCE_DISPLAY,
        DEFAULT_CAPTION_ABOVE_MEDIA,
        DEFAULT_LINK_PREVIEW
    )
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ChatRow {
    pub chat_id: String,
    pub title: Option<String>,
    pub username: Option<String>,
    pub added_by: Option<String>,
    pub enabled: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SubRow {
    pub id: i64,
    pub chat_id: String,
    pub feed_url: String,
    pub feed_title: Option<String>,
    pub title_overridden: i64,
    pub original_title: Option<String>,
    pub active: i64,
    pub http_etag: Option<String>,
    pub http_last_modified: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ChatConfigRow {
    pub interval_minutes: i64,
    pub content_mode: String,
    pub source_display: String,
    pub caption_above_media: i64,
    pub link_preview: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct EffectiveConfig {
    pub chat_id: String,
    pub feed_url: String,
    pub interval_minutes: i64,
    pub content_mode: String,
    pub source_display: String,
    pub caption_above_media: bool,
    pub link_preview: bool,
    pub cp_overridden: bool,
    pub iv_overridden: bool,
    pub cm_overridden: bool,
    pub sd_overridden: bool,
    pub lp_overridden: bool,
}

pub(crate) fn restrict_permissions(path: &Path, is_dir: bool) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if is_dir { 0o700 } else { 0o600 };
        match std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)) {
            Ok(()) => {}
            Err(e) => tracing::warn!(
                path = %path.display(),
                mode = format!("{:o}", mode),
                error = %e,
                "failed to restrict data path permissions"
            ),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path, is_dir);
    }
}

pub async fn normalize_telegram_entry_ids(db: &Db) -> anyhow::Result<u64> {
    if get_setting(db, setting_key::MIGRATION_TELEGRAM_ENTRY_IDS_V1)
        .await?
        .is_some()
    {
        return Ok(0);
    }
    let mut moved = 0u64;
    for table in ["sent_entries", "outbox", "sent_messages"] {
        let update = format!(
            "UPDATE OR IGNORE {table}
             SET entry_id = substr(entry_id, instr(entry_id, '/') + 1)
             WHERE (feed_url LIKE 'https://t.me/%' OR feed_url LIKE 'http://t.me/%')
               AND instr(entry_id, '/') > 0"
        );
        let res = sqlx::query(sqlx::AssertSqlSafe(update)).execute(db).await?;
        moved += res.rows_affected();
        let cleanup = format!(
            "DELETE FROM {table}
             WHERE (feed_url LIKE 'https://t.me/%' OR feed_url LIKE 'http://t.me/%')
               AND instr(entry_id, '/') > 0"
        );
        sqlx::query(sqlx::AssertSqlSafe(cleanup))
            .execute(db)
            .await?;
    }
    set_setting(db, setting_key::MIGRATION_TELEGRAM_ENTRY_IDS_V1, "1").await?;
    Ok(moved)
}

pub async fn connect(db_path: &Path) -> anyhow::Result<Db> {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)?;
        restrict_permissions(parent, true);
    }

    let options = SqliteConnectOptions::new()
        .filename(db_path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_secs(5))
        .pragma("journal_size_limit", "52428800")
        .pragma("cache_size", "-512")
        .pragma("temp_store", "1")
        .pragma("mmap_size", "0");

    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .idle_timeout(Some(Duration::from_secs(60)))
        .connect_with(options)
        .await?;

    sqlx::migrate!("./migrations").run(&pool).await?;

    restrict_permissions(db_path, false);
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{}", db_path.display(), suffix));
        if sidecar.exists() {
            restrict_permissions(&sidecar, false);
        }
    }

    Ok(pool)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_constants_match_sql_literals() {
        assert_eq!(DEFAULT_INTERVAL_MINUTES, 30);
        assert_eq!(DEFAULT_CONTENT_MODE, "title_link");
        assert_eq!(DEFAULT_SOURCE_DISPLAY, "source");
        assert_eq!(DEFAULT_CAPTION_ABOVE_MEDIA, 0);
        assert_eq!(DEFAULT_LINK_PREVIEW, 1);

        let cols = effective_config_columns();
        for (field, value) in [
            ("interval_minutes", "30"),
            ("content_mode", "'title_link'"),
            ("source_display", "'source'"),
            ("caption_above_media", "0"),
            ("link_preview", "1"),
        ] {
            let needle = format!("COALESCE(f.{field}, c.{field}, {value})");
            assert!(cols.contains(&needle), "missing SQL fallback: {needle}");
        }
    }

    #[test]
    fn filter_keywords_preparsed_match_single_shot() {
        let blacklist = FilterConfig {
            enabled: true,
            mode: "blacklist".into(),
            keywords: "foo, Bar，中文；third".into(),
        };
        assert_eq!(
            blacklist.keyword_list(),
            vec!["foo", "bar", "中文", "third"],
            "full-width comma/semicolon separators must be accepted"
        );
        let kws = blacklist.keyword_list();
        assert!(!blacklist.allows_title_with_keywords("a FOO b", &kws));
        assert!(blacklist.allows_title_with_keywords("baz", &kws));
        let whitelist = FilterConfig {
            enabled: true,
            mode: "whitelist".into(),
            keywords: "foo".into(),
        };
        let kws = whitelist.keyword_list();
        assert!(whitelist.allows_title_with_keywords("foo", &kws));
        assert!(!whitelist.allows_title_with_keywords("bar", &kws));
        assert!(FilterConfig::default().allows_title_with_keywords("anything", &[]));
    }

    async fn test_pool() -> Db {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn set_subscription_active_requires_matching_chat() {
        let pool = test_pool().await;
        let res = sqlx::query(
            "INSERT INTO subscriptions (chat_id, feed_url, active, auto_disabled) VALUES ('1', 'https://example.com/feed', 0, 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let sub_id = res.last_insert_rowid();

        assert!(!set_subscription_active(&pool, sub_id, "2", true)
            .await
            .unwrap());
        let state: (i64, i64) =
            sqlx::query_as("SELECT active, auto_disabled FROM subscriptions WHERE id = ?")
                .bind(sub_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(state, (0, 1));

        assert!(set_subscription_active(&pool, sub_id, "1", true)
            .await
            .unwrap());
        let state: (i64, i64) =
            sqlx::query_as("SELECT active, auto_disabled FROM subscriptions WHERE id = ?")
                .bind(sub_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(state, (1, 0));
    }

    #[tokio::test]
    async fn normalize_telegram_entry_ids_strips_channel_prefix() {
        let pool = test_pool().await;
        let feed = "https://t.me/chan";
        sqlx::query(
            "INSERT INTO sent_entries (chat_id, feed_url, entry_id) VALUES ('1', ?, 'chan/9')",
        )
        .bind(feed)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO outbox (chat_id, feed_url, entry_id, entry_json, next_retry_at, created_at)
             VALUES ('1', ?, 'chan/10', '{}', 0, 0)",
        )
        .bind(feed)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sent_messages (chat_id, message_id, feed_url, entry_id) VALUES ('1', 5, ?, 'chan/11')",
        )
        .bind(feed)
        .execute(&pool)
        .await
        .unwrap();

        assert_eq!(normalize_telegram_entry_ids(&pool).await.unwrap(), 3);
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT entry_id FROM sent_entries UNION ALL SELECT entry_id FROM outbox UNION ALL SELECT entry_id FROM sent_messages ORDER BY entry_id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(ids, vec!["10", "11", "9"]);
        assert_eq!(normalize_telegram_entry_ids(&pool).await.unwrap(), 0);
        sqlx::query(
            "INSERT INTO sent_entries (chat_id, feed_url, entry_id) VALUES ('1', ?, 'chan/12')",
        )
        .bind(feed)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(normalize_telegram_entry_ids(&pool).await.unwrap(), 0);
        let legacy: Option<String> =
            sqlx::query_scalar("SELECT entry_id FROM sent_entries WHERE entry_id = 'chan/12'")
                .fetch_optional(&pool)
                .await
                .unwrap();
        assert_eq!(
            legacy.as_deref(),
            Some("chan/12"),
            "completed migration marker must skip later scans"
        );
    }

    #[tokio::test]
    async fn get_setting_i64_defaults_missing_and_invalid_to_zero() {
        let pool = test_pool().await;
        assert_eq!(get_setting_i64(&pool, "missing").await.unwrap(), 0);
        set_setting(&pool, "bad", "abc").await.unwrap();
        assert_eq!(get_setting_i64(&pool, "bad").await.unwrap(), 0);
        set_setting(&pool, "good", "42").await.unwrap();
        assert_eq!(get_setting_i64(&pool, "good").await.unwrap(), 42);
    }

    #[tokio::test]
    async fn effective_config_keeps_feed_override_without_chat_row() {
        let pool = test_pool().await;
        sqlx::query(
            "INSERT INTO feed_configs (chat_id, feed_url, content_mode) VALUES ('1', 'https://example.com/feed', 'content_only')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let cfg = get_effective_config(&pool, "1", "https://example.com/feed")
            .await
            .unwrap();
        assert_eq!(cfg.content_mode, "content_only");
        assert!(cfg.cm_overridden);
        assert_eq!(cfg.interval_minutes, DEFAULT_INTERVAL_MINUTES);
        assert_eq!(cfg.source_display, DEFAULT_SOURCE_DISPLAY);
    }

    #[tokio::test]
    async fn effective_config_caption_override_and_clear() {
        let pool = test_pool().await;
        sqlx::query("INSERT INTO chat_configs (chat_id, caption_above_media) VALUES ('1', 0)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO feed_configs (chat_id, feed_url, caption_above_media) VALUES ('1', 'https://example.com/feed', 1)",
        )
        .execute(&pool)
        .await
        .unwrap();

        let cfg = get_effective_config(&pool, "1", "https://example.com/feed")
            .await
            .unwrap();
        assert!(cfg.caption_above_media);
        assert!(cfg.cp_overridden);

        set_feed_config_field(
            &pool,
            "1",
            "https://example.com/feed",
            "caption_above_media",
            Some("0"),
        )
        .await
        .unwrap();
        let cfg = get_effective_config(&pool, "1", "https://example.com/feed")
            .await
            .unwrap();
        assert!(!cfg.caption_above_media);
        assert!(cfg.cp_overridden);

        set_feed_config_field(
            &pool,
            "1",
            "https://example.com/feed",
            "caption_above_media",
            None,
        )
        .await
        .unwrap();
        let cfg = get_effective_config(&pool, "1", "https://example.com/feed")
            .await
            .unwrap();
        assert!(!cfg.caption_above_media);
        assert!(!cfg.cp_overridden);
    }

    #[tokio::test]
    async fn due_subscriptions_flatten_effective_config() {
        let pool = test_pool().await;
        sqlx::query("INSERT INTO chats (chat_id, chat_type, enabled) VALUES ('1', 'channel', 1)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO subscriptions (chat_id, feed_url) VALUES ('1', 'https://example.com/feed')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO feed_configs (chat_id, feed_url, interval_minutes, content_mode) VALUES ('1', 'https://example.com/feed', 5, 'content_only')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let (total, due) = get_due_subscriptions(&pool, &[7, 8]).await.unwrap();
        assert_eq!(total, 1);
        assert_eq!(due.len(), 1);
        let (sub, cfg) = &due[0];
        assert_eq!(sub.chat_id, "1");
        assert_eq!(cfg.feed_url, "https://example.com/feed");
        assert_eq!(cfg.interval_minutes, 5);
        assert_eq!(cfg.content_mode, "content_only");
        assert!(cfg.iv_overridden);
        assert!(cfg.cm_overridden);
        assert!(cfg.link_preview);
    }

    #[tokio::test]
    async fn set_chat_config_field_creates_row_with_defaults() {
        let pool = test_pool().await;
        set_chat_config_field(&pool, "1", "content_mode", "content_only")
            .await
            .unwrap();
        let cfg = get_chat_config(&pool, "1")
            .await
            .unwrap()
            .expect("row created");
        assert_eq!(cfg.interval_minutes, DEFAULT_INTERVAL_MINUTES);
        assert_eq!(cfg.content_mode, "content_only");
    }

    #[tokio::test]
    async fn atomic_settings_write_persists_all_entries() {
        let pool = test_pool().await;
        set_settings_atomic(
            &pool,
            &[("cookie:x", "a"), ("cookie_expired_notified:x", "0")],
        )
        .await
        .unwrap();
        assert_eq!(
            get_setting(&pool, "cookie:x").await.unwrap().as_deref(),
            Some("a")
        );
        assert_eq!(
            get_setting(&pool, "cookie_expired_notified:x")
                .await
                .unwrap()
                .as_deref(),
            Some("0")
        );
    }

    #[tokio::test]
    async fn guarded_feed_setting_requires_matching_subscription_generation() {
        let pool = test_pool().await;
        insert_chat(&pool, "1", "7", 1).await;
        insert_sub(&pool, "1", "https://example.com/feed", None).await;
        let sub_id: i64 = sqlx::query_scalar("SELECT id FROM subscriptions LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
        let key = setting_key::auto_disable_notified("1", "https://example.com/feed");
        assert!(set_feed_setting_guarded(
            &pool,
            &key,
            "1",
            sub_id,
            "1",
            "https://example.com/feed"
        )
        .await
        .unwrap());
        sqlx::query("UPDATE subscriptions SET active = 0 WHERE id = ?")
            .bind(sub_id)
            .execute(&pool)
            .await
            .unwrap();
        assert!(set_feed_setting_guarded(
            &pool,
            &key,
            "1",
            sub_id,
            "1",
            "https://example.com/feed"
        )
        .await
        .unwrap());
        assert!(!set_feed_setting_guarded(
            &pool,
            &key,
            "1",
            sub_id,
            "other-chat",
            "https://example.com/feed"
        )
        .await
        .unwrap());
        delete_subscription(&pool, sub_id).await.unwrap();
        assert!(!set_feed_setting_guarded(
            &pool,
            &key,
            "1",
            sub_id,
            "1",
            "https://example.com/feed"
        )
        .await
        .unwrap());
        insert_sub(&pool, "1", "https://example.com/feed", None).await;
        assert!(!set_feed_setting_guarded(
            &pool,
            &key,
            "1",
            sub_id,
            "1",
            "https://example.com/feed"
        )
        .await
        .unwrap());
    }

    #[tokio::test]
    async fn send_failure_bump_is_atomic_and_disable_rechecks_count() {
        let pool = test_pool().await;
        insert_chat(&pool, "1", "7", 1).await;
        insert_sub(&pool, "1", "https://example.com/feed", None).await;
        let sub_id: i64 = sqlx::query_scalar("SELECT id FROM subscriptions LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
        let key = setting_key::send_fail("1", "https://example.com/feed");
        for expected in [Some(1), Some(2), Some(3), Some(3)] {
            assert_eq!(
                bump_send_failure(&pool, sub_id, "1", "https://example.com/feed", 3)
                    .await
                    .unwrap(),
                expected
            );
        }
        delete_setting(&pool, &key).await.unwrap();
        assert_eq!(
            disable_subscription_if_send_failures_reached(
                &pool,
                sub_id,
                "1",
                "https://example.com/feed",
                3,
            )
            .await
            .unwrap(),
            None
        );
        let (active, auto): (i64, i64) =
            sqlx::query_as("SELECT active, auto_disabled FROM subscriptions WHERE id = ?")
                .bind(sub_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!((active, auto), (1, 0));

        for _ in 0..3 {
            bump_send_failure(&pool, sub_id, "1", "https://example.com/feed", 3)
                .await
                .unwrap();
        }
        assert_eq!(
            disable_subscription_if_send_failures_reached(
                &pool,
                sub_id,
                "1",
                "https://example.com/feed",
                3,
            )
            .await
            .unwrap(),
            Some(3)
        );
        let (active, auto, reason): (i64, i64, Option<String>) = sqlx::query_as(
            "SELECT active, auto_disabled, disable_reason FROM subscriptions WHERE id = ?",
        )
        .bind(sub_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((active, auto, reason.as_deref()), (0, 1, Some("send")));
        delete_subscription(&pool, sub_id).await.unwrap();
        assert_eq!(
            bump_send_failure(&pool, sub_id, "1", "https://example.com/feed", 3)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn mark_entries_sent_writes_in_chunks_and_is_idempotent() {
        let pool = test_pool().await;
        let mut ids: Vec<String> = (0..305).map(|i| format!("e{i}")).collect();
        ids.push("e0".to_string());
        mark_entries_sent(&pool, "1", "https://example.com/feed", &ids)
            .await
            .unwrap();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sent_entries")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 305);
        mark_entries_sent(&pool, "1", "https://example.com/feed", &ids)
            .await
            .unwrap();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sent_entries")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 305);
        assert!(
            is_entry_sent(&pool, "1", "https://example.com/feed", "e304")
                .await
                .unwrap()
        );
        assert_eq!(
            increment_error_count(&pool, 999, "missing").await.unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn trim_sent_messages_keeps_newest_rows() {
        let pool = test_pool().await;
        for mid in 1..=3 {
            record_sent_message(
                &pool,
                "1",
                mid,
                "https://example.com/feed",
                &format!("e{mid}"),
                None,
            )
            .await
            .unwrap();
        }
        assert_eq!(trim_sent_messages(&pool, 2).await.unwrap(), 1);
        let rows: Vec<i64> =
            sqlx::query_scalar("SELECT message_id FROM sent_messages ORDER BY message_id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(rows, vec![2, 3]);
    }

    #[tokio::test]
    async fn cleanup_sent_entries_keeps_active_subscription_rows() {
        let pool = test_pool().await;
        sqlx::query("INSERT INTO subscriptions (chat_id, feed_url) VALUES ('1', 'https://example.com/feed')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO sent_entries (chat_id, feed_url, entry_id, sent_at)
             VALUES ('1', 'https://example.com/feed', 'old-active', datetime('now', '-200 days'))",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sent_entries (chat_id, feed_url, entry_id, sent_at)
             VALUES ('2', 'https://example.com/gone', 'old-orphan', datetime('now', '-200 days'))",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sent_entries (chat_id, feed_url, entry_id)
             VALUES ('2', 'https://example.com/gone', 'recent-orphan')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let removed = cleanup_sent_entries(&pool, 180).await.unwrap();
        assert_eq!(removed, 1, "only the expired orphan should be removed");
        let remaining: Vec<(String, String)> =
            sqlx::query_as("SELECT chat_id, entry_id FROM sent_entries ORDER BY entry_id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            remaining,
            vec![
                ("1".to_string(), "old-active".to_string()),
                ("2".to_string(), "recent-orphan".to_string()),
            ]
        );
    }

    #[tokio::test]
    async fn vacuum_into_creates_a_sqlite_snapshot() {
        let db_path =
            std::env::temp_dir().join(format!("tgsrssr_vacuum_src_{}.db", uuid::Uuid::new_v4()));
        let path = std::env::temp_dir().join(format!("tgsrssr_vacuum_{}.db", uuid::Uuid::new_v4()));
        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_file(&path);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&db_path)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        sqlx::query("CREATE TABLE t (x INTEGER)")
            .execute(&pool)
            .await
            .unwrap();
        let literal = path.to_string_lossy().replace('\'', "''");
        sqlx::query(sqlx::AssertSqlSafe(format!("VACUUM INTO '{}'", literal)))
            .execute(&pool)
            .await
            .expect("VACUUM INTO should be supported");
        let head = std::fs::read(&path).expect("snapshot file should exist");
        assert!(
            head.starts_with(b"SQLite format 3\0"),
            "not a SQLite database"
        );
        pool.close().await;
        std::fs::remove_file(&db_path).ok();
        std::fs::remove_file(&path).ok();
    }

    #[tokio::test]
    async fn disabled_chat_and_paused_subscription_hold_outbox_rows() {
        let pool = test_pool().await;
        sqlx::query(
            "INSERT INTO chats (chat_id, chat_type, added_by, enabled) VALUES ('1', 'channel', '42', 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO subscriptions (chat_id, feed_url, active) VALUES ('1', 'https://example.com/feed', 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        outbox_insert(
            &pool,
            "1",
            "https://example.com/feed",
            "e1",
            "Feed",
            "{}",
            "[]",
            "",
            "title_link",
            "source",
            true,
            false,
            None,
            0,
            0,
        )
        .await
        .unwrap();
        sqlx::query("UPDATE subscriptions SET active = 0 WHERE chat_id = '1'")
            .execute(&pool)
            .await
            .unwrap();

        assert!(outbox_due_ids(&pool, 1, 10, &[42])
            .await
            .unwrap()
            .is_empty());
        sqlx::query("UPDATE subscriptions SET active = 1 WHERE chat_id = '1'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(outbox_due_ids(&pool, 1, 10, &[42]).await.unwrap().len(), 1);
        assert!(
            outbox_due_ids(&pool, 1, 10, &[7]).await.unwrap().is_empty(),
            "outbox must not deliver after the owner loses whitelist access"
        );

        assert!(disable_chat_and_clear_outbox(&pool, "1").await.unwrap());
        assert!(outbox_due_ids(&pool, 1, 10, &[42])
            .await
            .unwrap()
            .is_empty());
        assert!(!can_manage_chat(&pool, 42, "1").await.unwrap());
        let cleared: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM outbox WHERE chat_id = '1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(cleared, 0, "bot removal must clear queued outbox rows");
        assert!(!disable_chat_and_clear_outbox(&pool, "missing")
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn outbox_retry_records_first_attempt_only() {
        let pool = test_pool().await;
        sqlx::query("INSERT INTO chats (chat_id, chat_type, enabled) VALUES ('1', 'channel', 1)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO subscriptions (chat_id, feed_url, active) VALUES ('1', 'https://example.com/feed', 1)")
            .execute(&pool)
            .await
            .unwrap();
        outbox_insert(
            &pool,
            "1",
            "https://example.com/feed",
            "e1",
            "Feed",
            "{}",
            "[]",
            "",
            "title_link",
            "source",
            true,
            false,
            None,
            0,
            0,
        )
        .await
        .unwrap();
        let due_ids = outbox_due_ids(&pool, 1, 10, &[42]).await.unwrap();
        assert_eq!(due_ids.len(), 1);
        let row = outbox_get(&pool, due_ids[0]).await.unwrap().unwrap();
        assert_eq!(row.first_attempt_at, None);

        outbox_update_retry(&pool, row.id, 1, 5, 123, "boom")
            .await
            .unwrap();
        let due_ids = outbox_due_ids(&pool, 5, 10, &[7]).await.unwrap();
        let row = outbox_get(&pool, due_ids[0]).await.unwrap().unwrap();
        assert_eq!(row.attempts, 1);
        assert_eq!(row.first_attempt_at, Some(123));
        assert_eq!(row.last_error.as_deref(), Some("boom"));

        outbox_update_retry(&pool, row.id, 2, 10, 456, "still boom")
            .await
            .unwrap();
        let due_ids = outbox_due_ids(&pool, 10, 10, &[7]).await.unwrap();
        let row = outbox_get(&pool, due_ids[0]).await.unwrap().unwrap();
        assert_eq!(row.attempts, 2);
        assert_eq!(row.first_attempt_at, Some(123));
        assert_eq!(row.last_error.as_deref(), Some("still boom"));

        outbox_delete(&pool, row.id).await.unwrap();
        assert!(outbox_get(&pool, row.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn outbox_insert_requires_active_subscription() {
        let pool = test_pool().await;
        insert_chat(&pool, "1", "7", 1).await;
        sqlx::query(
            "INSERT INTO subscriptions (chat_id, feed_url, active) VALUES ('1', 'https://example.com/paused', 0)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let outcome = outbox_insert(
            &pool,
            "1",
            "https://example.com/paused",
            "e1",
            "Feed",
            "{}",
            "[]",
            "",
            "title_link",
            "source",
            true,
            false,
            None,
            0,
            0,
        )
        .await
        .unwrap();
        assert_eq!(outcome, OutboxInsertOutcome::Rejected);
        assert!(outbox_entry_ids(&pool, "1", "https://example.com/paused")
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn outbox_insert_distinguishes_inserted_and_duplicate() {
        let pool = test_pool().await;
        insert_chat(&pool, "1", "7", 1).await;
        insert_sub(&pool, "1", "https://example.com/feed", None).await;
        let insert = || async {
            outbox_insert(
                &pool,
                "1",
                "https://example.com/feed",
                "e1",
                "Feed",
                "{}",
                "[]",
                "",
                "title_link",
                "source",
                true,
                false,
                None,
                0,
                0,
            )
            .await
            .unwrap()
        };
        assert_eq!(insert().await, OutboxInsertOutcome::Inserted);
        assert_eq!(insert().await, OutboxInsertOutcome::Duplicate);
        sqlx::query("UPDATE chats SET enabled = 0 WHERE chat_id = '1'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(insert().await, OutboxInsertOutcome::Rejected);
    }

    #[tokio::test]
    async fn stale_outbox_for_ineligible_owner_is_purged() {
        let pool = test_pool().await;
        insert_chat(&pool, "allowed", "7", 1).await;
        insert_chat(&pool, "revoked", "9", 1).await;
        insert_sub(&pool, "allowed", "https://example.com/allowed", None).await;
        insert_sub(&pool, "revoked", "https://example.com/revoked", None).await;
        for (chat_id, entry_id, created_at) in [
            ("allowed", "old-allowed", 1),
            ("revoked", "old-revoked", 1),
            ("revoked", "new-revoked", 101),
        ] {
            sqlx::query(
                "INSERT INTO outbox (chat_id, feed_url, entry_id, feed_title, entry_json, media_json, meta_json, content_mode, source_display, next_retry_at, created_at) \
                 VALUES (?, ?, ?, 'Feed', '{}', '[]', '', 'title_link', 'source', 0, ?)",
            )
            .bind(chat_id)
            .bind(format!("https://example.com/{chat_id}"))
            .bind(entry_id)
            .bind(created_at)
            .execute(&pool)
            .await
            .unwrap();
        }

        let deleted = delete_ineligible_owner_outbox_before(&pool, 100, &[7])
            .await
            .unwrap();
        assert_eq!(deleted, 1);
        assert_eq!(
            outbox_entry_ids(&pool, "allowed", "https://example.com/allowed")
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            outbox_entry_ids(&pool, "revoked", "https://example.com/revoked")
                .await
                .unwrap()
                .contains("new-revoked")
        );
    }

    #[tokio::test]
    async fn migrate_chat_id_moves_all_chat_scoped_data() {
        let pool = test_pool().await;
        let old = "-1001";
        let new = "-1002";
        let feed = "https://example.com/feed";

        sqlx::query("INSERT INTO chats (chat_id, chat_type, title, added_by) VALUES (?, 'group', 'old', '42')")
            .bind(old)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO chats (chat_id, chat_type, title, added_by) VALUES (?, 'supergroup', 'new', '99')")
            .bind(new)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO subscriptions (chat_id, feed_url, feed_title) VALUES (?, ?, 'feed')",
        )
        .bind(old)
        .bind(feed)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO chat_configs (chat_id, interval_minutes) VALUES (?, 5)")
            .bind(old)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO chat_configs (chat_id, interval_minutes) VALUES (?, 99)")
            .bind(new)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO feed_configs (chat_id, feed_url, content_mode) VALUES (?, ?, 'content_only')")
            .bind(old)
            .bind(feed)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO sent_entries (chat_id, feed_url, entry_id) VALUES (?, ?, 'e1')")
            .bind(old)
            .bind(feed)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO outbox (chat_id, feed_url, entry_id, feed_title, entry_json, next_retry_at, created_at)
             VALUES (?, ?, 'e2', 'feed', '{}', 0, 0)",
        )
        .bind(old)
        .bind(feed)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO sent_messages (chat_id, message_id, feed_url, entry_id) VALUES (?, 77, ?, 'e3')")
            .bind(old)
            .bind(feed)
            .execute(&pool)
            .await
            .unwrap();
        for key in [
            format!("auto_disable_notified:{}:{}", old, feed),
            format!("stale_zero:{}:{}", old, feed),
            setting_key::media_dl_fail(old, feed, "e4"),
            setting_key::send_fail(old, feed),
        ] {
            set_setting(&pool, &key, "1").await.unwrap();
        }

        migrate_chat_id(&pool, old, new).await.unwrap();
        migrate_chat_id(&pool, old, new).await.unwrap();

        let chats: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT chat_id, added_by FROM chats ORDER BY chat_id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(chats, vec![(new.to_string(), Some("42".to_string()))]);

        for (table, condition) in [
            ("subscriptions", "chat_id = ?"),
            ("feed_configs", "chat_id = ?"),
            ("sent_entries", "chat_id = ?"),
            ("outbox", "chat_id = ?"),
            ("sent_messages", "chat_id = ?"),
        ] {
            let sql = format!("SELECT COUNT(*) FROM {table} WHERE {condition}");
            let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(new)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(count, 1, "{table} row not moved");
            let old_count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {table} WHERE {condition}"
            )))
            .bind(old)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(old_count, 0, "{table} old row left behind");
        }

        let interval: i64 =
            sqlx::query_scalar("SELECT interval_minutes FROM chat_configs WHERE chat_id = ?")
                .bind(new)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            interval, 5,
            "old chat config must win over provisional defaults"
        );

        let settings: Vec<String> = sqlx::query_scalar(
            "SELECT key FROM settings WHERE instr(key, 'auto_disable_notified:') = 1
                OR instr(key, 'stale_zero:') = 1 OR instr(key, 'media_dl_fail:') = 1
                OR instr(key, 'send_fail:') = 1 ORDER BY key",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            settings,
            vec![
                format!("auto_disable_notified:{}:{}", new, feed),
                setting_key::media_dl_fail(new, feed, "e4"),
                setting_key::send_fail(new, feed),
                format!("stale_zero:{}:{}", new, feed),
            ]
        );
    }

    #[tokio::test]
    async fn outbox_media_json_stream_skips_empty_values() {
        use futures_util::TryStreamExt;
        let pool = test_pool().await;
        let item = crate::media::MediaItem {
            path: std::path::PathBuf::from("a.jpg"),
            kind: crate::media::MediaKind::Image,
            width: 1,
            height: 1,
            size: 1,
            is_gif: false,
            thumb_path: None,
            duration_secs: None,
            content_hash: "h".into(),
            is_retweet: false,
        };
        insert_chat(&pool, "1", "7", 1).await;
        insert_sub(&pool, "1", "https://example.com/feed", None).await;
        let media_json = serde_json::to_string(&vec![item]).unwrap();
        for (entry, media) in [("with-media", media_json.as_str()), ("empty", "[]")] {
            outbox_insert(
                &pool,
                "1",
                "https://example.com/feed",
                entry,
                "Feed",
                "{}",
                media,
                "",
                "title_link",
                "source",
                true,
                false,
                None,
                0,
                0,
            )
            .await
            .unwrap();
        }

        let mut stream = outbox_media_json_stream(&pool);
        let mut values = Vec::new();
        while let Some(v) = stream.try_next().await.unwrap() {
            values.push(v);
        }
        assert_eq!(values, vec![media_json]);
    }

    #[tokio::test]
    async fn entry_dedup_state_reports_sent_and_queued() {
        let pool = test_pool().await;
        insert_chat(&pool, "1", "7", 1).await;
        insert_sub(&pool, "1", "https://example.com/feed", None).await;

        mark_entry_sent(&pool, "1", "https://example.com/feed", "sent-entry")
            .await
            .unwrap();
        outbox_insert(
            &pool,
            "1",
            "https://example.com/feed",
            "queued-entry",
            "Feed",
            "{}",
            "[]",
            "",
            "title_link",
            "source",
            true,
            false,
            None,
            0,
            0,
        )
        .await
        .unwrap();

        assert_eq!(
            entry_dedup_state(&pool, "1", "https://example.com/feed", "sent-entry")
                .await
                .unwrap(),
            (true, false)
        );
        assert_eq!(
            entry_dedup_state(&pool, "1", "https://example.com/feed", "queued-entry")
                .await
                .unwrap(),
            (false, true)
        );
        assert_eq!(
            entry_dedup_state(&pool, "1", "https://example.com/feed", "new-entry")
                .await
                .unwrap(),
            (false, false)
        );
        assert_eq!(
            entry_dedup_state(&pool, "1", "https://example.com/other", "sent-entry")
                .await
                .unwrap(),
            (false, false)
        );
    }

    #[tokio::test]
    async fn sent_entry_ids_recent_is_bounded_by_age_and_limit() {
        let pool = test_pool().await;
        let feed = "https://example.com/feed";
        mark_entry_sent(&pool, "1", feed, "fresh1").await.unwrap();
        mark_entry_sent(&pool, "1", feed, "fresh2").await.unwrap();
        sqlx::query(
            "INSERT INTO sent_entries (chat_id, feed_url, entry_id, sent_at)
             VALUES ('1', ?, 'old', datetime('now', '-200 days'))",
        )
        .bind(feed)
        .execute(&pool)
        .await
        .unwrap();

        let recent = sent_entry_ids_recent(&pool, "1", feed, 180, 5000)
            .await
            .unwrap();
        assert!(recent.contains("fresh1"));
        assert!(recent.contains("fresh2"));
        assert!(!recent.contains("old"), "age cap must exclude old rows");

        let limited = sent_entry_ids_recent(&pool, "1", feed, 180, 1)
            .await
            .unwrap();
        assert_eq!(limited.len(), 1, "row cap must bound the snapshot");
    }

    #[tokio::test]
    async fn sent_entry_ids_in_window_reads_only_requested_ids() {
        let pool = test_pool().await;
        let feed = "https://example.com/feed";
        mark_entry_sent(&pool, "1", feed, "e1").await.unwrap();
        mark_entry_sent(&pool, "1", feed, "e2").await.unwrap();
        mark_entry_sent(&pool, "2", feed, "other-chat")
            .await
            .unwrap();
        mark_entry_sent(&pool, "1", "https://example.com/other", "other-feed")
            .await
            .unwrap();

        let wanted = vec!["e1".to_string(), "e2".to_string(), "missing".to_string()];
        let found = sent_entry_ids_in_window(&pool, "1", feed, &wanted)
            .await
            .unwrap();
        assert_eq!(
            found,
            std::collections::HashSet::from(["e1".to_string(), "e2".to_string()])
        );
    }

    #[tokio::test]
    async fn sent_entry_ids_in_window_handles_multiple_chunks() {
        let pool = test_pool().await;
        let feed = "https://example.com/feed";
        let ids: Vec<String> = (0..320).map(|i| format!("e{i}")).collect();
        for id in &ids {
            mark_entry_sent(&pool, "1", feed, id).await.unwrap();
        }
        let found = sent_entry_ids_in_window(&pool, "1", feed, &ids)
            .await
            .unwrap();
        assert_eq!(found.len(), ids.len(), "chunk boundary must not drop rows");
    }

    async fn insert_chat(pool: &Db, chat_id: &str, owner: &str, enabled: i64) {
        sqlx::query(
            "INSERT INTO chats (chat_id, chat_type, added_by, enabled) VALUES (?, 'channel', ?, ?)",
        )
        .bind(chat_id)
        .bind(owner)
        .bind(enabled)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn insert_sub(pool: &Db, chat_id: &str, feed_url: &str, last_fetch_at: Option<&str>) {
        sqlx::query(
            "INSERT INTO subscriptions (chat_id, feed_url, active, last_fetch_at) VALUES (?, ?, 1, ?)",
        )
        .bind(chat_id)
        .bind(feed_url)
        .bind(last_fetch_at)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn insert_disabled_sub(
        pool: &Db,
        feed_url: &str,
        reason: Option<&str>,
        minutes_ago: i64,
    ) {
        sqlx::query(
            "INSERT INTO subscriptions (chat_id, feed_url, active, auto_disabled, disabled_at, disable_reason) \
             VALUES ('1', ?, 0, 1, datetime('now', ?), ?)",
        )
        .bind(feed_url)
        .bind(format!("-{} minutes", minutes_ago))
        .bind(reason)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn subscription_quota_helpers_scope_by_chat_and_owner() {
        let pool = test_pool().await;
        insert_chat(&pool, "1", "7", 1).await;
        insert_chat(&pool, "2", "7", 1).await;
        insert_chat(&pool, "3", "8", 1).await;
        insert_sub(&pool, "1", "https://example.com/a", None).await;
        insert_sub(&pool, "1", "https://weibo.com/u/1234567890", None).await;
        insert_sub(&pool, "2", "https://example.com/b", None).await;
        insert_sub(&pool, "3", "https://example.com/c", None).await;

        assert_eq!(count_subscriptions_for_chat(&pool, "1").await.unwrap(), 2);
        let chat_urls = subscription_urls_for_chat(&pool, "1").await.unwrap();
        assert_eq!(chat_urls.len(), 2);

        let owner7 = subscription_urls_for_user_owner(&pool, 7).await.unwrap();
        assert_eq!(owner7.len(), 3, "both channels owned by user 7 must count");
        assert_eq!(
            owner7
                .iter()
                .filter(|u| crate::platforms::platform_for_url(u).is_some())
                .count(),
            1
        );
        let owner8 = subscription_urls_for_user_owner(&pool, 8).await.unwrap();
        assert_eq!(owner8.len(), 1);
        assert!(subscription_urls_for_user_owner(&pool, 9)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn due_subscriptions_are_oldest_first_and_capped() {
        let pool = test_pool().await;
        insert_chat(&pool, "1", "7", 1).await;
        insert_chat(&pool, "2", "7", 0).await;
        insert_sub(&pool, "2", "https://example.com/disabled-chat", None).await;
        insert_sub(&pool, "1", "https://example.com/never", None).await;
        insert_sub(
            &pool,
            "1",
            "https://example.com/old",
            Some("2020-01-01 00:00:00"),
        )
        .await;
        insert_sub(
            &pool,
            "1",
            "https://example.com/newer",
            Some("2021-01-01 00:00:00"),
        )
        .await;

        let (total, due) = get_due_subscriptions(&pool, &[7, 8]).await.unwrap();
        let urls: Vec<&str> = due.iter().map(|(s, _)| s.feed_url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "https://example.com/never",
                "https://example.com/old",
                "https://example.com/newer",
            ],
            "never-fetched first, then oldest, disabled chats excluded"
        );
        assert_eq!(total, 3);

        for i in 0..MAX_DUE_PER_CYCLE {
            insert_sub(&pool, "1", &format!("https://example.com/bulk/{}", i), None).await;
        }
        let (total, due) = get_due_subscriptions(&pool, &[7, 8]).await.unwrap();
        assert_eq!(due.len() as i64, MAX_DUE_PER_CYCLE);
        assert!(total > MAX_DUE_PER_CYCLE);
    }

    #[tokio::test]
    async fn auto_heal_clears_both_source_notification_keys() {
        let pool = test_pool().await;
        insert_chat(&pool, "1", "7", 1).await;
        sqlx::query(
            "INSERT INTO subscriptions (chat_id, feed_url, active, auto_disabled, disabled_at) \
             VALUES ('1', 'https://example.com/feed', 0, 1, '2020-01-01 00:00:00')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let send_fail = setting_key::send_fail("1", "https://example.com/feed");
        let notified = setting_key::auto_disable_notified("1", "https://example.com/feed");
        set_setting(&pool, &send_fail, "1").await.unwrap();
        set_setting(&pool, &notified, "1").await.unwrap();

        assert_eq!(
            reenable_due_auto_disabled(&pool, 180, 15, false)
                .await
                .unwrap(),
            1
        );
        assert!(get_setting(&pool, &send_fail).await.unwrap().is_none());
        assert!(get_setting(&pool, &notified).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn auto_heal_uses_reason_specific_cooldowns_and_send_probe_gate() {
        let pool = test_pool().await;
        insert_chat(&pool, "1", "7", 1).await;
        insert_disabled_sub(&pool, "https://example.com/fetch-old", Some("fetch"), 200).await;
        insert_disabled_sub(&pool, "https://example.com/fetch-recent", Some("fetch"), 60).await;
        insert_disabled_sub(&pool, "https://example.com/legacy-null", None, 200).await;
        insert_disabled_sub(&pool, "https://example.com/send-old", Some("send"), 20).await;
        insert_disabled_sub(
            &pool,
            "https://example.com/outbox-old",
            Some("outbox_full"),
            20,
        )
        .await;
        insert_disabled_sub(&pool, "https://example.com/send-recent", Some("send"), 5).await;

        assert!(has_due_send_auto_disabled(&pool, 15).await.unwrap());
        assert!(!has_due_send_auto_disabled(&pool, 60).await.unwrap());

        assert_eq!(
            reenable_due_auto_disabled(&pool, 180, 15, false)
                .await
                .unwrap(),
            2
        );
        let still_disabled = |pool| async move {
            let rows: Vec<(String, Option<String>)> = sqlx::query_as(
                "SELECT feed_url, disable_reason FROM subscriptions \
                 WHERE active = 0 AND auto_disabled = 1 ORDER BY feed_url",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            rows
        };
        assert_eq!(
            still_disabled(pool.clone()).await,
            vec![
                (
                    "https://example.com/fetch-recent".to_string(),
                    Some("fetch".to_string())
                ),
                (
                    "https://example.com/outbox-old".to_string(),
                    Some("outbox_full".to_string())
                ),
                (
                    "https://example.com/send-old".to_string(),
                    Some("send".to_string())
                ),
                (
                    "https://example.com/send-recent".to_string(),
                    Some("send".to_string())
                ),
            ]
        );

        assert_eq!(
            reenable_due_auto_disabled(&pool, 180, 15, true)
                .await
                .unwrap(),
            2
        );
        assert_eq!(
            still_disabled(pool.clone()).await,
            vec![
                (
                    "https://example.com/fetch-recent".to_string(),
                    Some("fetch".to_string())
                ),
                (
                    "https://example.com/send-recent".to_string(),
                    Some("send".to_string())
                ),
            ]
        );
        let (active, reason): (i64, Option<String>) =
            sqlx::query_as("SELECT active, disable_reason FROM subscriptions WHERE feed_url = ?")
                .bind("https://example.com/outbox-old")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!((active, reason), (1, None));
    }

    #[tokio::test]
    async fn auto_disable_records_reason_and_reenable_paths_clear_it() {
        let pool = test_pool().await;
        insert_chat(&pool, "1", "7", 1).await;
        insert_sub(&pool, "1", "https://example.com/a", None).await;
        insert_sub(&pool, "1", "https://example.com/b", None).await;
        let sub_id = |feed: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>("SELECT id FROM subscriptions WHERE feed_url = ?")
                    .bind(feed)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        let id_a = sub_id("https://example.com/a").await;
        let id_b = sub_id("https://example.com/b").await;

        assert!(auto_disable_subscription(&pool, id_a, DisableReason::Send)
            .await
            .unwrap());
        assert!(
            !auto_disable_subscription(&pool, id_a, DisableReason::Fetch)
                .await
                .unwrap()
        );
        let (active, auto_disabled, reason): (i64, i64, Option<String>) = sqlx::query_as(
            "SELECT active, auto_disabled, disable_reason FROM subscriptions WHERE id = ?",
        )
        .bind(id_a)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            (active, auto_disabled, reason.as_deref()),
            (0, 1, Some("send"))
        );

        assert!(set_subscription_active(&pool, id_a, "1", true)
            .await
            .unwrap());
        let (active, reason): (i64, Option<String>) =
            sqlx::query_as("SELECT active, disable_reason FROM subscriptions WHERE id = ?")
                .bind(id_a)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!((active, reason), (1, None));

        assert!(auto_disable_subscription(&pool, id_b, DisableReason::Fetch)
            .await
            .unwrap());
        assert_eq!(resume_all_subscriptions(&pool, "1").await.unwrap(), 1);
        let (active, reason): (i64, Option<String>) =
            sqlx::query_as("SELECT active, disable_reason FROM subscriptions WHERE id = ?")
                .bind(id_b)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!((active, reason), (1, None));
    }

    #[tokio::test]
    async fn resubscribe_clears_old_outbox_and_marks_current_window() {
        let pool = test_pool().await;
        insert_chat(&pool, "1", "7", 1).await;
        insert_sub(&pool, "1", "https://example.com/feed", None).await;
        outbox_insert(
            &pool,
            "1",
            "https://example.com/feed",
            "old",
            "Feed",
            "{}",
            "[]",
            "",
            "title_link",
            "source",
            true,
            false,
            None,
            0,
            0,
        )
        .await
        .unwrap();

        add_subscription_with_sent(
            &pool,
            "1",
            "https://example.com/feed",
            Some("Feed"),
            &["new".to_string()],
        )
        .await
        .unwrap();
        assert!(outbox_entry_ids(&pool, "1", "https://example.com/feed")
            .await
            .unwrap()
            .is_empty());
        assert!(is_entry_sent(&pool, "1", "https://example.com/feed", "new")
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn delivery_queries_exclude_revoked_chat_owners() {
        let pool = test_pool().await;
        insert_chat(&pool, "allowed", "7", 1).await;
        insert_chat(&pool, "revoked", "9", 1).await;
        insert_sub(&pool, "allowed", "https://example.com/allowed", None).await;
        insert_sub(&pool, "revoked", "https://example.com/revoked", None).await;

        let (_, due) = get_due_subscriptions(&pool, &[7]).await.unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].0.chat_id, "allowed");

        let active = active_subscription_refs(&pool, &[7]).await.unwrap();
        let urls: Vec<&str> = active.iter().map(|(_, url)| url.as_str()).collect();
        assert_eq!(urls, vec!["https://example.com/allowed"]);
    }

    async fn test_pool_file(path: &Path) -> Db {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        pool
    }

    fn temp_db_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("tgsrssr_{tag}_{}.db", uuid::Uuid::new_v4()))
    }

    fn remove_db_files(path: &Path) {
        let _ = std::fs::remove_file(path);
        for suffix in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
        }
    }

    #[tokio::test]
    async fn deferred_read_then_write_hits_busy_snapshot_under_wal() {
        let path = temp_db_path("busy_snapshot");
        let pool = test_pool_file(&path).await;

        let mut tx1 = pool.begin().await.unwrap();
        let seen: Option<String> = sqlx::query_scalar("SELECT chat_id FROM chats LIMIT 1")
            .fetch_optional(&mut *tx1)
            .await
            .unwrap();
        assert!(seen.is_none());
        insert_chat(&pool, "other", "1", 1).await;
        let res = sqlx::query(
            "INSERT INTO chats (chat_id, chat_type, added_by, enabled) VALUES ('late', 'channel', '1', 1)",
        )
        .execute(&mut *tx1)
        .await;
        assert!(
            res.is_err(),
            "deferred read-then-write must fail when another connection committed"
        );
        drop(tx1);
        pool.close().await;
        remove_db_files(&path);
    }

    #[tokio::test]
    async fn begin_write_serializes_concurrent_writers() {
        let path = temp_db_path("begin_write");
        let pool = test_pool_file(&path).await;

        let mut tx1 = begin_write(&pool).await.unwrap();
        let seen: Option<String> = sqlx::query_scalar("SELECT chat_id FROM chats LIMIT 1")
            .fetch_optional(&mut *tx1)
            .await
            .unwrap();
        assert!(seen.is_none());

        let writer_pool = pool.clone();
        let writer = tokio::spawn(async move { insert_chat(&writer_pool, "second", "1", 1).await });
        tokio::time::sleep(Duration::from_millis(100)).await;

        sqlx::query(
            "INSERT INTO chats (chat_id, chat_type, added_by, enabled) VALUES ('first', 'channel', '1', 1)",
        )
        .execute(&mut *tx1)
        .await
        .unwrap();
        tx1.commit().await.unwrap();

        tokio::time::timeout(Duration::from_secs(5), writer)
            .await
            .expect("waiting writer must finish after the immediate transaction commits")
            .unwrap();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chats")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 2);
        pool.close().await;
        remove_db_files(&path);
    }

    #[tokio::test]
    async fn update_fetch_headers_replaces_and_clears_validators() {
        let pool = test_pool().await;
        insert_chat(&pool, "headers", "1", 1).await;
        insert_sub(&pool, "headers", "https://example.com/headers", None).await;
        let sub_id: i64 = sqlx::query_scalar("SELECT id FROM subscriptions WHERE feed_url = ?")
            .bind("https://example.com/headers")
            .fetch_one(&pool)
            .await
            .unwrap();
        let fetch_headers = || async {
            sqlx::query_as::<_, (Option<String>, Option<String>)>(
                "SELECT http_etag, http_last_modified FROM subscriptions WHERE id = ?",
            )
            .bind(sub_id)
            .fetch_one(&pool)
            .await
            .unwrap()
        };

        update_fetch_headers(
            &pool,
            sub_id,
            Some("\"v1\""),
            Some("Mon, 01 Jan 2024 00:00:00 GMT"),
        )
        .await
        .unwrap();
        assert_eq!(
            fetch_headers().await,
            (
                Some("\"v1\"".to_string()),
                Some("Mon, 01 Jan 2024 00:00:00 GMT".to_string())
            )
        );

        update_fetch_headers(&pool, sub_id, None, Some("Tue, 02 Jan 2024 00:00:00 GMT"))
            .await
            .unwrap();
        assert_eq!(
            fetch_headers().await,
            (None, Some("Tue, 02 Jan 2024 00:00:00 GMT".to_string()))
        );

        update_fetch_headers(&pool, sub_id, None, None)
            .await
            .unwrap();
        assert_eq!(fetch_headers().await, (None, None));
    }
}
