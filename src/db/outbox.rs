use super::*;
use sqlx::Row;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct OutboxRow {
    pub id: i64,
    pub chat_id: String,
    pub feed_url: String,
    pub entry_id: String,
    pub feed_title: String,
    pub entry_json: String,
    pub media_json: String,
    pub meta_json: String,
    pub content_mode: String,
    pub source_display: String,
    pub link_preview: bool,
    pub caption_above_media: bool,
    pub author: Option<String>,
    pub attempts: i64,
    pub created_at: i64,
    pub first_attempt_at: Option<i64>,
    // Read by the retry-bookkeeping tests only; the runtime keeps it in SQL.
    #[allow(dead_code)]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxInsertOutcome {
    Inserted,
    Duplicate,
    Rejected,
}

#[allow(clippy::too_many_arguments)]
pub async fn outbox_insert(
    db: &Db,
    chat_id: &str,
    feed_url: &str,
    entry_id: &str,
    feed_title: &str,
    entry_json: &str,
    media_json: &str,
    meta_json: &str,
    content_mode: &str,
    source_display: &str,
    link_preview: bool,
    caption_above_media: bool,
    author: Option<&str>,
    next_retry_at: i64,
    created_at: i64,
) -> anyhow::Result<OutboxInsertOutcome> {
    let mut tx = super::begin_write(db).await?;
    let eligible: i64 = sqlx::query_scalar(
        "SELECT EXISTS (
           SELECT 1
             FROM chats ch
             JOIN subscriptions s ON s.chat_id = ch.chat_id AND s.feed_url = ?2
            WHERE ch.chat_id = ?1 AND ch.enabled = 1 AND s.active = 1
         )",
    )
    .bind(chat_id)
    .bind(feed_url)
    .fetch_one(&mut *tx)
    .await?;
    if eligible == 0 {
        tx.commit().await?;
        return Ok(OutboxInsertOutcome::Rejected);
    }
    let result = sqlx::query(
        r#"INSERT OR IGNORE INTO outbox
             (chat_id, feed_url, entry_id, feed_title, entry_json, media_json, meta_json,
              content_mode, source_display, link_preview, caption_above_media, author,
              next_retry_at, created_at)
           VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)"#,
    )
    .bind(chat_id)
    .bind(feed_url)
    .bind(entry_id)
    .bind(feed_title)
    .bind(entry_json)
    .bind(media_json)
    .bind(meta_json)
    .bind(content_mode)
    .bind(source_display)
    .bind(link_preview)
    .bind(caption_above_media)
    .bind(author)
    .bind(next_retry_at)
    .bind(created_at)
    .execute(&mut *tx)
    .await?;
    let outcome = if result.rows_affected() > 0 {
        OutboxInsertOutcome::Inserted
    } else {
        OutboxInsertOutcome::Duplicate
    };
    tx.commit().await?;
    Ok(outcome)
}

pub async fn outbox_due_ids(
    db: &Db,
    now_ts: i64,
    limit: i64,
    allowed_owner_ids: &[i64],
) -> anyhow::Result<Vec<i64>> {
    let mut qb = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        r#"SELECT o.id
             FROM outbox o
             JOIN chats ch
               ON ch.chat_id = o.chat_id AND ch.enabled = 1
             JOIN subscriptions s
               ON s.chat_id = o.chat_id AND s.feed_url = o.feed_url AND s.active = 1
            WHERE o.next_retry_at <= "#,
    );
    qb.push_bind(now_ts).push(" AND ");
    super::push_delivery_owner_filter(&mut qb, "ch", allowed_owner_ids);
    qb.push(" ORDER BY o.next_retry_at ASC, o.id ASC LIMIT ")
        .push_bind(limit);
    qb.build_query_scalar::<i64>()
        .fetch_all(db)
        .await
        .map_err(Into::into)
}

