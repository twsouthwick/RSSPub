use rusqlite::{Connection, Error};

pub const MULTI_USER_VERSION: i32 = 1;

pub fn schema_version(conn: &Connection) -> Result<i32, Error> {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
}

pub fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [table],
        |row| row.get::<_, i32>(0),
    )
    .unwrap_or(0)
        > 0
}

/// Adds user ownership to every per-user table. Existing rows are assigned to the
/// local user (id 1), which an OIDC owner account can later claim.
pub fn migrate_to_multi_user(conn: &Connection) -> Result<(), Error> {
    // Table rebuilds must not cascade deletes into link tables.
    conn.pragma_update(None, "foreign_keys", false)?;
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(
        "CREATE TABLE users (
            id INTEGER PRIMARY KEY,
            issuer TEXT,
            subject TEXT,
            email TEXT,
            email_verified BOOLEAN NOT NULL DEFAULT 0,
            name TEXT,
            groups TEXT NOT NULL DEFAULT '[]',
            created_at TEXT NOT NULL,
            last_login_at TEXT,
            UNIQUE (issuer, subject)
        );
        INSERT INTO users (id, name, created_at) VALUES (1, 'Local user', strftime('%Y-%m-%dT%H:%M:%SZ', 'now'));

        CREATE TABLE sessions (
            token_hash TEXT PRIMARY KEY,
            user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            created_at TEXT NOT NULL,
            expires_at TEXT NOT NULL
        );

        CREATE TABLE api_tokens (
            id INTEGER PRIMARY KEY,
            user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            name TEXT NOT NULL,
            token_hash TEXT NOT NULL UNIQUE,
            created_at TEXT NOT NULL,
            last_used_at TEXT
        );

        CREATE TABLE oidc_pending (
            state_hash TEXT PRIMARY KEY,
            nonce TEXT NOT NULL,
            pkce_verifier TEXT NOT NULL,
            return_to TEXT,
            created_at TEXT NOT NULL
        );

        CREATE TABLE app_settings (
            key TEXT PRIMARY KEY,
            value TEXT
        );
        INSERT INTO app_settings (key, value)
            SELECT 'user_agent', trim(user_agent) FROM general_config
            WHERE id = 1 AND user_agent IS NOT NULL AND trim(user_agent) <> '';

        CREATE TABLE feeds_new (
            id INTEGER PRIMARY KEY,
            user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            url TEXT NOT NULL,
            name TEXT,
            concurrency_limit INTEGER NOT NULL DEFAULT 0,
            position INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            UNIQUE (user_id, url)
        );
        INSERT INTO feeds_new (id, user_id, url, name, concurrency_limit, position, created_at)
            SELECT id, 1, url, name, concurrency_limit, position, created_at FROM feeds;
        DROP TABLE feeds;
        ALTER TABLE feeds_new RENAME TO feeds;

        CREATE TABLE categories_new (
            id INTEGER PRIMARY KEY,
            user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            name TEXT NOT NULL,
            position INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            UNIQUE (user_id, name)
        );
        INSERT INTO categories_new (id, user_id, name, position, created_at)
            SELECT id, 1, name, position, created_at FROM categories;
        DROP TABLE categories;
        ALTER TABLE categories_new RENAME TO categories;

        CREATE TABLE schedules_new (
            id INTEGER PRIMARY KEY,
            user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            cron_expression TEXT NOT NULL,
            active BOOLEAN NOT NULL DEFAULT 1,
            schedule_type TEXT NOT NULL DEFAULT 'rss',
            timezone TEXT NOT NULL DEFAULT 'UTC',
            created_at TEXT NOT NULL,
            category_id INTEGER,
            override_to_email TEXT,
            fetch_since_hours_override INTEGER
        );
        INSERT INTO schedules_new (id, user_id, cron_expression, active, schedule_type, timezone, created_at, category_id, override_to_email, fetch_since_hours_override)
            SELECT id, 1, cron_expression, active, schedule_type, timezone, created_at, category_id, override_to_email, fetch_since_hours_override FROM schedules;
        DROP TABLE schedules;
        ALTER TABLE schedules_new RENAME TO schedules;

        CREATE TABLE read_it_later_new (
            id INTEGER PRIMARY KEY,
            user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            url TEXT NOT NULL,
            read BOOLEAN NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            UNIQUE (user_id, url)
        );
        INSERT INTO read_it_later_new (id, user_id, url, read, created_at)
            SELECT id, 1, url, read, created_at FROM read_it_later;
        DROP TABLE read_it_later;
        ALTER TABLE read_it_later_new RENAME TO read_it_later;

        CREATE TABLE email_config_new (
            user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
            smtp_host TEXT NOT NULL,
            smtp_port INTEGER NOT NULL,
            smtp_password TEXT NOT NULL,
            smtp_username TEXT NOT NULL DEFAULT '',
            email_address TEXT NOT NULL,
            to_email TEXT NOT NULL,
            enable_auto_send BOOLEAN NOT NULL DEFAULT 0
        );
        INSERT INTO email_config_new (user_id, smtp_host, smtp_port, smtp_password, smtp_username, email_address, to_email, enable_auto_send)
            SELECT 1, smtp_host, smtp_port, smtp_password, smtp_username, email_address, to_email, enable_auto_send FROM email_config WHERE id = 1;
        DROP TABLE email_config;
        ALTER TABLE email_config_new RENAME TO email_config;

        CREATE TABLE general_config_new (
            user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
            fetch_since_hours INTEGER NOT NULL DEFAULT 24,
            image_timeout_seconds INTEGER NOT NULL DEFAULT 45,
            cover_text_enabled BOOLEAN NOT NULL DEFAULT 0,
            cover_text_color TEXT NOT NULL DEFAULT 'white',
            cover_text_position TEXT NOT NULL DEFAULT 'bottom-right',
            cover_text_size TEXT NOT NULL DEFAULT 'small',
            cleanup_after_hours INTEGER NOT NULL DEFAULT 48,
            rss_title TEXT NOT NULL DEFAULT 'RSS Digest'
        );
        INSERT INTO general_config_new (user_id, fetch_since_hours, image_timeout_seconds, cover_text_enabled, cover_text_color, cover_text_position, cover_text_size, cleanup_after_hours, rss_title)
            SELECT 1, fetch_since_hours, image_timeout_seconds, cover_text_enabled, cover_text_color, cover_text_position, cover_text_size, cleanup_after_hours, rss_title FROM general_config WHERE id = 1;
        DROP TABLE general_config;
        ALTER TABLE general_config_new RENAME TO general_config;

        DELETE FROM feed_category
            WHERE feed_id NOT IN (SELECT id FROM feeds) OR category_id NOT IN (SELECT id FROM categories);
        DELETE FROM feed_processor WHERE feed_id NOT IN (SELECT id FROM feeds);
        DELETE FROM schedule_category
            WHERE schedule_id NOT IN (SELECT id FROM schedules) OR category_id NOT IN (SELECT id FROM categories);

        CREATE TRIGGER feed_category_same_user BEFORE INSERT ON feed_category
        WHEN (SELECT user_id FROM feeds WHERE id = NEW.feed_id)
            IS NOT (SELECT user_id FROM categories WHERE id = NEW.category_id)
        BEGIN SELECT RAISE(ABORT, 'feed and category belong to different users'); END;

        CREATE TRIGGER schedule_category_same_user BEFORE INSERT ON schedule_category
        WHEN (SELECT user_id FROM schedules WHERE id = NEW.schedule_id)
            IS NOT (SELECT user_id FROM categories WHERE id = NEW.category_id)
        BEGIN SELECT RAISE(ABORT, 'schedule and category belong to different users'); END;

        PRAGMA user_version = 1;",
    )?;
    tx.commit()
}

