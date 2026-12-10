use crate::auth::CurrentUser;
use crate::models::{
    AddReadItLaterRequest, AppState, ReadItLaterArticle, UpdateReadItLaterStatusRequest,
};
use crate::{db, scheduler};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use reqwest::Url;
use std::sync::Arc;
use tracing::info;

fn internal(e: impl ToString) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

fn not_found() -> (StatusCode, String) {
    (StatusCode::NOT_FOUND, "Article not found".to_string())
}

pub async fn list_read_it_later(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
) -> Result<Json<Vec<ReadItLaterArticle>>, (StatusCode, String)> {
    let db = state.db.lock().map_err(|_| internal("DB lock failed"))?;
    let articles = db::get_read_it_later_articles(&db, user.id, false).map_err(internal)?;
    Ok(Json(articles))
}

pub async fn add_read_it_later(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    Json(payload): Json<AddReadItLaterRequest>,
) -> Result<StatusCode, (StatusCode, String)> {
    if !is_valid_web_url(&payload.url) {
        return Ok(StatusCode::BAD_REQUEST);
    }
    let db = state.db.lock().map_err(|_| internal("DB lock failed"))?;
    db::add_read_it_later_article(&db, user.id, &payload.url).map_err(internal)?;
    Ok(StatusCode::CREATED)
}

fn is_valid_web_url(input: &str) -> bool {
    match Url::parse(input) {
        Ok(parsed_url) => parsed_url.scheme() == "http" || parsed_url.scheme() == "https",
        Err(_) => false,
    }
}

pub async fn update_read_it_later_status(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    Path(id): Path<i64>,
    Json(payload): Json<UpdateReadItLaterStatusRequest>,
) -> Result<StatusCode, (StatusCode, String)> {
    let db = state.db.lock().map_err(|_| internal("DB lock failed"))?;
    if db::update_read_it_later_status(&db, user.id, id, payload.read).map_err(internal)? {
        Ok(StatusCode::OK)
    } else {
        Err(not_found())
    }
}

pub async fn delete_read_it_later(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, (StatusCode, String)> {
    let db = state.db.lock().map_err(|_| internal("DB lock failed"))?;
    if db::delete_read_it_later_article(&db, user.id, id).map_err(internal)? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(not_found())
    }
}

pub async fn deliver_read_it_later(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
) -> Result<StatusCode, (StatusCode, String)> {
    info!("Received request to deliver Read It Later articles");

    let has_unread = {
        let db = state.db.lock().map_err(|_| internal("DB lock failed"))?;
        !db::get_read_it_later_articles(&db, user.id, true)
            .map_err(internal)?
            .is_empty()
    };

    if !has_unread {
        return Err((
            StatusCode::BAD_REQUEST,
            "No unread articles to deliver.".to_string(),
        ));
    }

    let db_clone = state.db.clone();
    tokio::spawn(async move {
        info!("Starting background Read It Later EPUB generation...");
        if let Err(e) = scheduler::run_read_it_later_generation(db_clone, user.id, None).await {
            tracing::error!("Failed to generate EPUB: {}", e);
        }
    });

    Ok(StatusCode::ACCEPTED)
}

#[cfg(test)]
mod tests {
    use super::is_valid_web_url;

    #[test]
    fn test_is_valid_web_url() {
        assert!(is_valid_web_url("https://example.com/article?id=1"));
        assert!(is_valid_web_url("http://localhost:3000/post"));
        assert!(!is_valid_web_url("ftp://example.com/file"));
        assert!(!is_valid_web_url("javascript:alert(1)"));
        assert!(!is_valid_web_url("not a url"));
        assert!(!is_valid_web_url(""));
    }
}