pub async fn outbox_expired_undeliverable_ids(
    db: &Db,
    unattempted_cutoff: i64,
    attempted_cutoff: i64,
    limit: i64,
    allowed_owner_ids: &[i64],
) -> anyhow::Result<Vec<i64>> {
    let mut qb = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        r#"SELECT o.id
             FROM outbox o
             JOIN chats ch
               ON ch.chat_id = o.chat_id
             LEFT JOIN subscriptions s
               ON s.chat_id = o.chat_id AND s.feed_url = o.feed_url
            WHERE (ch.enabled = 0 OR s.active IS NULL OR s.active = 0)
              AND ((o.attempts <= 0 AND o.created_at <= "#,
    );
    qb.push_bind(unattempted_cutoff)
        .push(") OR (o.attempts > 0 AND COALESCE(o.first_attempt_at, o.created_at) <= ")
        .push_bind(attempted_cutoff)
        .push(")) AND ");
    super::push_delivery_owner_filter(&mut qb, "ch", allowed_owner_ids);
    qb.push(" ORDER BY o.id ASC LIMIT ").push_bind(limit);
    qb.build_query_scalar::<i64>()
        .fetch_all(db)
        .await
        .map_err(Into::into)
}

pub async fn outbox_count_for_feed(db: &Db, chat_id: &str, feed_url: &str) -> anyhow::Result<i64> {
    let count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM outbox WHERE chat_id = ? AND feed_url = ?",
    )
    .bind(chat_id)
    .bind(feed_url)
    .fetch_one(db)
    .await?;
    Ok(count)
}

pub async fn delete_ineligible_owner_outbox_before(
    db: &Db,
    before: i64,
    allowed_owner_ids: &[i64],
) -> anyhow::Result<u64> {
    let mut qb = sqlx::QueryBuilder::<sqlx::Sqlite>::new("DELETE FROM outbox WHERE created_at < ");
    qb.push_bind(before)
        .push(" AND NOT EXISTS (SELECT 1 FROM chats ch WHERE ch.chat_id = outbox.chat_id AND ");
    super::push_delivery_owner_filter(&mut qb, "ch", allowed_owner_ids);
    qb.push(")");
    let result = qb.build().execute(db).await?;
    Ok(result.rows_affected())
}

pub async fn outbox_get(db: &Db, id: i64) -> anyhow::Result<Option<OutboxRow>> {
    let row = sqlx::query_as::<_, OutboxRow>(
        "SELECT id, chat_id, feed_url, entry_id, feed_title, entry_json, media_json, meta_json, content_mode, source_display, link_preview, caption_above_media, author, attempts, created_at, first_attempt_at, last_error FROM outbox WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    Ok(row)
}

pub fn outbox_media_json_stream(
    db: &Db,
) -> impl futures_util::Stream<Item = sqlx::Result<String>> + '_ {
    sqlx::query_scalar::<_, String>(
        "SELECT media_json FROM outbox WHERE media_json IS NOT NULL AND media_json <> '' AND media_json <> '[]'",
    )
    .fetch(db)
}

