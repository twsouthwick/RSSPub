use crate::auth::CurrentUser;
use crate::models::{AppState, Feed, FeedRequest, ProcessorType, ReorderFeedsRequest};
use axum::extract::{Multipart, Path, State};
use axum::http::StatusCode;
use axum::Json;
use rusqlite::Connection;
use std::sync::Arc;
use crate::db::{category_db, feed_db};

fn internal(e: impl ToString) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

fn lock_failed() -> (StatusCode, String) {
    internal("DB lock failed")
}

fn check_category(conn: &Connection, user: &CurrentUser, payload: &FeedRequest) -> Result<(), (StatusCode, String)> {
    if let Some(category_id) = payload.category.as_ref().and_then(|c| c.id) {
        if !category_db::category_belongs_to(conn, user.id, category_id).map_err(internal)? {
            return Err((StatusCode::BAD_REQUEST, "Unknown category".to_string()));
        }
    }
    Ok(())
}

pub async fn list_feeds(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
) -> Result<Json<Vec<Feed>>, (StatusCode, String)> {
    let db = state.db.lock().map_err(|_| lock_failed())?;
    let feeds = feed_db::get_feeds(&db, user.id).map_err(internal)?;
    Ok(Json(feeds))
}

pub async fn add_feed(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    Json(payload): Json<FeedRequest>,
) -> Result<StatusCode, (StatusCode, String)> {
    let db = state.db.lock().map_err(|_| lock_failed())?;
    check_category(&db, &user, &payload)?;

    let feed_id = feed_db::add_feed(
        &db,
        user.id,
        &payload.url,
        payload.name.as_deref(),
        payload.concurrency_limit,
    )
    .map_err(internal)?;

    if let Some(processor) = payload.processor {
        if processor != ProcessorType::Default {
            let _ = feed_db::save_feed_processor(&db, feed_id, processor, payload.custom_config.as_deref());
        }
    }
    if let Some(category) = &payload.category {
        let _ = category_db::update_feed_category(&db, feed_id, category.id);
    }
    Ok(StatusCode::CREATED)
}

pub async fn update_feed(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    Path(id): Path<i64>,
    Json(payload): Json<FeedRequest>,
) -> Result<StatusCode, (StatusCode, String)> {
    let db = state.db.lock().map_err(|_| lock_failed())?;
    check_category(&db, &user, &payload)?;

    if !feed_db::update_feed(
        &db,
        user.id,
        id,
        &payload.url,
        payload.name.as_deref(),
        payload.concurrency_limit,
    )
    .map_err(internal)?
    {
        return Err((StatusCode::NOT_FOUND, "Feed not found".to_string()));
    }

    if let Some(processor) = payload.processor {
        if processor == ProcessorType::Default {
            feed_db::delete_feed_processor(&db, id).map_err(internal)?;
        } else {
            feed_db::save_feed_processor(&db, id, processor, payload.custom_config.as_deref())
                .map_err(internal)?;
        }
    }

    if let Some(category) = &payload.category {
        let _ = category_db::update_feed_category(&db, id, category.id);
    }

    Ok(StatusCode::OK)
}

pub async fn delete_feed(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, (StatusCode, String)> {
    let db = state.db.lock().map_err(|_| lock_failed())?;
    if feed_db::delete_feed(&db, user.id, id).map_err(internal)? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((StatusCode::NOT_FOUND, "Feed not found".to_string()))
    }
}

pub async fn reorder_feeds(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    Json(payload): Json<ReorderFeedsRequest>,
) -> Result<StatusCode, (StatusCode, String)> {
    let db = state.db.lock().map_err(|_| lock_failed())?;
    feed_db::reorder_feeds(&db, user.id, &payload.feeds).map_err(internal)?;
    Ok(StatusCode::OK)
}

pub async fn import_opml(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    mut multipart: Multipart,
) -> Result<StatusCode, (StatusCode, String)> {
    while let Some(field) = multipart.next_field().await.map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            format!("Failed to read multipart field: {}", e),
        )
    })? {
        let name = field.name().unwrap_or("").to_string();
        if name == "file" {
            let data = field.bytes().await.map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Failed to read field bytes: {}", e),
                )
            })?;

            let opml_str = String::from_utf8(data.to_vec()).map_err(|e| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("Invalid UTF-8 sequence: {}", e),
                )
            })?;

            let document = opml::OPML::from_str(&opml_str).map_err(|e| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("Failed to parse OPML: {}", e),
                )
            })?;

            let db = state.db.lock().map_err(|_| lock_failed())?;

            for outline in document.body.outlines {
                if let Some(xml_url) = outline.xml_url {
                    let _ = feed_db::add_feed(&db, user.id, &xml_url, Some(&outline.text), 0);
                }

                for child in outline.outlines {
                    if let Some(xml_url) = child.xml_url {
                        let _ = feed_db::add_feed(&db, user.id, &xml_url, Some(&child.text), 0);
                    }
                }
            }

            return Ok(StatusCode::CREATED);
        }
    }

    Err((StatusCode::BAD_REQUEST, "No file field found".to_string()))
}
