use crate::auth::CurrentUser;
use crate::models::{AppState, Category, CreateCategoryRequest, ReorderCategoriesRequest};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use std::sync::Arc;
use crate::db::category_db;

fn internal(e: impl ToString) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

fn not_found() -> (StatusCode, String) {
    (StatusCode::NOT_FOUND, "Category not found".to_string())
}

pub async fn list_categories(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
) -> Result<Json<Vec<Category>>, (StatusCode, String)> {
    let db = state.db.lock().map_err(|_| internal("DB lock failed"))?;
    let cats = category_db::get_categories(&db, user.id).map_err(internal)?;
    Ok(Json(cats))
}

pub async fn add_category(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    Json(payload): Json<CreateCategoryRequest>,
) -> Result<StatusCode, (StatusCode, String)> {
    let db = state.db.lock().map_err(|_| internal("DB lock failed"))?;
    category_db::add_category(&db, user.id, &payload.name).map_err(internal)?;
    Ok(StatusCode::CREATED)
}

pub async fn update_category(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    Path(id): Path<i64>,
    Json(payload): Json<CreateCategoryRequest>,
) -> Result<StatusCode, (StatusCode, String)> {
    let db = state.db.lock().map_err(|_| internal("DB lock failed"))?;
    if category_db::update_category(&db, user.id, id, &payload.name).map_err(internal)? {
        Ok(StatusCode::OK)
    } else {
        Err(not_found())
    }
}

pub async fn delete_category(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, (StatusCode, String)> {
    let db = state.db.lock().map_err(|_| internal("DB lock failed"))?;
    if category_db::delete_category(&db, user.id, id).map_err(internal)? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(not_found())
    }
}

pub async fn reorder_categories(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    Json(payload): Json<ReorderCategoriesRequest>,
) -> Result<StatusCode, (StatusCode, String)> {
    let db = state.db.lock().map_err(|_| internal("DB lock failed"))?;
    category_db::reorder_categories(&db, user.id, &payload.categories).map_err(internal)?;
    Ok(StatusCode::OK)
}
