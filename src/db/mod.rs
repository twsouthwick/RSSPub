use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Result, Transaction, params};

use crate::models::{CoverTextColor, CoverTextPosition, CoverTextSize, DomainOverride, EmailConfig, GeneralConfig, ProcessorType, ReadItLaterArticle, Schedule};

pub mod category_db;
pub mod feed_db;
mod migration;
pub mod schema_init;
pub mod user_db;

/// The user that owns all data in single-user (non-OIDC) mode and all data that
/// existed before multi-user support was added.
pub const LOCAL_USER_ID: i64 = 1;

pub fn add_schedule(
    conn: &Connection,
    user_id: i64,
    cron_expression: &str,
    schedule_type: &str,
    timezone: &str,
    category_ids: &[i64],
    override_to_email: Option<&str>,
    fetch_since_hours_override: Option<i32>,
) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO schedules (user_id, cron_expression, active, schedule_type, timezone, override_to_email, fetch_since_hours_override, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![user_id, cron_expression, true, schedule_type, timezone, override_to_email, fetch_since_hours_override, Utc::now().to_rfc3339()],
    )?;
    let schedule_id = tx.last_insert_rowid();
    save_schedule_categories(&tx, schedule_id, category_ids)?;
    tx.commit()?;
    Ok(())
}

pub fn get_schedules(conn: &Connection, user_id: i64) -> Result<Vec<Schedule>> {
    Ok(query_schedules(conn, Some(user_id))?
        .into_iter()
        .map(|(_, schedule)| schedule)
        .collect())
}

/// Returns every user's schedules with their owner, for the scheduler.
pub fn get_all_schedules(conn: &Connection) -> Result<Vec<(i64, Schedule)>> {
    query_schedules(conn, None)
}

fn query_schedules(conn: &Connection, user_id: Option<i64>) -> Result<Vec<(i64, Schedule)>> {
    let mut stmt = conn.prepare(
        "SELECT id, cron_expression, active, schedule_type, timezone, override_to_email, fetch_since_hours_override, user_id
         FROM schedules WHERE ?1 IS NULL OR user_id = ?1 ORDER BY id",
    )?;
    let schedule_iter = stmt.query_map(params![user_id], |row| {
        let id: i64 = row.get(0)?;
        Ok((
            row.get(7)?,
            Schedule {
                id: Some(id),
                cron_expression: row.get(1)?,
                active: row.get(2)?,
                schedule_type: row.get(3)?,
                timezone: row.get(4)?,
                category_ids: get_schedule_category_ids(conn, id)?,
                override_to_email: row.get(5)?,
                fetch_since_hours_override: row.get(6)?,
            },
        ))
    })?;

    let mut schedules = Vec::new();
    for schedule in schedule_iter {
        schedules.push(schedule?);
    }
    Ok(schedules)
}

/// Returns false when the schedule does not exist or belongs to another user.
pub fn update_schedule(
    conn: &Connection,
    user_id: i64,
    id: i64,
    cron_expression: &str,
    schedule_type: &str,
    timezone: &str,
    category_ids: &[i64],
    override_to_email: Option<&str>,
    fetch_since_hours_override: Option<i32>,
) -> Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let updated = tx.execute(
        "UPDATE schedules SET cron_expression = ?1, schedule_type = ?2, timezone = ?3, override_to_email = ?4, fetch_since_hours_override = ?5, category_id = NULL WHERE id = ?6 AND user_id = ?7",
        params![cron_expression, schedule_type, timezone, override_to_email, fetch_since_hours_override, id, user_id],
    )?;
    if updated == 0 {
        return Ok(false);
    }
    save_schedule_categories(&tx, id, category_ids)?;
    tx.commit()?;
    Ok(true)
}

/// Returns false when the schedule does not exist or belongs to another user.
pub fn delete_schedule(conn: &Connection, user_id: i64, id: i64) -> Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let deleted = tx.execute(
        "DELETE FROM schedules WHERE id = ?1 AND user_id = ?2",
        params![id, user_id],
    )?;
    if deleted > 0 {
        tx.execute(
            "DELETE FROM schedule_category WHERE schedule_id = ?1",
            params![id],
        )?;
    }
    tx.commit()?;
    Ok(deleted > 0)
}

