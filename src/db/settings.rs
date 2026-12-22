use super::*;
use sqlx::Row;

pub async fn get_setting(db: &Db, key: &str) -> anyhow::Result<Option<String>> {
    let row = sqlx::query("SELECT value FROM settings WHERE key = ?")
        .bind(key)
        .fetch_optional(db)
        .await?;
    Ok(row.map(|r| r.get::<String, _>("value")))
}

pub async fn get_setting_i64(db: &Db, key: &str) -> anyhow::Result<i64> {
    let Some(value) = get_setting(db, key).await? else {
        return Ok(0);
    };
    Ok(value.parse().unwrap_or_default())
}

pub async fn set_setting(db: &Db, key: &str, value: &str) -> anyhow::Result<()> {
    sqlx::query(
        r#"INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, datetime('now'))
           ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = datetime('now')"#,
    )
    .bind(key)
    .bind(value)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn set_settings_atomic(db: &Db, entries: &[(&str, &str)]) -> anyhow::Result<()> {
    let mut tx = db.begin().await?;
    for (key, value) in entries {
        sqlx::query(
            r#"INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, datetime('now'))
               ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = datetime('now')"#,
        )
        .bind(key)
        .bind(value)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn delete_setting(db: &Db, key: &str) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM settings WHERE key = ?")
        .bind(key)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn flip_setting_once(db: &Db, key: &str, to: &str) -> anyhow::Result<bool> {
    let res = sqlx::query(
        r#"INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, datetime('now'))
           ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = datetime('now')
           WHERE settings.value != excluded.value"#,
    )
    .bind(key)
    .bind(to)
    .execute(db)
    .await?;
    Ok(res.rows_affected() > 0)
}

pub async fn set_feed_setting_guarded(
    db: &Db,
    key: &str,
    value: &str,
    sub_id: i64,
    chat_id: &str,
    feed_url: &str,
) -> anyhow::Result<bool> {
    let res = sqlx::query(
        r#"INSERT INTO settings (key, value, updated_at)
           SELECT ?1, ?2, datetime('now')
            WHERE EXISTS (
              SELECT 1 FROM subscriptions
               WHERE id = ?3 AND chat_id = ?4 AND feed_url = ?5
            )
           ON CONFLICT(key) DO UPDATE SET
             value = excluded.value,
             updated_at = excluded.updated_at"#,
    )
    .bind(key)
    .bind(value)
    .bind(sub_id)
    .bind(chat_id)
    .bind(feed_url)
    .execute(db)
    .await?;
    Ok(res.rows_affected() > 0)
}

pub async fn bump_send_failure(
    db: &Db,
    sub_id: i64,
    chat_id: &str,
    feed_url: &str,
    max_failures: i64,
) -> anyhow::Result<Option<i64>> {
    let key = setting_key::send_fail(chat_id, feed_url);
    let row: Option<i64> = sqlx::query_scalar(
        r#"INSERT INTO settings (key, value, updated_at)
           SELECT ?1, '1', datetime('now')
            WHERE EXISTS (
              SELECT 1 FROM subscriptions
               WHERE id = ?2 AND chat_id = ?3 AND feed_url = ?4
            )
           ON CONFLICT(key) DO UPDATE SET
             value = CASE
               WHEN CAST(settings.value AS INTEGER) >= ?5 THEN ?5
               WHEN CAST(settings.value AS INTEGER) < 0 THEN 1
               ELSE CAST(settings.value AS INTEGER) + 1
             END,
             updated_at = datetime('now')
           RETURNING CAST(value AS INTEGER)"#,
    )
    .bind(&key)
    .bind(sub_id)
    .bind(chat_id)
    .bind(feed_url)
    .bind(max_failures)
    .fetch_optional(db)
    .await?;
    Ok(row)
}

pub async fn disable_subscription_if_send_failures_reached(
    db: &Db,
    sub_id: i64,
    chat_id: &str,
    feed_url: &str,
    threshold: i64,
) -> anyhow::Result<Option<i64>> {
    let key = setting_key::send_fail(chat_id, feed_url);
    let mut tx = super::begin_write(db).await?;
    let stored: Option<i64> =
        sqlx::query_scalar("SELECT CAST(value AS INTEGER) FROM settings WHERE key = ?")
            .bind(&key)
            .fetch_optional(&mut *tx)
            .await?;
    let count = stored.unwrap_or(0);
    if count < threshold {
        tx.commit().await?;
        return Ok(None);
    }
    let res = sqlx::query(
        "UPDATE subscriptions
            SET active = 0, auto_disabled = 1, disabled_at = datetime('now'), disable_reason = ?
          WHERE id = ? AND chat_id = ? AND feed_url = ? AND active = 1",
    )
    .bind(DisableReason::Send.as_str())
    .bind(sub_id)
    .bind(chat_id)
    .bind(feed_url)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((res.rows_affected() == 1).then_some(count))
}

pub async fn get_settings_by_prefix(
    db: &Db,
    prefix: &str,
) -> anyhow::Result<Vec<(String, String)>> {
    let rows = sqlx::query("SELECT key, value FROM settings WHERE instr(key, ?) = 1")
        .bind(prefix)
        .fetch_all(db)
        .await?;
    Ok(rows
        .iter()
        .map(|r| (r.get::<String, _>("key"), r.get::<String, _>("value")))
        .collect())
}

pub async fn get_chat_owner(db: &Db, chat_id: &str) -> anyhow::Result<Option<i64>> {
    Ok(get_chat(db, chat_id)
        .await?
        .and_then(|c| c.added_by)
        .and_then(|s| s.parse::<i64>().ok()))
}
