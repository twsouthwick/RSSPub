use crate::auth;
use crate::handlers;
use crate::models::AppState;
use axum::{
    http::{header, StatusCode},
    middleware,
    routing::{delete, get, post},
    Router,
};
use std::sync::Arc;
use tower::ServiceBuilder;
use tower_http::{services::ServeDir, set_header::SetResponseHeaderLayer};
use crate::handlers::{auth_handler, config_handler, domain_override_handler, download_handler, email_handler, feed_handler, read_it_later_handler, schedule_handler};

#[derive(serde::Serialize)]
struct VersionInfo {
    version: &'static str,
}

async fn version_handler() -> axum::Json<VersionInfo> {
    axum::Json(VersionInfo {
        version: env!("CARGO_PKG_VERSION"),
    })
}

pub fn create_router(state: Arc<AppState>) -> Router {
    let download_routes = Router::new()
        .route("/opds", get(handlers::opds_handler))
        .route("/downloads/latest_rss.epub", get(download_handler::download_latest_rss))
        .route("/downloads/latest_readlater.epub", get(download_handler::download_latest_readlater))
        .route("/epubs/{filename}", get(download_handler::serve_epub))
        .layer(middleware::from_fn_with_state(state.clone(), auth::require_download_user));

    let protected_routes = Router::new()
        .route("/generate", post(download_handler::generate_epub_adhoc))
        .route("/feeds", get(feed_handler::list_feeds).post(feed_handler::add_feed))
        .route("/feeds/import", post(feed_handler::import_opml))
        .route("/feeds/reorder", post(feed_handler::reorder_feeds))
        .route("/feeds/{id}", delete(feed_handler::delete_feed).put(feed_handler::update_feed))
        .route(
            "/schedules",
            get(schedule_handler::list_schedules).post(schedule_handler::add_schedule),
        )
        .route("/schedules/{id}", delete(schedule_handler::delete_schedule).put(schedule_handler::update_schedule))
        .route("/downloads", get(download_handler::list_downloads))
        .route("/cover", post(handlers::upload_cover))
        .route("/cover/image", get(handlers::get_cover))
        .route("/cover/title", get(config_handler::get_rss_title).post(config_handler::update_rss_title))
        .route(
            "/email-config",
            get(email_handler::get_email_config_handler).post(email_handler::update_email_config_handler),
        )
        .route(
            "/general-config",
            get(config_handler::get_general_config).post(config_handler::update_general_config),
        )
        .route(
            "/read-it-later",
            get(read_it_later_handler::list_read_it_later).post(read_it_later_handler::add_read_it_later),
        )
        .route(
            "/read-it-later/{id}",
            delete(read_it_later_handler::delete_read_it_later).patch(read_it_later_handler::update_read_it_later_status),
        )
        .route("/read-it-later/deliver", post(read_it_later_handler::deliver_read_it_later))
        .route(
            "/categories",
            get(handlers::category_handler::list_categories).post(handlers::category_handler::add_category),
        )
        .route(
            "/categories/{id}",
            delete(handlers::category_handler::delete_category).put(handlers::category_handler::update_category),
        )
        .route("/categories/reorder", post(handlers::category_handler::reorder_categories))
        .route(
            "/domain-overrides",
            get(domain_override_handler::list_domain_overrides).post(domain_override_handler::add_domain_override),
        )
        .route("/domain-overrides/{id}", delete(domain_override_handler::delete_domain_override))
        .route("/auth/check", get(|| async { StatusCode::OK }))
        .route("/auth/me", get(auth_handler::me))
        .route("/auth/tokens", get(auth_handler::list_tokens).post(auth_handler::create_token))
        .route("/auth/tokens/{id}", delete(auth_handler::delete_token))
        .layer(middleware::from_fn_with_state(state.clone(), auth::require_user));

    let public_routes = Router::new()
        .route("/api/version", get(version_handler))
        .route("/auth/mode", get(auth_handler::auth_mode))
        .route("/auth/login", get(auth_handler::login))
        .route("/auth/callback", get(auth_handler::callback))
        .route("/auth/logout", post(auth_handler::logout));

    Router::new()
        .merge(public_routes)
        .merge(download_routes)
        .merge(protected_routes)
        .fallback_service(
            ServiceBuilder::new()
                .layer(SetResponseHeaderLayer::overriding(
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static("public, max-age=3600"),
                ))
                .service(ServeDir::new("static")),
        )
        .with_state(state)
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{hash_secret, AuthConfig, AuthMode};
    use crate::db::{schema_init, user_db, LOCAL_USER_ID};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use base64::Engine;
    use http_body_util::BodyExt;
    use std::sync::Mutex;
    use tokio::sync::Mutex as TokioMutex;
    use tower::ServiceExt;

    struct TestApp {
        router: Router,
        other_user: i64,
    }

    async fn app() -> TestApp {
        let conn = schema_init::init_db(":memory:").unwrap();
        let other_user = user_db::upsert_oidc_user(
            &conn,
            &user_db::OidcIdentity {
                issuer: "https://idp.example.com".into(),
                subject: "other".into(),
                email: Some("other@example.com".into()),
                email_verified: true,
                name: None,
                groups: Vec::new(),
            },
            None,
        )
        .unwrap();
        user_db::create_api_token(&conn, LOCAL_USER_ID, "local", &hash_secret("local-token")).unwrap();
        user_db::create_api_token(&conn, other_user, "other", &hash_secret("other-token")).unwrap();
        let state = Arc::new(AppState {
            db: Arc::new(Mutex::new(conn)),
            scheduler: Arc::new(TokioMutex::new(tokio_cron_scheduler::JobScheduler::new().await.unwrap())),
            http_client: reqwest::Client::new(),
            auth: Arc::new(AuthConfig {
                mode: AuthMode::Basic {
                    username: "admin".into(),
                    password: "secret".into(),
                },
                secure_downloads: true,
                ..AuthConfig::disabled()
            }),
        });
        TestApp {
            router: create_router(state),
            other_user,
        }
    }

    fn basic(user: &str, pass: &str) -> String {
        format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}")))
    }

    async fn send(app: &TestApp, method: &str, uri: &str, auth: Option<&str>, body: Option<&str>) -> (StatusCode, String) {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(auth) = auth {
            request = request.header("authorization", auth);
        }
        if body.is_some() {
            request = request.header("content-type", "application/json");
        }
        let request = request.body(Body::from(body.unwrap_or_default().to_string())).unwrap();
        let response = app.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&bytes).to_string())
    }

    #[tokio::test]
    async fn requests_are_authenticated_and_isolated_per_user() {
        let app = app().await;
        let local = basic("admin", "secret");
        let other_basic = basic("anything", "other-token");
        let other_bearer = "Bearer other-token";

        assert_eq!(send(&app, "GET", "/auth/mode", None, None).await.1, r#"{"mode":"basic"}"#);
        assert_eq!(send(&app, "GET", "/feeds", None, None).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(send(&app, "GET", "/feeds", Some(&basic("admin", "wrong")), None).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(send(&app, "GET", "/opds", None, None).await.0, StatusCode::UNAUTHORIZED);

        // The other user's token works both as a Basic password and as a bearer token.
        let feed = r#"{"url":"https://example.com/other.xml","name":"Other"}"#;
        assert_eq!(send(&app, "POST", "/feeds", Some(&other_basic), Some(feed)).await.0, StatusCode::CREATED);
        let (status, body) = send(&app, "GET", "/feeds", Some(other_bearer), None).await;
        assert_eq!(status, StatusCode::OK);
        let feeds: serde_json::Value = serde_json::from_str(&body).unwrap();
        let feed_id = feeds[0]["id"].as_i64().unwrap();

        // The legacy Basic Auth user and the local user's token can't see or change it.
        for auth in [local.as_str(), "Bearer local-token"] {
            assert_eq!(send(&app, "GET", "/feeds", Some(auth), None).await.1, "[]");
            let path = format!("/feeds/{feed_id}");
            assert_eq!(send(&app, "DELETE", &path, Some(auth), None).await.0, StatusCode::NOT_FOUND);
        }

        // Categories from another user can't be attached to a feed.
        let (_, body) = send(&app, "POST", "/categories", Some(&local), Some(r#"{"name":"Mine"}"#)).await;
        let categories: serde_json::Value =
            serde_json::from_str(&send(&app, "GET", "/categories", Some(&local), None).await.1).unwrap();
        let category_id = categories[0]["id"].as_i64().unwrap_or_else(|| panic!("no category: {body}"));
        let feed = format!(r#"{{"url":"https://example.com/x.xml","category":{{"id":{category_id}}}}}"#);
        assert_eq!(send(&app, "POST", "/feeds", Some(other_bearer), Some(&feed)).await.0, StatusCode::BAD_REQUEST);

        // Instance-wide settings are restricted to administrators.
        assert_eq!(send(&app, "GET", "/domain-overrides", Some(other_bearer), None).await.0, StatusCode::FORBIDDEN);
        assert_eq!(send(&app, "GET", "/domain-overrides", Some(&local), None).await.0, StatusCode::OK);
        let (_, me) = send(&app, "GET", "/auth/me", Some(other_bearer), None).await;
        assert!(me.contains(r#""is_admin":false"#), "{me}");
    }

    #[tokio::test]
    async fn epubs_are_served_only_from_the_owners_directory() {
        let app = app().await;
        let dir = crate::util::user_epub_dir(app.other_user);
        std::fs::create_dir_all(&dir).unwrap();
        let name = format!("isolation-{}.epub", crate::auth::random_secret().replace(['-', '_'], ""));
        let file = dir.join(&name);
        std::fs::write(&file, b"epub").unwrap();

        let path = format!("/epubs/{name}");
        let owner = send(&app, "GET", &path, Some("Bearer other-token"), None).await;
        let local = send(&app, "GET", &path, Some(&basic("admin", "secret")), None).await;
        let traversal = send(&app, "GET", "/epubs/..%2F1%2Fsecret.epub", Some("Bearer other-token"), None).await;
        std::fs::remove_file(&file).unwrap();
        // Only removes the directory if no other files are in it.
        let _ = std::fs::remove_dir(&dir);
        let _ = std::fs::remove_dir(crate::util::EPUB_OUTPUT_DIR);

        assert_eq!(owner, (StatusCode::OK, "epub".to_string()));
        assert_eq!(local.0, StatusCode::NOT_FOUND);
        assert_eq!(traversal.0, StatusCode::NOT_FOUND);
    }
}