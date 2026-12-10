use crate::auth::{self, AuthModeKind, CurrentUser, SESSION_COOKIE, SESSION_DAYS};
use crate::db::user_db::{self, ApiToken};
use crate::models::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tracing::{error, warn};

const STATE_COOKIE: &str = "rsspub_oidc_state";
const LOGIN_MAX_AGE_MINUTES: i64 = 10;

type ApiResult<T> = Result<T, (StatusCode, String)>;

fn internal(e: impl std::fmt::Display) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

#[derive(Serialize)]
pub struct AuthModeResponse {
    mode: AuthModeKind,
}

pub async fn auth_mode(State(state): State<Arc<AppState>>) -> Json<AuthModeResponse> {
    Json(AuthModeResponse { mode: state.auth.kind() })
}

#[derive(Serialize)]
pub struct MeResponse {
    id: i64,
    name: Option<String>,
    email: Option<String>,
    is_admin: bool,
    groups: Vec<String>,
    mode: AuthModeKind,
}

pub async fn me(State(state): State<Arc<AppState>>, user: CurrentUser) -> ApiResult<Json<MeResponse>> {
    let conn = state.db.lock().map_err(|_| internal("DB lock failed"))?;
    let details = user_db::get_user(&conn, user.id)
        .map_err(internal)?
        .ok_or((StatusCode::UNAUTHORIZED, "Unauthorized".to_string()))?;
    Ok(Json(MeResponse {
        id: user.id,
        name: details.name,
        email: details.email,
        is_admin: user.is_admin,
        groups: details.groups,
        mode: state.auth.kind(),
    }))
}

#[derive(Deserialize)]
pub struct LoginQuery {
    return_to: Option<String>,
}

/// Only same-site relative paths are allowed, to avoid open redirects.
fn safe_return_to(value: Option<&str>) -> Option<&str> {
    value.filter(|v| v.starts_with('/') && !v.starts_with("//") && !v.contains('\\'))
}