fn get_schedule_category_ids(conn: &Connection, schedule_id: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT category_id FROM schedule_category WHERE schedule_id = ?1 ORDER BY category_id ASC",
    )?;
    let rows = stmt.query_map(params![schedule_id], |row| row.get(0))?;

    let mut category_ids = Vec::new();
    for row in rows {
        category_ids.push(row?);
    }
    Ok(category_ids)
}

fn save_schedule_categories(
    tx: &Transaction<'_>,
    schedule_id: i64,
    category_ids: &[i64],
) -> Result<()> {
    tx.execute(
        "DELETE FROM schedule_category WHERE schedule_id = ?1",
        params![schedule_id],
    )?;

    let mut stmt =
        tx.prepare("INSERT INTO schedule_category (schedule_id, category_id) VALUES (?1, ?2)")?;
    for category_id in category_ids {
        stmt.execute(params![schedule_id, category_id])?;
    }

    Ok(())
}

pub fn get_email_config(conn: &Connection, user_id: i64) -> Result<Option<EmailConfig>> {
    conn.query_row(
        "SELECT smtp_host, smtp_port, smtp_password, smtp_username, email_address, to_email, enable_auto_send FROM email_config WHERE user_id = ?1",
        params![user_id],
        |row| {
            Ok(EmailConfig {
                smtp_host: row.get(0)?,
                smtp_port: row.get(1)?,
                smtp_password: row.get(2)?,
                smtp_username: row.get(3).unwrap_or_default(),
                email_address: row.get(4)?,
                to_email: row.get(5)?,
                enable_auto_send: row.get(6).unwrap_or(false),
            })
        },
    )
    .optional()
}

pub fn save_email_config(conn: &Connection, user_id: i64, config: &EmailConfig) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO email_config (user_id, smtp_host, smtp_port, smtp_password, smtp_username, email_address, to_email, enable_auto_send)\
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            user_id,
            config.smtp_host,
            config.smtp_port,
            config.smtp_password,
            config.smtp_username,
            config.email_address,
            config.to_email,
            config.enable_auto_send
        ],
    )?;
    Ok(())
}

pub fn add_read_it_later_article(conn: &Connection, user_id: i64, url: &str) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO read_it_later (user_id, url, created_at) VALUES (?1, ?2, ?3)",
        params![user_id, url, Utc::now().to_rfc3339()],
    )?;
    Ok(())
}

pub fn get_read_it_later_articles(
    conn: &Connection,
    user_id: i64,
    unread_only: bool,
) -> Result<Vec<ReadItLaterArticle>> {
    let mut query = "SELECT id, url, read, created_at FROM read_it_later WHERE user_id = ?1".to_string();
    if unread_only {
        query.push_str(" AND read = 0");
    }
    query.push_str(" ORDER BY created_at DESC");

    let mut stmt = conn.prepare(&query)?;
    let article_iter = stmt.query_map(params![user_id], |row| {
        Ok(ReadItLaterArticle {
            id: Some(row.get(0)?),
            url: row.get(1)?,
            read: row.get(2)?,
            created_at: row.get(3)?,
        })
    })?;

    let mut articles = Vec::new();
    for article in article_iter {
        articles.push(article?);
    }
    Ok(articles)
}

/// Returns false when the article does not exist or belongs to another user.
pub fn update_read_it_later_status(conn: &Connection, user_id: i64, id: i64, read: bool) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE read_it_later SET read = ?1 WHERE id = ?2 AND user_id = ?3",
        params![read, id, user_id],
    )? > 0)
}

/// Returns false when the article does not exist or belongs to another user.
pub fn delete_read_it_later_article(conn: &Connection, user_id: i64, id: i64) -> Result<bool> {
    Ok(conn.execute(
        "DELETE FROM read_it_later WHERE id = ?1 AND user_id = ?2",
        params![id, user_id],
    )? > 0)
}

pub fn mark_articles_as_read(conn: &Connection, user_id: i64, ids: &[i64]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }

    let tx = conn.unchecked_transaction()?;
    {
        let mut stmt = tx.prepare("UPDATE read_it_later SET read = 1 WHERE id = ?1 AND user_id = ?2")?;
        for id in ids {
            stmt.execute(params![id, user_id])?;
        }
    }
    tx.commit()
}

