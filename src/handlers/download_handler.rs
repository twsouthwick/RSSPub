use std::path::Path as FsPath;
use std::sync::{Arc, LazyLock};
use axum::body::Body;
use axum::Json;
use axum::http::{header, Request, StatusCode};
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use regex::Regex;
use tower::ServiceExt;
use tower_http::services::ServeFile;
use tracing::info;
use crate::auth::CurrentUser;
use crate::models::{AppState, GenerateRequest};
use crate::{email, processor, util};
use crate::db::feed_db;

pub async fn list_downloads(user: CurrentUser) -> Result<Json<Vec<String>>, (StatusCode, String)> {
    list_downloads_in_dir(&util::user_epub_dir(user.id)).await
}

async fn list_downloads_in_dir(dir_path: &FsPath) -> Result<Json<Vec<String>>, (StatusCode, String)> {
    let mut files = Vec::new();
    let mut entries = match tokio::fs::read_dir(dir_path).await {
        Ok(entries) => entries,
        // Users who haven't generated anything yet have no directory.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Json(files)),
        Err(e) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to read downloads: {}", e),
            ))
        }
    };

    while let Some(entry) = entries.next_entry().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to read entry: {}", e),
        )
    })? {
        if let Ok(name) = entry.file_name().into_string() {
            if name.ends_with(".epub") {
                files.push(name);
            }
        }
    }

    files.sort_by(|a, b| b.cmp(a));
    Ok(Json(files))
}

/// Serves one of the current user's EPUBs.
pub async fn serve_epub(
    user: CurrentUser,
    Path(filename): Path<String>,
    request: Request<Body>,
) -> Result<Response, (StatusCode, String)> {
    if !util::is_safe_epub_name(&filename) {
        return Err((StatusCode::NOT_FOUND, "Not found".to_string()));
    }
    let path = util::user_epub_dir(user.id).join(&filename);
    let response = ServeFile::new(path)
        .oneshot(request)
        .await
        .unwrap_or_else(|never| match never {});
    Ok(response.into_response())
}

pub async fn generate_epub_adhoc(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    Json(payload): Json<GenerateRequest>,
) -> Result<StatusCode, (StatusCode, String)> {
    info!("Received request to generate EPUB");

    let feeds_to_fetch = if payload.feeds.is_empty() {
        let db = state.db.lock().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "DB lock failed".to_string(),
            )
        })?;
        feed_db::get_feeds(&db, user.id).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    } else {
        payload.feeds
    };

    if feeds_to_fetch.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "No feeds provided and no stored feeds found.".to_string(),
        ));
    }

    let db_clone = state.db.clone();

    tokio::spawn(async move {
        info!("Starting background EPUB generation...");
        let output_dir = util::user_epub_dir(user.id);
        match processor::generate_and_save(user.id, feeds_to_fetch, &db_clone, &output_dir, None, None).await
        {
            Ok(filename) => {
                info!("Background generation completed successfully: {}", filename);
                let _ = email::check_and_send_email(db_clone, user.id, &filename, None).await;
            }
            Err(e) => {
                tracing::error!("Failed to error: {}", e);
            }
        }
    });

    Ok(StatusCode::ACCEPTED)
}

pub async fn download_latest_rss(user: CurrentUser) -> Result<Response, (StatusCode, String)> {
    download_latest_in_dir(&util::user_epub_dir(user.id), false).await
}

pub async fn download_latest_readlater(user: CurrentUser) -> Result<Response, (StatusCode, String)> {
    download_latest_in_dir(&util::user_epub_dir(user.id), true).await
}

async fn download_latest_in_dir(
    dir_path: &FsPath,
    read_it_later: bool,
) -> Result<Response, (StatusCode, String)> {
    static EPUB_FILENAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([a-z0-9_-]+)_([0-9]{8}_[0-9]{6})\.epub$").unwrap()
    });
    let not_found = || (StatusCode::NOT_FOUND, "No matching EPUB files found".to_string());
    let mut matching_files = Vec::new();
    let mut entries = match tokio::fs::read_dir(dir_path).await {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(not_found()),
        Err(e) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to read downloads directory: {}", e),
            ))
        }
    };

    while let Some(entry) = entries.next_entry().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to read entry: {}", e),
        )
    })? {
        if let Ok(name) = entry.file_name().into_string() {
            if let Some(parts) = EPUB_FILENAME.captures(&name) {
                if (&parts[1] == util::READ_IT_LATER_SLUG) == read_it_later {
                    matching_files.push((parts[2].to_string(), name));
                }
            }
        }
    }

    let (_, latest_filename) = matching_files.into_iter().max().ok_or_else(not_found)?;

    let redirect_path = format!("/epubs/{}", latest_filename);

    Ok(Response::builder()
        .status(StatusCode::TEMPORARY_REDIRECT)
        .header(header::LOCATION, redirect_path)
        .body(Body::empty())
        .unwrap()
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn test_list_downloads_in_dir_sorts_and_filters() {
        let dir = TempDir::new().unwrap();
        std::fs::File::create(dir.path().join("rss_digest_20260101_080000.epub")).unwrap();
        std::fs::File::create(dir.path().join("rss_digest_20260102_080000.epub")).unwrap();
        std::fs::File::create(dir.path().join("read_it_later_20260103_080000.epub")).unwrap();
        std::fs::File::create(dir.path().join("ignore.txt")).unwrap();
        std::fs::File::create(dir.path().join("temp.epub.part")).unwrap();

        let Json(files) = list_downloads_in_dir(dir.path())
            .await
            .unwrap();
        assert_eq!(
            files,
            vec![
                "rss_digest_20260102_080000.epub",
                "rss_digest_20260101_080000.epub",
                "read_it_later_20260103_080000.epub",
            ]
        );

        // A user without generated EPUBs has an empty list.
        let Json(files) = list_downloads_in_dir(FsPath::new("/nonexistent_rpub_downloads_dir"))
            .await
            .unwrap();
        assert!(files.is_empty());
    }

    #[tokio::test]
    async fn test_download_latest_in_dir() {
        let dir = TempDir::new().unwrap();
        let dir_str = dir.path();

        // 404 when no matching file or directory
        let err = download_latest_in_dir(dir_str, false)
            .await
            .unwrap_err();
        assert_eq!(err.0, StatusCode::NOT_FOUND);
        let err = download_latest_in_dir(&dir_str.join("missing"), false)
            .await
            .unwrap_err();
        assert_eq!(err.0, StatusCode::NOT_FOUND);

        std::fs::File::create(dir.path().join("rss_digest_20260101_080000.epub")).unwrap();
        std::fs::File::create(dir.path().join("rss_digest_20260105_090000.epub")).unwrap();
        std::fs::File::create(dir.path().join("read_it_later_20260104_100000.epub")).unwrap();
        std::fs::File::create(dir.path().join("daily_dispatch_20260106_090000.epub")).unwrap();
        std::fs::File::create(dir.path().join("read_it_later_digest_20260106_080000.epub")).unwrap();
        std::fs::File::create(dir.path().join("rss_digest_99999999.epub.part")).unwrap();

        let rss_resp = download_latest_in_dir(dir_str, false)
            .await
            .unwrap();
        assert_eq!(rss_resp.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(
            rss_resp.headers().get(header::LOCATION).unwrap(),
            "/epubs/daily_dispatch_20260106_090000.epub"
        );

        let ril_resp = download_latest_in_dir(dir_str, true)
            .await
            .unwrap();
        assert_eq!(ril_resp.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(
            ril_resp.headers().get(header::LOCATION).unwrap(),
            "/epubs/read_it_later_20260104_100000.epub"
        );
    }
}
