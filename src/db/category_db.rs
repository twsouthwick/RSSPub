use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use crate::models::{Category, CategoryPosition};

pub fn add_category(conn: &Connection, user_id: i64, name: &str) -> rusqlite::Result<i64> {
    let next_position: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(position), -1) + 1 FROM categories WHERE user_id = ?1",
            [user_id],
            |row| row.get(0),
        )
        .unwrap_or(0);

    conn.execute(
        "INSERT INTO categories (user_id, name, position, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![user_id, name, next_position, Utc::now().to_rfc3339()],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn category_belongs_to(conn: &Connection, user_id: i64, category_id: i64) -> rusqlite::Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM categories WHERE id = ?1 AND user_id = ?2",
            params![category_id, user_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Returns false when the category does not exist or belongs to another user.
pub fn update_category(conn: &Connection, user_id: i64, id: i64, name: &str) -> rusqlite::Result<bool> {
    Ok(conn.execute(
        "UPDATE categories SET name = ?1 WHERE id = ?2 AND user_id = ?3",
        params![name, id, user_id],
    )? > 0)
}

pub fn get_categories(conn: &Connection, user_id: i64) -> rusqlite::Result<Vec<Category>> {
    let mut stmt = conn.prepare(
        "SELECT id, name, position FROM categories WHERE user_id = ?1 ORDER BY position ASC",
    )?;
    let iter = stmt.query_map([user_id], |row| {
        Ok(Category {
            id: Some(row.get(0)?),
            name: row.get(1)?,
            position: row.get(2)?,
        })
    })?;
    iter.collect()
}

pub fn get_category_names_by_ids(conn: &Connection, user_id: i64, ids: &[i64]) -> rusqlite::Result<Vec<String>> {
    let mut names = Vec::new();
    let mut stmt = conn.prepare("SELECT name FROM categories WHERE id = ?1 AND user_id = ?2")?;
    for id in ids {
        if let Some(name) = stmt.query_row(params![id, user_id], |row| row.get(0)).optional()? {
            names.push(name);
        }
    }
    Ok(names)
}

pub fn reorder_categories(conn: &Connection, user_id: i64, positions: &Vec<CategoryPosition>) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    {
        let mut stmt = tx.prepare("UPDATE categories SET position = ?1 WHERE id = ?2 AND user_id = ?3")?;
        for x in positions {
            stmt.execute(params![x.position, x.id, user_id])?;
        }
    }
    tx.commit()
}

/// Returns false when the category does not exist or belongs to another user.
pub fn delete_category(conn: &Connection, user_id: i64, id: i64) -> rusqlite::Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let deleted = tx.execute("DELETE FROM categories WHERE id = ?1 AND user_id = ?2", params![id, user_id])?;
    if deleted > 0 {
        tx.execute("DELETE FROM feed_category WHERE category_id = ?1", params![id])?;
        tx.execute("DELETE FROM schedule_category WHERE category_id = ?1", params![id])?;
    }
    tx.commit()?;
    Ok(deleted > 0)
}

/// Callers must check that the feed and category belong to the same user; the
/// database also rejects links across users.
pub fn update_feed_category(conn: &Connection, feed_id: i64, category_id: Option<i64>) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM feed_category WHERE feed_id = ?1", params![feed_id])?;
    if let Some(cat_id) = category_id {
        tx.execute("INSERT INTO feed_category (feed_id, category_id) VALUES (?1, ?2)", params![feed_id, cat_id])?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{feed_db, schema_init, LOCAL_USER_ID as USER};

    #[test]
    fn test_category_crud_reorder_and_names() {
        let conn = schema_init::init_db(":memory:").unwrap();

        let id1 = add_category(&conn, USER, "Tech").unwrap();
        let id2 = add_category(&conn, USER, "Science").unwrap();
        let id3 = add_category(&conn, USER, "World").unwrap();

        // Duplicate name fails due to UNIQUE constraint
        assert!(add_category(&conn, USER, "Tech").is_err());

        let cats = get_categories(&conn, USER).unwrap();
        assert_eq!(cats.len(), 3);
        assert_eq!(cats[0].name, "Tech");
        assert_eq!(cats[0].position, 0);
        assert_eq!(cats[1].name, "Science");
        assert_eq!(cats[1].position, 1);
        assert_eq!(cats[2].name, "World");
        assert_eq!(cats[2].position, 2);

        assert!(update_category(&conn, USER, id2, "Popular Science").unwrap());
        let names = get_category_names_by_ids(&conn, USER, &[id3, 9999, id2]).unwrap();
        assert_eq!(names, vec!["World", "Popular Science"]);
        assert!(get_category_names_by_ids(&conn, USER, &[]).unwrap().is_empty());

        reorder_categories(
            &conn,
            USER,
            &vec![
                CategoryPosition { id: id3, position: 0 },
                CategoryPosition { id: id1, position: 1 },
                CategoryPosition { id: id2, position: 2 },
            ],
        )
        .unwrap();
        let reordered = get_categories(&conn, USER).unwrap();
        assert_eq!(reordered.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["World", "Tech", "Popular Science"]);

        assert!(delete_category(&conn, USER, id1).unwrap());
        assert_eq!(get_categories(&conn, USER).unwrap().len(), 2);
    }

    #[test]
    fn test_categories_are_isolated_between_users() {
        let conn = schema_init::init_db(":memory:").unwrap();
        conn.execute(
            "INSERT INTO users (id, issuer, subject, created_at) VALUES (2, 'iss', 'sub', 'now')",
            [],
        )
        .unwrap();
        let mine = add_category(&conn, USER, "Tech").unwrap();
        // Names are unique per user only.
        let theirs = add_category(&conn, 2, "Tech").unwrap();

        assert_eq!(get_categories(&conn, 2).unwrap().len(), 1);
        assert!(category_belongs_to(&conn, USER, mine).unwrap());
        assert!(!category_belongs_to(&conn, USER, theirs).unwrap());
        assert!(!update_category(&conn, 2, mine, "Hacked").unwrap());
        assert!(!delete_category(&conn, 2, mine).unwrap());
        assert!(get_category_names_by_ids(&conn, 2, &[mine]).unwrap().is_empty());
        assert_eq!(get_category_names_by_ids(&conn, USER, &[mine]).unwrap(), vec!["Tech"]);
    }

    #[test]
    fn test_update_feed_category_assign_reassign_and_clear() {
        let conn = schema_init::init_db(":memory:").unwrap();
        let cat1 = add_category(&conn, USER, "News").unwrap();
        let cat2 = add_category(&conn, USER, "Tech").unwrap();
        let feed_id = feed_db::add_feed(&conn, USER, "https://example.com/rss", Some("Example"), 0).unwrap();

        update_feed_category(&conn, feed_id, Some(cat1)).unwrap();
        assert_eq!(feed_db::get_feeds(&conn, USER).unwrap()[0].category_id, Some(cat1));

        update_feed_category(&conn, feed_id, Some(cat2)).unwrap();
        let feeds = feed_db::get_feeds(&conn, USER).unwrap();
        assert_eq!(feeds[0].category_id, Some(cat2));
        assert_eq!(feeds[0].category.as_deref(), Some("2.Tech"));

        update_feed_category(&conn, feed_id, None).unwrap();
        let feeds = feed_db::get_feeds(&conn, USER).unwrap();
        assert_eq!(feeds[0].category_id, None);
        assert_eq!(feeds[0].category, None);
    }
}