pub fn get_general_config(conn: &Connection, user_id: i64) -> Result<GeneralConfig> {
    let mut stmt = conn.prepare_cached(
        "SELECT fetch_since_hours, image_timeout_seconds, cover_text_enabled, cover_text_color, cover_text_position, cover_text_size, cleanup_after_hours FROM general_config WHERE user_id = ?1",
    )?;
    let mut config = stmt
        .query_row(params![user_id], |row| {
            let cover_text_color = row
                .get_ref(3)
                .ok()
                .and_then(|v| v.as_str().ok())
                .unwrap_or("white");
            let cover_text_position = row
                .get_ref(4)
                .ok()
                .and_then(|v| v.as_str().ok())
                .unwrap_or("bottom-right");
            let cover_text_size = row
                .get_ref(5)
                .ok()
                .and_then(|v| v.as_str().ok())
                .unwrap_or("small");

            Ok(GeneralConfig {
                fetch_since_hours: row.get(0)?,
                image_timeout_seconds: row.get(1)?,
                cover_text_enabled: row.get(2).unwrap_or(false),
                cover_text_color: CoverTextColor::from_db(cover_text_color),
                cover_text_position: CoverTextPosition::from_db(cover_text_position),
                cover_text_size: CoverTextSize::from_db(cover_text_size),
                cleanup_after_hours: row.get(6).unwrap_or(48),
                user_agent: None,
            })
        })
        .optional()?
        .unwrap_or_default();
    config.user_agent = get_user_agent(conn)?;

    Ok(config)
}

/// Saves the user's settings. The instance-wide user agent is stored separately with
/// [`set_user_agent`].
pub fn update_general_config(conn: &Connection, user_id: i64, config: &GeneralConfig) -> Result<()> {
    conn.execute(
        "INSERT INTO general_config (user_id, fetch_since_hours, image_timeout_seconds, cover_text_enabled, cover_text_color, cover_text_position, cover_text_size, cleanup_after_hours)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(user_id) DO UPDATE SET
             fetch_since_hours = excluded.fetch_since_hours,
             image_timeout_seconds = excluded.image_timeout_seconds,
             cover_text_enabled = excluded.cover_text_enabled,
             cover_text_color = excluded.cover_text_color,
             cover_text_position = excluded.cover_text_position,
             cover_text_size = excluded.cover_text_size,
             cleanup_after_hours = excluded.cleanup_after_hours",
        params![
            user_id,
            config.fetch_since_hours,
            config.image_timeout_seconds,
            config.cover_text_enabled,
            config.cover_text_color.as_str(),
            config.cover_text_position.as_str(),
            config.cover_text_size.as_str(),
            config.cleanup_after_hours,
        ],
    )?;
    Ok(())
}

pub fn get_user_agent(conn: &Connection) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM app_settings WHERE key = 'user_agent'", [], |row| row.get(0))
        .optional()?
        .flatten())
}

pub fn set_user_agent(conn: &Connection, user_agent: Option<&str>) -> Result<()> {
    match user_agent.map(str::trim).filter(|ua| !ua.is_empty()) {
        Some(ua) => conn.execute(
            "INSERT INTO app_settings (key, value) VALUES ('user_agent', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [ua],
        )?,
        None => conn.execute("DELETE FROM app_settings WHERE key = 'user_agent'", [])?,
    };
    Ok(())
}

pub fn get_rss_title(conn: &Connection, user_id: i64) -> Result<String> {
    Ok(conn
        .query_row("SELECT rss_title FROM general_config WHERE user_id = ?1", [user_id], |row| row.get(0))
        .optional()?
        .unwrap_or_else(|| crate::util::DEFAULT_RSS_TITLE.to_string()))
}

pub fn update_rss_title(conn: &Connection, user_id: i64, title: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO general_config (user_id, rss_title) VALUES (?1, ?2)
         ON CONFLICT(user_id) DO UPDATE SET rss_title = excluded.rss_title",
        params![user_id, title],
    )?;
    Ok(())
}