fn redirect(location: &str, cookies: &[String]) -> Response {
    let mut response = (StatusCode::SEE_OTHER, [(header::LOCATION, location.to_string())]).into_response();
    for cookie in cookies {
        if let Ok(value) = cookie.parse() {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    response
}

fn state_cookie(state: &AppState, value: &str, max_age: i64) -> String {
    format!(
        "{STATE_COOKIE}={value}; Path=/auth; HttpOnly; SameSite=Lax; Max-Age={max_age}{}",
        if state.auth.secure_cookies { "; Secure" } else { "" }
    )
}

pub async fn login(State(state): State<Arc<AppState>>, Query(query): Query<LoginQuery>) -> ApiResult<Response> {
    let provider = state
        .auth
        .oidc()
        .ok_or((StatusCode::NOT_FOUND, "OIDC is not enabled".to_string()))?;
    let request = provider.begin().await.map_err(|e| {
        error!("Failed to start OIDC login: {e:#}");
        (StatusCode::BAD_GATEWAY, "Identity provider is unavailable".to_string())
    })?;
    {
        let conn = state.db.lock().map_err(|_| internal("DB lock failed"))?;
        user_db::save_pending_login(
            &conn,
            &auth::hash_secret(&request.state),
            &request.nonce,
            &request.pkce_verifier,
            safe_return_to(query.return_to.as_deref()),
        )
        .map_err(internal)?;
    }
    Ok(redirect(
        request.url.as_str(),
        &[state_cookie(&state, &request.state, LOGIN_MAX_AGE_MINUTES * 60)],
    ))
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

pub async fn callback(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<CallbackQuery>,
) -> ApiResult<Response> {
    let provider = state
        .auth
        .oidc()
        .ok_or((StatusCode::NOT_FOUND, "OIDC is not enabled".to_string()))?;
    if let Some(error) = query.error {
        warn!("OIDC provider returned an error: {error}");
        return Err((StatusCode::UNAUTHORIZED, "Sign-in was not completed".to_string()));
    }
    let (Some(code), Some(login_state)) = (query.code, query.state) else {
        return Err((StatusCode::BAD_REQUEST, "Missing code or state".to_string()));
    };
    // The state must match the browser that started the login, not just a pending login.
    let state_hash = auth::hash_secret(&login_state);
    if auth::cookie(&headers, STATE_COOKIE).map(auth::hash_secret) != Some(state_hash.clone()) {
        return Err((StatusCode::BAD_REQUEST, "Invalid sign-in state".to_string()));
    }
    let pending = {
        let conn = state.db.lock().map_err(|_| internal("DB lock failed"))?;
        user_db::take_pending_login(&conn, &state_hash, chrono::Duration::minutes(LOGIN_MAX_AGE_MINUTES))
            .map_err(internal)?
    }
    .ok_or((StatusCode::BAD_REQUEST, "Sign-in expired; please try again".to_string()))?;

    let identity = provider
        .complete(code, pending.nonce, pending.pkce_verifier)
        .await
        .map_err(|e| {
            warn!("OIDC sign-in failed: {e:#}");
            (StatusCode::UNAUTHORIZED, "Sign-in failed".to_string())
        })?;

    let session = auth::random_secret();
    {
        let conn = state.db.lock().map_err(|_| internal("DB lock failed"))?;
        if !state.auth.is_allowed(&identity.groups) {
            warn!(
                "Denied sign-in for {} (not in an allowed group)",
                identity.email.as_deref().unwrap_or(&identity.subject)
            );
            user_db::revoke_denied_user(&conn, &identity).map_err(internal)?;
            return Err((StatusCode::FORBIDDEN, "Your account is not allowed to use RSSPub".to_string()));
        }
        let user_id = user_db::upsert_oidc_user(&conn, &identity, state.auth.owner_email.as_deref())
            .map_err(internal)?;
        user_db::create_session(
            &conn,
            user_id,
            &auth::hash_secret(&session),
            chrono::Utc::now() + chrono::Duration::days(SESSION_DAYS),
        )
        .map_err(internal)?;
    }
    Ok(redirect(
        pending.return_to.as_deref().unwrap_or("/"),
        &[
            state.auth.session_cookie(&session, SESSION_DAYS * 24 * 3600),
            state_cookie(&state, "", 0),
        ],
    ))
}

pub async fn logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> ApiResult<Response> {
    if let Some(session) = auth::cookie(&headers, SESSION_COOKIE) {
        let conn = state.db.lock().map_err(|_| internal("DB lock failed"))?;
        user_db::delete_session(&conn, &auth::hash_secret(session)).map_err(internal)?;
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    if let Ok(value) = state.auth.session_cookie("", 0).parse() {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    Ok(response)
}

#[derive(Deserialize)]
pub struct CreateTokenRequest {
    name: String,
}

#[derive(Serialize)]
pub struct CreatedToken {
    #[serde(flatten)]
    token: ApiToken,
    /// Only returned once, at creation.
    secret: String,
}

pub async fn list_tokens(State(state): State<Arc<AppState>>, user: CurrentUser) -> ApiResult<Json<Vec<ApiToken>>> {
    let conn = state.db.lock().map_err(|_| internal("DB lock failed"))?;
    Ok(Json(user_db::list_api_tokens(&conn, user.id).map_err(internal)?))
}

pub async fn create_token(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    Json(payload): Json<CreateTokenRequest>,
) -> ApiResult<(StatusCode, Json<CreatedToken>)> {
    let name = payload.name.trim();
    if name.is_empty() || name.len() > 100 || name.chars().any(char::is_control) {
        return Err((StatusCode::BAD_REQUEST, "Token name must be 1-100 characters".to_string()));
    }
    let secret = format!("rpub_{}", auth::random_secret());
    let conn = state.db.lock().map_err(|_| internal("DB lock failed"))?;
    let token = user_db::create_api_token(&conn, user.id, name, &auth::hash_secret(&secret)).map_err(internal)?;
    Ok((StatusCode::CREATED, Json(CreatedToken { token, secret })))
}

pub async fn delete_token(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let conn = state.db.lock().map_err(|_| internal("DB lock failed"))?;
    if user_db::delete_api_token(&conn, user.id, id).map_err(internal)? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((StatusCode::NOT_FOUND, "Token not found".to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::safe_return_to;
    use crate::auth::{oidc, AuthConfig, AuthMode};
    use crate::models::AppState;
    use axum::body::Body;
    use axum::extract::State;
    use axum::http::{header, Request, StatusCode};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use hmac::{Hmac, Mac};
    use http_body_util::BodyExt;
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};
    use tower::ServiceExt;

    const CLIENT_SECRET: &str = "a-client-secret-that-is-long-enough-for-hs256";

    #[derive(Default)]
    struct Idp {
        issuer: String,
        nonce: Option<String>,
        groups: Vec<String>,
    }

    type IdpState = Arc<Mutex<Idp>>;

    fn sign(claims: &Value) -> String {
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
        let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(CLIENT_SECRET.as_bytes()).unwrap();
        mac.update(format!("{header}.{payload}").as_bytes());
        let signature = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        format!("{header}.{payload}.{signature}")
    }

    /// A minimal provider that, like Authelia's defaults, only releases groups via userinfo.
    async fn start_idp() -> IdpState {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let state: IdpState = Arc::new(Mutex::new(Idp { issuer, ..Default::default() }));
        let router = Router::new()
            .route(
                "/.well-known/openid-configuration",
                get(|State(idp): State<IdpState>| async move {
                    let issuer = idp.lock().unwrap().issuer.clone();
                    Json(json!({
                        "issuer": issuer,
                        "authorization_endpoint": format!("{issuer}/authorize"),
                        "token_endpoint": format!("{issuer}/token"),
                        "userinfo_endpoint": format!("{issuer}/userinfo"),
                        "jwks_uri": format!("{issuer}/jwks"),
                        "response_types_supported": ["code"],
                        "subject_types_supported": ["public"],
                        "id_token_signing_alg_values_supported": ["HS256"]
                    }))
                }),
            )
            .route("/jwks", get(|| async { Json(json!({ "keys": [] })) }))
            .route(
                "/token",
                post(|State(idp): State<IdpState>| async move {
                    let idp = idp.lock().unwrap();
                    let now = chrono::Utc::now().timestamp();
                    let id_token = sign(&json!({
                        "iss": idp.issuer,
                        "sub": "alice",
                        "aud": ["rsspub"],
                        "iat": now,
                        "exp": now + 300,
                        "nonce": idp.nonce,
                        "email": "alice@example.com",
                        "email_verified": true,
                        "name": "Alice"
                    }));
                    Json(json!({
                        "access_token": "access",
                        "token_type": "Bearer",
                        "expires_in": 300,
                        "id_token": id_token
                    }))
                }),
            )
            .route(
                "/userinfo",
                get(|State(idp): State<IdpState>, headers: axum::http::HeaderMap| async move {
                    assert_eq!(headers.get(header::AUTHORIZATION).unwrap(), "Bearer access");
                    Json(json!({ "sub": "alice", "groups": idp.lock().unwrap().groups }))
                }),
            )
            .with_state(state.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        state
    }

    fn set_cookie(response: &axum::response::Response, name: &str) -> String {
        response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find(|v| v.starts_with(&format!("{name}=")))
            .and_then(|v| v.split(';').next())
            .unwrap()
            .to_string()
    }

    async fn call(app: &Router, method: &str, uri: &str, headers: &[(&str, &str)], body: &str) -> axum::response::Response {
        let mut request = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        app.clone().oneshot(request.body(Body::from(body.to_string())).unwrap()).await.unwrap()
    }

    async fn sign_in(app: &Router, idp: &IdpState) -> axum::response::Response {
        let login = call(app, "GET", "/auth/login?return_to=/%23feeds", &[], "").await;
        assert_eq!(login.status(), StatusCode::SEE_OTHER);
        let location = url::Url::parse(login.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        let query: std::collections::HashMap<_, _> = location.query_pairs().into_owned().collect();
        assert!(query["scope"].split(' ').any(|s| s == "groups"), "{}", query["scope"]);
        assert_eq!(query["redirect_uri"], "http://rss.test/auth/callback");
        idp.lock().unwrap().nonce = Some(query["nonce"].clone());

        let state_cookie = set_cookie(&login, "rsspub_oidc_state");
        // The callback must come from the browser that started the sign-in.
        let uri = format!("/auth/callback?code=code&state={}", query["state"]);
        assert_eq!(call(app, "GET", &uri, &[], "").await.status(), StatusCode::BAD_REQUEST);
        call(app, "GET", &uri, &[("cookie", &state_cookie)], "").await
    }

    #[tokio::test]
    async fn oidc_sign_in_uses_userinfo_groups_for_access_and_admin() {
        let idp = start_idp().await;
        idp.lock().unwrap().groups = vec!["rsspub-admins".into()];
        let issuer = idp.lock().unwrap().issuer.clone();
        let public_url = url::Url::parse("http://rss.test").unwrap();
        let settings = oidc::OidcSettings::new(&issuer, "rsspub", Some(CLIENT_SECRET), &public_url, "openid email profile groups").unwrap();
        let state = Arc::new(AppState {
            db: Arc::new(std::sync::Mutex::new(crate::db::schema_init::init_db(":memory:").unwrap())),
            scheduler: Arc::new(tokio::sync::Mutex::new(tokio_cron_scheduler::JobScheduler::new().await.unwrap())),
            http_client: reqwest::Client::new(),
            auth: Arc::new(AuthConfig {
                mode: AuthMode::Oidc(oidc::OidcProvider::new(settings).unwrap()),
                admin_groups: vec!["rsspub-admins".into()],
                allowed_groups: vec!["rsspub".into()],
                public_origin: Some("http://rss.test".into()),
                ..AuthConfig::disabled()
            }),
        });
        let app = crate::routes::create_router(state);

        let callback = sign_in(&app, &idp).await;
        assert_eq!(callback.status(), StatusCode::SEE_OTHER);
        assert_eq!(callback.headers()[header::LOCATION], "/#feeds");
        let session = set_cookie(&callback, "rsspub_session");

        let me = call(&app, "GET", "/auth/me", &[("cookie", &session)], "").await;
        assert_eq!(me.status(), StatusCode::OK);
        let me: Value = serde_json::from_slice(&me.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(me["name"], "Alice");
        assert_eq!(me["is_admin"], true);
        assert_eq!(me["groups"], json!(["rsspub-admins"]));

        // Cookie-authenticated changes must come from the app's own origin.
        let feed = r#"{"url":"https://example.com/rss"}"#;
        let json = ("content-type", "application/json");
        let cross_site = [("cookie", session.as_str()), ("origin", "https://evil.example.com"), json];
        assert_eq!(call(&app, "POST", "/feeds", &cross_site, feed).await.status(), StatusCode::FORBIDDEN);
        let same_site = [("cookie", session.as_str()), ("origin", "http://rss.test"), json];
        assert_eq!(call(&app, "POST", "/feeds", &same_site, feed).await.status(), StatusCode::CREATED);

        // Removing the user from all allowed groups denies sign-in and ends existing sessions.
        idp.lock().unwrap().groups = vec!["someone-else".into()];
        assert_eq!(sign_in(&app, &idp).await.status(), StatusCode::FORBIDDEN);
        let me = call(&app, "GET", "/auth/me", &[("cookie", &session)], "").await;
        assert_eq!(me.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn return_to_must_be_a_local_path() {
        assert_eq!(safe_return_to(Some("/")), Some("/"));
        assert_eq!(safe_return_to(Some("/#feeds")), Some("/#feeds"));
        assert_eq!(safe_return_to(Some("//evil.example.com")), None);
        assert_eq!(safe_return_to(Some("/\\evil.example.com")), None);
        assert_eq!(safe_return_to(Some("https://evil.example.com")), None);
        assert_eq!(safe_return_to(None), None);
    }
}
