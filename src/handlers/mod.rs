use crate::auth::CurrentUser;
use crate::opds;
use crate::util;
use axum::{
    extract::{Multipart, Request},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use tokio::io::AsyncWriteExt;
use tower::ServiceExt;
use tower_http::services::ServeFile;
use tracing::{info};

pub mod download_handler;
pub mod feed_handler;
pub mod schedule_handler;
pub mod read_it_later_handler;
pub mod auth_handler;
pub mod email_handler;
pub mod config_handler;
pub mod domain_override_handler;
pub mod category_handler;

pub async fn opds_handler(user: CurrentUser, headers: HeaderMap) -> Result<impl IntoResponse, (StatusCode, String)> {
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("127.0.0.1:3000");

    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("http");

    let base_url = format!("{}://{}", scheme, host);

    let xml = opds::generate_opds_feed(&base_url, &util::user_epub_dir(user.id))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut response_headers = HeaderMap::new();
    response_headers.insert(
        header::CONTENT_TYPE,
        "application/atom+xml;profile=opds-catalog;kind=navigation"
            .parse()
            .unwrap(),
    );

    Ok((response_headers, xml))
}

/// Returns the cover used for the current user's EPUBs.
pub async fn get_cover(user: CurrentUser, request: Request) -> Result<Response, (StatusCode, String)> {
    let response = ServeFile::new(util::user_cover_path(user.id))
        .oneshot(request)
        .await
        .unwrap_or_else(|never| match never {});
    let mut response = response.into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
    Ok(response)
}

pub async fn upload_cover(user: CurrentUser, mut multipart: Multipart) -> Result<StatusCode, (StatusCode, String)> {
    while let Some(field) = multipart.next_field().await.map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            format!("Failed to read multipart field: {}", e),
        )
    })? {
        let name = field.name().unwrap_or("").to_string();
        if name == "cover" {
            let data = field.bytes().await.map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Failed to read field bytes: {}", e),
                )
            })?;

            if data.is_empty() {
                return Err((StatusCode::BAD_REQUEST, "Empty file".to_string()));
            }

            let path = util::user_custom_cover_path(user.id);
            if let Some(parent) = path.parent() {
                tokio::fs::create_dir_all(parent).await.map_err(|e| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("Failed to create cover directory: {}", e),
                    )
                })?;
            }
            let mut file = tokio::fs::File::create(&path).await.map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Failed to create file: {}", e),
                )
            })?;

            file.write_all(&data).await.map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Failed to write file: {}", e),
                )
            })?;

            info!("Cover image updated successfully");
            return Ok(StatusCode::OK);
        }
    }

    Err((StatusCode::BAD_REQUEST, "No cover file found".to_string()))
}

