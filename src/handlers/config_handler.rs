use std::sync::Arc;
use axum::{extract::{State, Json}, http::StatusCode};
use crate::auth::CurrentUser;
use crate::models::{AppState, GeneralConfig};
use crate::{db, util::DEFAULT_RSS_TITLE};

pub async fn get_general_config(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
) -> Result<Json<GeneralConfig>, (StatusCode, String)> {
    let db = state.db.lock().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "DB lock failed".to_string(),
        )
    })?;

    let config = db::get_general_config(&db, user.id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(config))
}

/// Saves the user's settings. The HTTP user agent is instance-wide, so only
/// administrators can change it; it is ignored for other users.
pub async fn update_general_config(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    Json(payload): Json<GeneralConfig>,
) -> Result<StatusCode, (StatusCode, String)> {
    let db = state.db.lock().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "DB lock failed".to_string(),
        )
    })?;

    db::update_general_config(&db, user.id, &payload)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    if user.is_admin {
        db::set_user_agent(&db, payload.user_agent.as_deref())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        crate::util::client::update_client_from_config(&payload);
    }

    Ok(StatusCode::OK)
}

#[derive(serde::Deserialize, serde::Serialize)]
pub struct RssTitle {
    title: String,
}

pub async fn get_rss_title(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
) -> Result<Json<RssTitle>, (StatusCode, String)> {
    let db = state.db.lock().map_err(|_| {
        (StatusCode::INTERNAL_SERVER_ERROR, "DB lock failed".to_string())
    })?;
    let title = db::get_rss_title(&db, user.id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(RssTitle { title }))
}

pub async fn update_rss_title(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    Json(payload): Json<RssTitle>,
) -> Result<Json<RssTitle>, (StatusCode, String)> {
    let title = payload.title.trim();
    if title.chars().any(|c| c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}')) {
        return Err((StatusCode::BAD_REQUEST, "Title contains invalid characters".to_string()));
    }
    let title = if title.is_empty() { DEFAULT_RSS_TITLE } else { title };
    let db = state.db.lock().map_err(|_| {
        (StatusCode::INTERNAL_SERVER_ERROR, "DB lock failed".to_string())
    })?;
    db::update_rss_title(&db, user.id, title)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(RssTitle { title: title.to_string() }))
}