pub fn add_domain_override(
    conn: &Connection,
    domain: &str,
    processor: ProcessorType,
    custom_config: Option<&str>,
) -> Result<i64> {
    conn.execute(
        "INSERT OR REPLACE INTO domain_override (domain, processor, custom_config, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![domain.to_lowercase(), processor.to_i32(), custom_config, Utc::now().to_rfc3339()],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn get_domain_overrides(conn: &Connection) -> Result<Vec<DomainOverride>> {
    let mut stmt = conn.prepare("SELECT id, domain, processor, custom_config, created_at FROM domain_override ORDER BY created_at DESC")?;
    let iter = stmt.query_map([], |row| {
        let processor_int: i32 = row.get(2)?;
        Ok(DomainOverride {
            id: Some(row.get(0)?),
            domain: row.get(1)?,
            processor: ProcessorType::from_i32(processor_int),
            custom_config: row.get(3)?,
            created_at: row.get(4)?,
        })
    })?;

    let mut overrides = Vec::new();
    for item in iter {
        overrides.push(item?);
    }
    Ok(overrides)
}

pub fn delete_domain_override(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM domain_override WHERE id = ?1", params![id])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER: i64 = LOCAL_USER_ID;

    fn second_user(conn: &Connection) -> i64 {
        user_db::upsert_oidc_user(
            conn,
            &user_db::OidcIdentity {
                issuer: "https://idp.example.com".into(),
                subject: "other".into(),
                email: Some("other@example.com".into()),
                email_verified: true,
                name: None,
                groups: Vec::new(),
            },
            None,
        )
        .unwrap()
    }

    #[test]
    fn test_get_general_config_default() {
        let conn = schema_init::init_db(":memory:").unwrap();

        let config = get_general_config(&conn, USER).unwrap();
        assert_eq!(config, GeneralConfig::default());
        assert_eq!(config.fetch_since_hours, 24);
        assert_eq!(config.image_timeout_seconds, 45);
        assert_eq!(config.cover_text_enabled, false);
        assert_eq!(config.cover_text_color, CoverTextColor::White);
        assert_eq!(config.cover_text_position, CoverTextPosition::BottomRight);
        assert_eq!(config.cover_text_size, CoverTextSize::Small);
        assert_eq!(config.cleanup_after_hours, 48);
        assert_eq!(config.user_agent, None);
    }

    #[test]
    fn test_update_general_config() {
        let conn = schema_init::init_db(":memory:").unwrap();
        assert_eq!(get_rss_title(&conn, USER).unwrap(), "RSS Digest");
        update_rss_title(&conn, USER, "Daily Dispatch").unwrap();

        let new_config = GeneralConfig {
            fetch_since_hours: 48,
            image_timeout_seconds: 60,
            cover_text_enabled: true,
            cover_text_color: CoverTextColor::Black,
            cover_text_position: CoverTextPosition::TopLeft,
            cover_text_size: CoverTextSize::Large,
            cleanup_after_hours: 72,
            user_agent: None,
        };

        update_general_config(&conn, USER, &new_config).unwrap();
        set_user_agent(&conn, Some("MyTestAgent/1.0")).unwrap();

        let fetched_config = get_general_config(&conn, USER).unwrap();
        assert_eq!(fetched_config.fetch_since_hours, 48);
        assert_eq!(fetched_config.image_timeout_seconds, 60);
        assert_eq!(fetched_config.cover_text_enabled, true);
        assert_eq!(fetched_config.cover_text_color, CoverTextColor::Black);
        assert_eq!(fetched_config.cover_text_position, CoverTextPosition::TopLeft);
        assert_eq!(fetched_config.cover_text_size, CoverTextSize::Large);
        assert_eq!(fetched_config.cleanup_after_hours, 72);
        assert_eq!(fetched_config.user_agent, Some("MyTestAgent/1.0".to_string()));

        let updated_config = GeneralConfig {
            fetch_since_hours: 12,
            image_timeout_seconds: 30,
            cover_text_enabled: false,
            cover_text_color: CoverTextColor::White,
            cover_text_position: CoverTextPosition::BottomRight,
            cover_text_size: CoverTextSize::Small,
            cleanup_after_hours: 24,
            user_agent: None,
        };
        update_general_config(&conn, USER, &updated_config).unwrap();
        set_user_agent(&conn, Some("   ")).unwrap();

        let fetched_config_2 = get_general_config(&conn, USER).unwrap();
        assert_eq!(fetched_config_2, updated_config);
        assert_eq!(get_rss_title(&conn, USER).unwrap(), "Daily Dispatch");
    }

    #[test]
    fn test_general_config_and_title_are_per_user() {
        let conn = schema_init::init_db(":memory:").unwrap();
        let other = second_user(&conn);
        update_rss_title(&conn, USER, "Mine").unwrap();
        update_general_config(
            &conn,
            USER,
            &GeneralConfig { fetch_since_hours: 6, ..Default::default() },
        )
        .unwrap();
        set_user_agent(&conn, Some("Shared/1.0")).unwrap();

        assert_eq!(get_rss_title(&conn, other).unwrap(), "RSS Digest");
        let other_config = get_general_config(&conn, other).unwrap();
        assert_eq!(other_config.fetch_since_hours, 24);
        assert_eq!(other_config.user_agent.as_deref(), Some("Shared/1.0"));
    }

    #[test]
    fn test_schedules_crud_with_categories_and_overrides() {
        let conn = schema_init::init_db(":memory:").unwrap();
        let cat1 = category_db::add_category(&conn, USER, "Tech").unwrap();
        let cat2 = category_db::add_category(&conn, USER, "News").unwrap();

        add_schedule(
            &conn,
            USER,
            "0 30 8 * * *",
            "rss",
            "UTC",
            &[cat2, cat1],
            Some("kindle@example.com"),
            Some(12),
        )
        .unwrap();

        let schedules = get_schedules(&conn, USER).unwrap();
        assert_eq!(schedules.len(), 1);
        let sched = &schedules[0];
        let sched_id = sched.id.unwrap();
        assert_eq!(sched.cron_expression, "0 30 8 * * *");
        assert!(sched.active);
        assert_eq!(sched.schedule_type, "rss");
        assert_eq!(sched.timezone, "UTC");
        assert_eq!(sched.category_ids, vec![cat1, cat2]);
        assert_eq!(sched.override_to_email.as_deref(), Some("kindle@example.com"));
        assert_eq!(sched.fetch_since_hours_override, Some(12));

        assert!(update_schedule(
            &conn,
            USER,
            sched_id,
            "0 0 9 * * *",
            "read_it_later",
            "America/New_York",
            &[cat1],
            None,
            None,
        )
        .unwrap());

        let updated = get_schedules(&conn, USER).unwrap();
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].cron_expression, "0 0 9 * * *");
        assert_eq!(updated[0].schedule_type, "read_it_later");
        assert_eq!(updated[0].timezone, "America/New_York");
        assert_eq!(updated[0].category_ids, vec![cat1]);
        assert_eq!(updated[0].override_to_email, None);
        assert_eq!(updated[0].fetch_since_hours_override, None);

        assert!(delete_schedule(&conn, USER, sched_id).unwrap());
        assert!(get_schedules(&conn, USER).unwrap().is_empty());
        let remaining_links: i64 = conn
            .query_row("SELECT COUNT(*) FROM schedule_category", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining_links, 0);
    }

    #[test]
    fn test_schedules_are_isolated_between_users() {
        let conn = schema_init::init_db(":memory:").unwrap();
        let other = second_user(&conn);
        let mine = category_db::add_category(&conn, USER, "Tech").unwrap();
        add_schedule(&conn, USER, "0 0 8 * * *", "rss", "UTC", &[mine], None, None).unwrap();
        let id = get_schedules(&conn, USER).unwrap()[0].id.unwrap();

        assert!(get_schedules(&conn, other).unwrap().is_empty());
        assert!(!update_schedule(&conn, other, id, "0 0 9 * * *", "rss", "UTC", &[], None, None).unwrap());
        assert!(!delete_schedule(&conn, other, id).unwrap());
        assert_eq!(get_schedules(&conn, USER).unwrap()[0].category_ids, vec![mine]);

        // Another user's schedule can't be linked to this user's category.
        assert!(add_schedule(&conn, other, "0 0 8 * * *", "rss", "UTC", &[mine], None, None).is_err());
        assert!(get_schedules(&conn, other).unwrap().is_empty());

        let all = get_all_schedules(&conn).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].0, USER);
    }

    #[test]
    fn test_email_config_crud() {
        let conn = schema_init::init_db(":memory:").unwrap();
        let other = second_user(&conn);
        assert!(get_email_config(&conn, USER).unwrap().is_none());

        let cfg = EmailConfig {
            smtp_host: "smtp.example.com".to_string(),
            smtp_port: 587,
            smtp_password: "secret".to_string(),
            email_address: "from@example.com".to_string(),
            smtp_username: "smtpuser".to_string(),
            to_email: "to@example.com".to_string(),
            enable_auto_send: true,
        };
        save_email_config(&conn, USER, &cfg).unwrap();
        assert!(get_email_config(&conn, other).unwrap().is_none());

        let loaded = get_email_config(&conn, USER).unwrap().unwrap();
        assert_eq!(loaded.smtp_host, "smtp.example.com");
        assert_eq!(loaded.smtp_port, 587);
        assert_eq!(loaded.smtp_password, "secret");
        assert_eq!(loaded.smtp_username, "smtpuser");
        assert_eq!(loaded.email_address, "from@example.com");
        assert_eq!(loaded.to_email, "to@example.com");
        assert!(loaded.enable_auto_send);

        let mut updated = loaded;
        updated.enable_auto_send = false;
        updated.smtp_port = 465;
        save_email_config(&conn, USER, &updated).unwrap();

        let loaded2 = get_email_config(&conn, USER).unwrap().unwrap();
        assert!(!loaded2.enable_auto_send);
        assert_eq!(loaded2.smtp_port, 465);
    }

    #[test]
    fn test_read_it_later_crud_and_batch_mark_read() {
        let conn = schema_init::init_db(":memory:").unwrap();

        add_read_it_later_article(&conn, USER, "https://example.com/a").unwrap();
        // Duplicate URL ignored
        add_read_it_later_article(&conn, USER, "https://example.com/a").unwrap();
        add_read_it_later_article(&conn, USER, "https://example.com/b").unwrap();
        add_read_it_later_article(&conn, USER, "https://example.com/c").unwrap();

        let all = get_read_it_later_articles(&conn, USER, false).unwrap();
        assert_eq!(all.len(), 3);
        assert!(all.iter().all(|a| !a.read));

        let id_a = all.iter().find(|a| a.url.ends_with("/a")).unwrap().id.unwrap();
        let id_b = all.iter().find(|a| a.url.ends_with("/b")).unwrap().id.unwrap();
        let id_c = all.iter().find(|a| a.url.ends_with("/c")).unwrap().id.unwrap();

        assert!(update_read_it_later_status(&conn, USER, id_a, true).unwrap());
        let unread = get_read_it_later_articles(&conn, USER, true).unwrap();
        assert_eq!(unread.len(), 2);
        assert!(unread.iter().all(|a| a.id != Some(id_a)));

        // Empty slice is a no-op
        mark_articles_as_read(&conn, USER, &[]).unwrap();
        assert_eq!(get_read_it_later_articles(&conn, USER, true).unwrap().len(), 2);

        mark_articles_as_read(&conn, USER, &[id_b, id_c]).unwrap();
        assert!(get_read_it_later_articles(&conn, USER, true).unwrap().is_empty());

        assert!(delete_read_it_later_article(&conn, USER, id_a).unwrap());
        assert_eq!(get_read_it_later_articles(&conn, USER, false).unwrap().len(), 2);
    }

    #[test]
    fn test_read_it_later_is_isolated_between_users() {
        let conn = schema_init::init_db(":memory:").unwrap();
        let other = second_user(&conn);
        add_read_it_later_article(&conn, USER, "https://example.com/a").unwrap();
        // The same URL may be saved independently by another user.
        add_read_it_later_article(&conn, other, "https://example.com/a").unwrap();
        let mine = get_read_it_later_articles(&conn, USER, false).unwrap();
        let theirs = get_read_it_later_articles(&conn, other, false).unwrap();
        assert_eq!((mine.len(), theirs.len()), (1, 1));
        let id = mine[0].id.unwrap();

        assert!(!update_read_it_later_status(&conn, other, id, true).unwrap());
        mark_articles_as_read(&conn, other, &[id]).unwrap();
        assert!(!delete_read_it_later_article(&conn, other, id).unwrap());
        assert_eq!(get_read_it_later_articles(&conn, USER, true).unwrap().len(), 1);
    }

    #[test]
    fn test_domain_overrides_crud_and_lowercasing() {
        let conn = schema_init::init_db(":memory:").unwrap();

        let _id1 = add_domain_override(&conn, "EXAMPLE.COM", ProcessorType::DomSmoothie, None).unwrap();
        let id2 = add_domain_override(
            &conn,
            "Example.com",
            ProcessorType::Custom,
            Some("selector:\n  - main"),
        )
        .unwrap();

        let overrides = get_domain_overrides(&conn).unwrap();
        assert_eq!(overrides.len(), 1);
        assert_eq!(overrides[0].domain, "example.com");
        assert_eq!(overrides[0].processor, ProcessorType::Custom);
        assert_eq!(overrides[0].custom_config.as_deref(), Some("selector:\n  - main"));

        delete_domain_override(&conn, id2).unwrap();
        assert!(get_domain_overrides(&conn).unwrap().is_empty());
    }
}
