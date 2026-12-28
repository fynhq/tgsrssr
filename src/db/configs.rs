use super::*;

pub async fn ensure_chat_config(db: &Db, chat_id: &str) -> anyhow::Result<()> {
    // New channels default to 30 minutes; the immutable DDL default is 10, so every insert path must pass the code default explicitly.
    sqlx::query("INSERT OR IGNORE INTO chat_configs (chat_id, interval_minutes) VALUES (?, ?)")
        .bind(chat_id)
        .bind(DEFAULT_INTERVAL_MINUTES)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn get_chat_config(db: &Db, chat_id: &str) -> anyhow::Result<Option<ChatConfigRow>> {
    let row = sqlx::query_as::<_, ChatConfigRow>(
        "SELECT interval_minutes, content_mode, source_display, caption_above_media, link_preview FROM chat_configs WHERE chat_id = ?",
    )
    .bind(chat_id)
    .fetch_optional(db)
    .await?;
    Ok(row)
}

fn validate_config_value(field: &str, value: &str) -> anyhow::Result<()> {
    let allowed: &[&str] = match field {
        "content_mode" => &crate::push::ContentMode::CANONICAL,
        "source_display" => &crate::push::SourceDisplay::CANONICAL,
        _ => return Ok(()),
    };
    if !allowed.contains(&value) {
        anyhow::bail!("invalid {} value: '{}'", field, value);
    }
    Ok(())
}

fn config_column(field: &str) -> anyhow::Result<&'static str> {
    match field {
        "interval_minutes" => Ok("interval_minutes"),
        "content_mode" => Ok("content_mode"),
        "source_display" => Ok("source_display"),
        "caption_above_media" => Ok("caption_above_media"),
        "link_preview" => Ok("link_preview"),
        _ => anyhow::bail!("unknown field: {}", field),
    }
}

fn parse_interval_minutes(value: &str) -> anyhow::Result<i64> {
    let v: i64 = value
        .parse()
        .map_err(|_| anyhow::anyhow!("interval_minutes must be numeric, got '{}'", value))?;
    if !(1..=MAX_INTERVAL_MINUTES).contains(&v) {
        anyhow::bail!("interval_minutes out of range: {}", v);
    }
    Ok(v)
}

pub async fn set_chat_config_field(
    db: &Db,
    chat_id: &str,
    field: &str,
    value: &str,
) -> anyhow::Result<()> {
    ensure_chat_config(db, chat_id).await?;
    let col = config_column(field)?;
    let sql = format!(
        "UPDATE chat_configs SET {col} = ?, updated_at = datetime('now') WHERE chat_id = ?"
    );
    if field == "interval_minutes" {
        let v = parse_interval_minutes(value)?;
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(v)
            .bind(chat_id)
            .execute(db)
            .await?;
    } else {
        validate_config_value(field, value)?;
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(value)
            .bind(chat_id)
            .execute(db)
            .await?;
    }
    Ok(())
}

pub async fn set_feed_config_field(
    db: &Db,
    chat_id: &str,
    feed_url: &str,
    field: &str,
    value: Option<&str>,
) -> anyhow::Result<()> {
    let col = config_column(field)?;
    if let Some(v) = value {
        if field == "interval_minutes" {
            let n = parse_interval_minutes(v)?;
            let sql = format!(
                "INSERT INTO feed_configs (chat_id, feed_url, {col}) VALUES (?1, ?2, ?3) ON CONFLICT(chat_id, feed_url) DO UPDATE SET {col} = excluded.{col}, updated_at = datetime('now')"
            );
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(chat_id)
                .bind(feed_url)
                .bind(n)
                .execute(db)
                .await?;
        } else {
            validate_config_value(field, v)?;
            let sql = format!(
                "INSERT INTO feed_configs (chat_id, feed_url, {col}) VALUES (?1, ?2, ?3) ON CONFLICT(chat_id, feed_url) DO UPDATE SET {col} = excluded.{col}, updated_at = datetime('now')"
            );
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(chat_id)
                .bind(feed_url)
                .bind(v)
                .execute(db)
                .await?;
        }
    } else {
        let sql = format!(
            "UPDATE feed_configs SET {col} = NULL, updated_at = datetime('now') WHERE chat_id = ? AND feed_url = ?"
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(chat_id)
            .bind(feed_url)
            .execute(db)
            .await?;
        sqlx::query(
            "DELETE FROM feed_configs WHERE chat_id = ? AND feed_url = ? AND interval_minutes IS NULL AND content_mode IS NULL AND source_display IS NULL AND caption_above_media IS NULL AND link_preview IS NULL AND filter_enabled = 0 AND filter_keywords = '' AND filter_mode = 'blacklist'",
        )
        .bind(chat_id)
        .bind(feed_url)
        .execute(db)
        .await?;
    }
    Ok(())
}