pub async fn outbox_update_retry(
    db: &Db,
    id: i64,
    attempts: i64,
    next_retry_at: i64,
    attempt_at: i64,
    last_error: &str,
) -> anyhow::Result<()> {
    // COALESCE keeps the first-attempt anchor: the 72h window is a bounded retry budget, not a per-retry timer.
    sqlx::query(
        "UPDATE outbox SET attempts = ?, next_retry_at = ?, first_attempt_at = COALESCE(first_attempt_at, ?), last_error = ? WHERE id = ?",
    )
    .bind(attempts)
    .bind(next_retry_at)
    .bind(attempt_at)
    .bind(last_error)
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn outbox_delete(db: &Db, id: i64) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM outbox WHERE id = ?")
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn outbox_entry_ids(
    db: &Db,
    chat_id: &str,
    feed_url: &str,
) -> anyhow::Result<std::collections::HashSet<String>> {
    let rows = sqlx::query("SELECT entry_id FROM outbox WHERE chat_id = ? AND feed_url = ?")
        .bind(chat_id)
        .bind(feed_url)
        .fetch_all(db)
        .await?;
    Ok(rows.into_iter().map(|r| r.get("entry_id")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn test_pool() -> Db {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        pool
    }

    async fn seed_chat(pool: &Db, chat_id: &str, enabled: i64, added_by: Option<&str>) {
        sqlx::query(
            "INSERT INTO chats (chat_id, chat_type, added_by, enabled) VALUES (?, 'channel', ?, ?)",
        )
        .bind(chat_id)
        .bind(added_by)
        .bind(enabled)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn seed_sub(pool: &Db, chat_id: &str, feed_url: &str, active: i64) {
        sqlx::query("INSERT INTO subscriptions (chat_id, feed_url, active) VALUES (?, ?, ?)")
            .bind(chat_id)
            .bind(feed_url)
            .bind(active)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn seed_row(
        pool: &Db,
        chat_id: &str,
        feed_url: &str,
        entry_id: &str,
        attempts: i64,
        created_at: i64,
        first_attempt_at: Option<i64>,
    ) -> i64 {
        sqlx::query(
            r#"INSERT INTO outbox
                 (chat_id, feed_url, entry_id, entry_json, attempts, next_retry_at, created_at, first_attempt_at)
               VALUES (?, ?, ?, '{}', ?, 0, ?, ?)"#,
        )
        .bind(chat_id)
        .bind(feed_url)
        .bind(entry_id)
        .bind(attempts)
        .bind(created_at)
        .bind(first_attempt_at)
        .execute(pool)
        .await
        .unwrap()
        .last_insert_rowid()
    }

    #[tokio::test]
    async fn expired_undeliverable_rows_respect_window_kind_owner_and_state() {
        let pool = test_pool().await;
        let now = 1_000_000i64;
        let unattempted_cutoff = now - 7 * 24 * 3600;
        let attempted_cutoff = now - 72 * 3600;
        let old = now - 10 * 24 * 3600;

        seed_chat(&pool, "paused", 1, None).await;
        seed_sub(&pool, "paused", "https://e/feed", 0).await;
        let paused_old = seed_row(&pool, "paused", "https://e/feed", "e1", 0, old, None).await;
        seed_row(&pool, "paused", "https://e/feed", "e2", 0, now - 60, None).await;
        seed_row(
            &pool,
            "paused",
            "https://e/feed",
            "e3",
            1,
            old,
            Some(now - 3600),
        )
        .await;
        let paused_never_attempted_old =
            seed_row(&pool, "paused", "https://e/feed", "e4", 1, old, None).await;

        seed_chat(&pool, "active", 1, None).await;
        seed_sub(&pool, "active", "https://e/feed", 1).await;
        seed_row(&pool, "active", "https://e/feed", "e5", 0, old, None).await;

        seed_chat(&pool, "disabled", 0, None).await;
        seed_sub(&pool, "disabled", "https://e/feed", 1).await;
        let disabled_chat_old =
            seed_row(&pool, "disabled", "https://e/feed", "e6", 1, old, Some(old)).await;

        seed_chat(&pool, "nosub", 1, None).await;
        let missing_sub_old = seed_row(&pool, "nosub", "https://e/gone", "e7", 0, old, None).await;

        seed_chat(&pool, "foreign", 1, Some("999")).await;
        seed_sub(&pool, "foreign", "https://e/feed", 0).await;
        seed_row(&pool, "foreign", "https://e/feed", "e8", 0, old, None).await;

        let ids = outbox_expired_undeliverable_ids(
            &pool,
            unattempted_cutoff,
            attempted_cutoff,
            20,
            &[1, 2],
        )
        .await
        .unwrap();
        assert_eq!(
            ids,
            vec![
                paused_old,
                paused_never_attempted_old,
                disabled_chat_old,
                missing_sub_old
            ]
        );

        let limited = outbox_expired_undeliverable_ids(
            &pool,
            unattempted_cutoff,
            attempted_cutoff,
            2,
            &[1, 2],
        )
        .await
        .unwrap();
        assert_eq!(limited.len(), 2);
        assert_eq!(limited[0], paused_old);
    }
}
