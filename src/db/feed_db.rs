use chrono::Utc;
use rusqlite::{params, Connection, Row};
use crate::models::{ContentProcessor, Feed, FeedPosition, ProcessorType};

/// Adds a feed for the user, or returns the id of the user's existing feed with the same URL.
pub fn add_feed(
    conn: &Connection,
    user_id: i64,
    url: &str,
    name: Option<&str>,
    concurrency_limit: usize,
) -> rusqlite::Result<i64> {
    let next_position: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(position), -1) + 1 FROM feeds WHERE user_id = ?1",
            [user_id],
            |row| row.get(0),
        )
        .unwrap_or(0);

    conn.execute(
        "INSERT OR IGNORE INTO feeds (user_id, url, name, concurrency_limit, position, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![user_id, url, name, concurrency_limit, next_position, Utc::now().to_rfc3339()],
    )?;
    conn.query_row(
        "SELECT id FROM feeds WHERE user_id = ?1 AND url = ?2",
        params![user_id, url],
        |row| row.get(0),
    )
}

/// Returns false when the feed does not exist or belongs to another user.
pub fn update_feed(
    conn: &Connection,
    user_id: i64,
    id: i64,
    url: &str,
    name: Option<&str>,
    concurrency_limit: usize,
) -> rusqlite::Result<bool> {
    Ok(conn.execute(
        "UPDATE feeds SET url = ?1, name = ?2, concurrency_limit = ?3 WHERE id = ?4 AND user_id = ?5",
        params![url, name, concurrency_limit, id, user_id],
    )? > 0)
}

const FEED_SELECT: &str =
    "SELECT f.id, f.url, f.name, f.concurrency_limit, f.position, fp.processor, fp.custom_config,
            fc.category_id, CASE WHEN c.name IS NOT NULL THEN (c.position + 1) || '.' || c.name ELSE NULL END
     FROM feeds f
     LEFT JOIN feed_processor fp ON f.id = fp.feed_id
     LEFT JOIN feed_category fc ON f.id = fc.feed_id
     LEFT JOIN categories c ON fc.category_id = c.id";

fn feed_from_row(row: &Row<'_>) -> rusqlite::Result<Feed> {
    let feed_id: i64 = row.get(0)?;
    let processor_int: Option<i32> = row.get(5)?;
    let processor = processor_int
        .map(ProcessorType::from_i32)
        .unwrap_or(ProcessorType::Default);
    let custom_config: Option<String> = row.get(6)?;

    Ok(Feed {
        id: Some(feed_id),
        url: row.get(1)?,
        name: row.get(2)?,
        concurrency_limit: row.get(3)?,
        position: row.get(4)?,
        feed_processor: ContentProcessor {
            id: Some(feed_id),
            processor,
            custom_config,
        },
        category_id: row.get(7)?,
        category: row.get(8)?,
    })
}

pub fn get_feeds(conn: &Connection, user_id: i64) -> rusqlite::Result<Vec<Feed>> {
    let mut stmt = conn.prepare(&format!(
        "{FEED_SELECT} WHERE f.user_id = ?1 ORDER BY f.position ASC"
    ))?;
    let feeds = stmt.query_map([user_id], feed_from_row)?;
    feeds.collect()
}

pub fn get_feeds_by_category(conn: &Connection, user_id: i64, search_cat_id: i64) -> rusqlite::Result<Vec<Feed>> {
    let mut stmt = conn.prepare(&format!(
        "{FEED_SELECT} WHERE f.user_id = ?1 AND fc.category_id = ?2 ORDER BY f.position ASC"
    ))?;
    let feeds = stmt.query_map(params![user_id, search_cat_id], feed_from_row)?;
    feeds.collect()
}

pub fn reorder_feeds(conn: &Connection, user_id: i64, feed_positions: &Vec<FeedPosition>) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    {
        let mut stmt = tx.prepare("UPDATE feeds SET position = ?1 WHERE id = ?2 AND user_id = ?3")?;
        for x in feed_positions {
            stmt.execute(params![x.position, x.id, user_id])?;
        }
    }
    tx.commit()
}

/// Returns false when the feed does not exist or belongs to another user.
pub fn delete_feed(conn: &Connection, user_id: i64, id: i64) -> rusqlite::Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let deleted = tx.execute("DELETE FROM feeds WHERE id = ?1 AND user_id = ?2", params![id, user_id])?;
    if deleted > 0 {
        tx.execute("DELETE FROM feed_processor WHERE feed_id = ?1", params![id])?;
        tx.execute("DELETE FROM feed_category WHERE feed_id = ?1", params![id])?;
    }
    tx.commit()?;
    Ok(deleted > 0)
}

/// Callers must only pass a feed owned by the current user.
pub fn save_feed_processor(
    conn: &Connection,
    feed_id: i64,
    processor: ProcessorType,
    custom_config: Option<&str>,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO feed_processor (feed_id, processor, custom_config) VALUES (?1, ?2, ?3)",
        params![feed_id, processor.to_i32(), custom_config],
    )?;
    Ok(())
}

