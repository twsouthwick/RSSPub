use rusqlite::Connection;
use tracing::info;
use crate::db::migration;

pub fn init_db(path: &str) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;

    if migration::schema_version(&conn)? < migration::MULTI_USER_VERSION {
        if path != ":memory:" && migration::table_exists(&conn, "feeds") {
            let backup = format!(
                "{path}.pre-multi-user-{}.bak",
                chrono::Utc::now().format("%Y%m%d%H%M%S")
            );
            conn.execute("VACUUM INTO ?1", [&backup])?;
            info!("Backed up database to {} before multi-user migration", backup);
        }
        create_legacy_schema(&conn)?;
        migration::migrate_to_multi_user(&conn)?;
    }

    conn.pragma_update(None, "foreign_keys", true)?;
    Ok(conn)
}

pub(super) fn create_legacy_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute(
        "CREATE TABLE IF NOT EXISTS feeds (
            id INTEGER PRIMARY KEY,
            url TEXT NOT NULL UNIQUE,
            name TEXT,
            concurrency_limit INTEGER NOT NULL DEFAULT 0,
            position INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL
        )",
        [],
    )?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS schedules (
            id INTEGER PRIMARY KEY,
            cron_expression TEXT NOT NULL,
            active BOOLEAN NOT NULL DEFAULT 1,
            schedule_type TEXT NOT NULL DEFAULT 'rss',
            timezone TEXT NOT NULL DEFAULT 'UTC',
            created_at TEXT NOT NULL,
            category_id INTEGER,
            override_to_email TEXT,
            fetch_since_hours_override INTEGER
        )",
        [],
    )?;

    //For init migration ,will move it to external script
    let count: i32 = conn
        .query_row(
            "SELECT count(*) FROM pragma_table_info('schedules') WHERE name='schedule_type'",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);

    if count == 0 {
        conn.execute(
            "ALTER TABLE schedules ADD COLUMN schedule_type TEXT NOT NULL DEFAULT 'rss'",
            [],
        )?;
    }
    // Older databases may predate these optional schedule columns.
    for (column, definition) in [
        ("timezone", "TEXT NOT NULL DEFAULT 'UTC'"),
        ("category_id", "INTEGER"),
        ("override_to_email", "TEXT"),
        ("fetch_since_hours_override", "INTEGER"),
    ] {
        migration::ensure_column(conn, "schedules", column, definition)?;
    }

    conn.execute(
        "CREATE TABLE IF NOT EXISTS categories (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL UNIQUE,
            position INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL
        )",
        [],
    )?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS feed_category (
            feed_id INTEGER NOT NULL PRIMARY KEY,
            category_id INTEGER NOT NULL,
            FOREIGN KEY (feed_id) REFERENCES feeds(id) ON DELETE CASCADE,
            FOREIGN KEY (category_id) REFERENCES categories(id) ON DELETE CASCADE
        )",
        [],
    )?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS schedule_category (
            schedule_id INTEGER NOT NULL,
            category_id INTEGER NOT NULL,
            PRIMARY KEY (schedule_id, category_id),
            FOREIGN KEY (schedule_id) REFERENCES schedules(id) ON DELETE CASCADE,
            FOREIGN KEY (category_id) REFERENCES categories(id) ON DELETE CASCADE
        )",
        [],
    )?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS email_config (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            smtp_host TEXT NOT NULL,
            smtp_port INTEGER NOT NULL,
            smtp_password TEXT NOT NULL,
            smtp_username TEXT NOT NULL DEFAULT '',
            email_address TEXT NOT NULL,
            to_email TEXT NOT NULL,
            enable_auto_send BOOLEAN NOT NULL DEFAULT 0
        )",
        [],
    )?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS read_it_later (
            id INTEGER PRIMARY KEY,
            url TEXT NOT NULL UNIQUE,
            read BOOLEAN NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL
        )",
        [],
    )?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS general_config (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            fetch_since_hours INTEGER NOT NULL DEFAULT 24,
            image_timeout_seconds INTEGER NOT NULL DEFAULT 45,
            cover_text_enabled BOOLEAN NOT NULL DEFAULT 0,
            cover_text_color TEXT NOT NULL DEFAULT 'white',
            cover_text_position TEXT NOT NULL DEFAULT 'bottom-right',
            cover_text_size TEXT NOT NULL DEFAULT 'small',
            cleanup_after_hours INTEGER NOT NULL DEFAULT 48,
            user_agent TEXT,
            rss_title TEXT NOT NULL DEFAULT 'RSS Digest'
        )",
        [],
    )?;

    conn.execute(
        "CREATE TABLE IF NOT EXISTS feed_processor (
            feed_id INTEGER PRIMARY KEY,
            processor INTEGER NOT NULL DEFAULT 1,
            custom_config TEXT,
            FOREIGN KEY (feed_id) REFERENCES feeds(id) ON DELETE CASCADE
        )",
        [],
    )?;
    conn.execute(
        "CREATE TABLE IF NOT EXISTS domain_override (
            id INTEGER PRIMARY KEY,
            domain TEXT NOT NULL UNIQUE,
            processor INTEGER NOT NULL,
            custom_config TEXT,
            created_at TEXT NOT NULL
        )",
        [],
    )?;

    migration::migrate_general_config_cleanup_after_hours(conn)?;
    migration::migrate_general_config_user_agent(conn)?;
    migration::migrate_general_config_rss_title(conn)?;
    for (table, column, definition) in [
        ("feeds", "name", "TEXT"),
        ("feeds", "concurrency_limit", "INTEGER NOT NULL DEFAULT 0"),
        ("feeds", "position", "INTEGER NOT NULL DEFAULT 0"),
        ("categories", "position", "INTEGER NOT NULL DEFAULT 0"),
        ("email_config", "smtp_username", "TEXT NOT NULL DEFAULT ''"),
        ("email_config", "enable_auto_send", "BOOLEAN NOT NULL DEFAULT 0"),
        ("general_config", "cover_text_enabled", "BOOLEAN NOT NULL DEFAULT 0"),
        ("general_config", "cover_text_color", "TEXT NOT NULL DEFAULT 'white'"),
        ("general_config", "cover_text_position", "TEXT NOT NULL DEFAULT 'bottom-right'"),
        ("general_config", "cover_text_size", "TEXT NOT NULL DEFAULT 'small'"),
    ] {
        migration::ensure_column(conn, table, column, definition)?;
    }
    Ok(())
}