fn has_column(conn: &Connection, table: &str, column: &str) -> bool {
    conn.query_row(
        &format!(
            "SELECT count(*) FROM pragma_table_info('{}') WHERE name=?1",
            table
        ),
        [column],
        |row| row.get::<_, i32>(0),
    )
    .unwrap_or(0)
        > 0
}

pub fn ensure_column(conn: &Connection, table: &str, column: &str, definition: &str) -> Result<(), Error> {
    if !has_column(conn, table, column) {
        conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"), [])?;
    }
    Ok(())
}

pub fn migrate_general_config_cleanup_after_hours(conn: &Connection) -> Result<(), Error> {
    if !has_column(conn, "general_config", "cleanup_after_hours") {
        conn.execute(
            "ALTER TABLE general_config ADD COLUMN cleanup_after_hours INTEGER NOT NULL DEFAULT 48",
            [],
        )?;
    }

    Ok(())
}

pub fn migrate_general_config_user_agent(conn: &Connection) -> Result<(), Error> {
    if !has_column(conn, "general_config", "user_agent") {
        conn.execute(
            "ALTER TABLE general_config ADD COLUMN user_agent TEXT",
            [],
        )?;
    }

    Ok(())
}

pub fn migrate_general_config_rss_title(conn: &Connection) -> Result<(), Error> {
    if !has_column(conn, "general_config", "rss_title") {
        conn.execute(
            "ALTER TABLE general_config ADD COLUMN rss_title TEXT NOT NULL DEFAULT 'RSS Digest'",
            [],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{schema_init, LOCAL_USER_ID};
    use tempfile::NamedTempFile;

    #[test]
    fn test_has_column_and_migrations_on_legacy_table() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute(
            "CREATE TABLE general_config (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                fetch_since_hours INTEGER NOT NULL DEFAULT 24,
                image_timeout_seconds INTEGER NOT NULL DEFAULT 45
            )",
            [],
        )
        .unwrap();

        assert!(has_column(&conn, "general_config", "fetch_since_hours"));
        assert!(!has_column(&conn, "general_config", "cleanup_after_hours"));
        assert!(!has_column(&conn, "general_config", "user_agent"));

        migrate_general_config_cleanup_after_hours(&conn).unwrap();
        assert!(has_column(&conn, "general_config", "cleanup_after_hours"));
        // Idempotent second call
        migrate_general_config_cleanup_after_hours(&conn).unwrap();

        migrate_general_config_user_agent(&conn).unwrap();
        assert!(has_column(&conn, "general_config", "user_agent"));
        // Idempotent second call
        migrate_general_config_user_agent(&conn).unwrap();
    }

    #[test]
    fn test_init_db_upgrades_legacy_db_and_is_idempotent() {
        let temp = NamedTempFile::new().unwrap();
        let path = temp.path().to_str().unwrap();

        {
            let conn = Connection::open(path).unwrap();
            conn.execute(
                "CREATE TABLE schedules (
                    id INTEGER PRIMARY KEY,
                    cron_expression TEXT NOT NULL,
                    active BOOLEAN NOT NULL DEFAULT 1,
                    timezone TEXT NOT NULL DEFAULT 'UTC',
                    created_at TEXT NOT NULL
                )",
                [],
            )
            .unwrap();
            conn.execute(
                "CREATE TABLE general_config (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    fetch_since_hours INTEGER NOT NULL DEFAULT 24,
                    image_timeout_seconds INTEGER NOT NULL DEFAULT 45
                )",
                [],
            )
            .unwrap();
        }

        let conn = schema_init::init_db(path).unwrap();
        assert!(has_column(&conn, "schedules", "schedule_type"));
        assert!(has_column(&conn, "schedules", "user_id"));
        assert!(has_column(&conn, "general_config", "cleanup_after_hours"));
        assert!(has_column(&conn, "general_config", "rss_title"));
        assert_eq!(schema_version(&conn).unwrap(), MULTI_USER_VERSION);
        assert_eq!(crate::db::get_rss_title(&conn, LOCAL_USER_ID).unwrap(), "RSS Digest");
        crate::db::update_rss_title(&conn, LOCAL_USER_ID, "Daily Dispatch").unwrap();
        drop(conn);

        // Re-running init_db on already initialized DB should succeed
        let conn = schema_init::init_db(path).unwrap();
        assert_eq!(crate::db::get_rss_title(&conn, LOCAL_USER_ID).unwrap(), "Daily Dispatch");
    }

    #[test]
    fn test_multi_user_migration_preserves_legacy_data_for_local_user() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("rpub.db");
        let path = path.to_str().unwrap();
        {
            let conn = Connection::open(path).unwrap();
            schema_init::create_legacy_schema(&conn).unwrap();
            conn.execute_batch(
                "PRAGMA foreign_keys = OFF;
                 INSERT INTO feeds (id, url, name, position, created_at) VALUES (1, 'https://a/rss', 'A', 1, 't'), (2, 'https://b/rss', 'B', 0, 't');
                 INSERT INTO categories (id, name, position, created_at) VALUES (5, 'Tech', 0, 't');
                 INSERT INTO feed_category (feed_id, category_id) VALUES (1, 5), (99, 5);
                 INSERT INTO feed_processor (feed_id, processor) VALUES (2, 4);
                 INSERT INTO schedules (id, cron_expression, schedule_type, created_at) VALUES (7, '0 0 8 * * *', 'rss', 't');
                 INSERT INTO schedule_category (schedule_id, category_id) VALUES (7, 5);
                 INSERT INTO read_it_later (url, created_at) VALUES ('https://c/post', 't');
                 INSERT INTO email_config (id, smtp_host, smtp_port, smtp_password, email_address, to_email, enable_auto_send)
                     VALUES (1, 'smtp', 587, 'pw', 'from@example.com', 'to@example.com', 1);
                 INSERT INTO general_config (id, fetch_since_hours, user_agent, rss_title) VALUES (1, 12, ' Bot/1 ', 'Mine');
                 INSERT INTO domain_override (domain, processor, created_at) VALUES ('example.com', 2, 't');",
            )
            .unwrap();
        }

        let conn = schema_init::init_db(path).unwrap();
        let backups = std::fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().contains(".pre-multi-user-"))
            .count();
        assert_eq!(backups, 1);

        let feeds = crate::db::feed_db::get_feeds(&conn, LOCAL_USER_ID).unwrap();
        assert_eq!(feeds.iter().map(|f| f.id.unwrap()).collect::<Vec<_>>(), vec![2, 1]);
        assert_eq!(feeds[1].category_id, Some(5));
        assert_eq!(feeds[0].feed_processor.processor, crate::models::ProcessorType::TextOnly);
        let schedules = crate::db::get_schedules(&conn, LOCAL_USER_ID).unwrap();
        assert_eq!(schedules[0].category_ids, vec![5]);
        assert_eq!(crate::db::get_read_it_later_articles(&conn, LOCAL_USER_ID, false).unwrap().len(), 1);
        assert_eq!(crate::db::get_email_config(&conn, LOCAL_USER_ID).unwrap().unwrap().smtp_password, "pw");
        let config = crate::db::get_general_config(&conn, LOCAL_USER_ID).unwrap();
        assert_eq!((config.fetch_since_hours, config.user_agent.as_deref()), (12, Some("Bot/1")));
        assert_eq!(crate::db::get_rss_title(&conn, LOCAL_USER_ID).unwrap(), "Mine");
        assert_eq!(crate::db::get_domain_overrides(&conn).unwrap().len(), 1);
        let orphans: i64 = conn
            .query_row("SELECT COUNT(*) FROM feed_category WHERE feed_id = 99", [], |r| r.get(0))
            .unwrap();
        assert_eq!(orphans, 0);
        let fk_violations: i64 = conn
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fk_violations, 0);
    }
}