/// Callers must only pass a feed owned by the current user.
pub fn delete_feed_processor(conn: &Connection, feed_id: i64) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM feed_processor WHERE feed_id = ?1", params![feed_id])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{category_db, schema_init, user_db, LOCAL_USER_ID as USER};

    #[test]
    fn test_get_feeds_appends_category_order() {
        let conn = schema_init::init_db(":memory:").unwrap();

        let cat1_id = category_db::add_category(&conn, USER, "cat1").unwrap();
        let cat2_id = category_db::add_category(&conn, USER, "cat2").unwrap();

        let feed1_id = add_feed(&conn, USER, "https://example.com/feed1", Some("Feed 1"), 0).unwrap();
        let feed2_id = add_feed(&conn, USER, "https://example.com/feed2", Some("Feed 2"), 0).unwrap();
        let _feed3_id = add_feed(&conn, USER, "https://example.com/feed3", Some("Feed 3"), 0).unwrap();

        category_db::update_feed_category(&conn, feed1_id, Some(cat1_id)).unwrap();
        category_db::update_feed_category(&conn, feed2_id, Some(cat2_id)).unwrap();

        let feeds = get_feeds(&conn, USER).unwrap();
        assert_eq!(feeds.len(), 3);
        assert_eq!(feeds[0].category.as_deref(), Some("1.cat1"));
        assert_eq!(feeds[1].category.as_deref(), Some("2.cat2"));
        assert_eq!(feeds[2].category, None);

        let feeds_cat1 = get_feeds_by_category(&conn, USER, cat1_id).unwrap();
        assert_eq!(feeds_cat1.len(), 1);
        assert_eq!(feeds_cat1[0].category.as_deref(), Some("1.cat1"));

        let feeds_cat2 = get_feeds_by_category(&conn, USER, cat2_id).unwrap();
        assert_eq!(feeds_cat2.len(), 1);
        assert_eq!(feeds_cat2[0].category.as_deref(), Some("2.cat2"));
    }

    #[test]
    fn test_feed_crud_reorder_duplicate_and_processor() {
        let conn = schema_init::init_db(":memory:").unwrap();

        let id1 = add_feed(&conn, USER, "https://example.com/1.xml", Some("Feed 1"), 2).unwrap();
        let id2 = add_feed(&conn, USER, "https://example.com/2.xml", None, 0).unwrap();
        // Duplicate URL is ignored and resolves to the existing feed.
        assert_eq!(add_feed(&conn, USER, "https://example.com/1.xml", Some("Duplicate"), 5).unwrap(), id1);

        let feeds = get_feeds(&conn, USER).unwrap();
        assert_eq!(feeds.len(), 2);
        assert_eq!(feeds[0].position, 0);
        assert_eq!(feeds[0].concurrency_limit, 2);
        assert_eq!(feeds[0].feed_processor.processor, ProcessorType::Default);
        assert_eq!(feeds[1].name, None);
        assert_eq!(feeds[1].position, 1);

        assert!(update_feed(&conn, USER, id2, "https://example.com/2-updated.xml", Some("Feed 2"), 4).unwrap());
        save_feed_processor(&conn, id1, ProcessorType::Custom, Some("selector:\n  - article")).unwrap();
        save_feed_processor(&conn, id2, ProcessorType::TextOnly, None).unwrap();

        reorder_feeds(
            &conn,
            USER,
            &vec![
                FeedPosition { id: id2, position: 0 },
                FeedPosition { id: id1, position: 1 },
            ],
        )
        .unwrap();

        let feeds = get_feeds(&conn, USER).unwrap();
        assert_eq!(feeds[0].id, Some(id2));
        assert_eq!(feeds[0].url, "https://example.com/2-updated.xml");
        assert_eq!(feeds[0].name.as_deref(), Some("Feed 2"));
        assert_eq!(feeds[0].concurrency_limit, 4);
        assert_eq!(feeds[0].feed_processor.processor, ProcessorType::TextOnly);
        assert_eq!(feeds[1].id, Some(id1));
        assert_eq!(feeds[1].feed_processor.processor, ProcessorType::Custom);
        assert_eq!(feeds[1].feed_processor.custom_config.as_deref(), Some("selector:\n  - article"));

        delete_feed_processor(&conn, id1).unwrap();
        let feeds = get_feeds(&conn, USER).unwrap();
        let f1 = feeds.iter().find(|f| f.id == Some(id1)).unwrap();
        assert_eq!(f1.feed_processor.processor, ProcessorType::Default);
        assert_eq!(f1.feed_processor.custom_config, None);

        assert!(delete_feed(&conn, USER, id2).unwrap());
        assert_eq!(get_feeds(&conn, USER).unwrap().len(), 1);
        let orphans: i64 = conn
            .query_row("SELECT COUNT(*) FROM feed_processor WHERE feed_id = ?1", [id2], |r| r.get(0))
            .unwrap();
        assert_eq!(orphans, 0);
    }

    #[test]
    fn test_feeds_are_isolated_between_users() {
        let conn = schema_init::init_db(":memory:").unwrap();
        let other = user_db::upsert_oidc_user(
            &conn,
            &user_db::OidcIdentity {
                issuer: "https://idp.example.com".into(),
                subject: "other".into(),
                email: None,
                email_verified: false,
                name: None,
                groups: Vec::new(),
            },
            None,
        )
        .unwrap();
        let mine = add_feed(&conn, USER, "https://example.com/rss", Some("Mine"), 0).unwrap();
        let theirs = add_feed(&conn, other, "https://example.com/rss", Some("Theirs"), 0).unwrap();
        assert_ne!(mine, theirs);
        assert_eq!(get_feeds(&conn, other).unwrap()[0].position, 0);
        assert!(!update_feed(&conn, other, mine, "https://evil.example.com", None, 0).unwrap());
        reorder_feeds(&conn, other, &vec![FeedPosition { id: mine, position: 9 }]).unwrap();
        assert!(!delete_feed(&conn, other, mine).unwrap());

        let feeds = get_feeds(&conn, USER).unwrap();
        assert_eq!(feeds.len(), 1);
        assert_eq!((feeds[0].url.as_str(), feeds[0].position), ("https://example.com/rss", 0));

        // A user's feed can't be placed in another user's category.
        let their_cat = category_db::add_category(&conn, other, "Theirs").unwrap();
        assert!(category_db::update_feed_category(&conn, mine, Some(their_cat)).is_err());
    }
}
