pub mod oidc;

use crate::db::{user_db, LOCAL_USER_ID};
use crate::models::AppState;
use anyhow::{bail, Context, Result};
use axum::extract::{FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tracing::{info, warn};

pub const RPUB_USERNAME: &str = "RPUB_USERNAME";
pub const RPUB_PASSWORD: &str = "RPUB_PASSWORD";
const SECURE_OPDS: &str = "SECURE_OPDS";
const RPUB_PUBLIC_URL: &str = "RPUB_PUBLIC_URL";
const RPUB_OIDC_OWNER_EMAIL: &str = "RPUB_OIDC_OWNER_EMAIL";
const RPUB_OIDC_ADMIN_EMAILS: &str = "RPUB_OIDC_ADMIN_EMAILS";

pub const SESSION_COOKIE: &str = "rsspub_session";
pub const SESSION_DAYS: i64 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthModeKind {
    None,
    Basic,
    Oidc,
}

pub enum AuthMode {
    /// No authentication; everything belongs to the local user.
    None,
    /// Legacy shared Basic Auth for the local user.
    Basic { username: String, password: String },
    /// Per-user accounts via OpenID Connect.
    Oidc(oidc::OidcProvider),
}

pub struct AuthConfig {
    pub mode: AuthMode,
    /// Whether OPDS and EPUB downloads require authentication in legacy Basic Auth mode.
    pub secure_downloads: bool,
    pub owner_email: Option<String>,
    pub admin_emails: Vec<String>,
    /// Identity-provider groups whose members are administrators.
    pub admin_groups: Vec<String>,
    /// When non-empty, only members of these groups (or of `admin_groups`) may sign in.
    pub allowed_groups: Vec<String>,
    /// Origin of `RPUB_PUBLIC_URL`, used to reject cross-site cookie requests.
    pub public_origin: Option<String>,
    pub secure_cookies: bool,
}

impl AuthConfig {
    pub fn from_env() -> Result<Self> {
        let var = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let public_url = var(RPUB_PUBLIC_URL)
            .map(|v| url::Url::parse(&v).with_context(|| format!("Invalid {RPUB_PUBLIC_URL}")))
            .transpose()?;

        let mode = match oidc::OidcSettings::from_env(public_url.as_ref())? {
            Some(settings) => {
                info!("OIDC authentication enabled for issuer {}", settings.issuer_url());
                AuthMode::Oidc(oidc::OidcProvider::new(settings)?)
            }
            None => match (std::env::var(RPUB_USERNAME), std::env::var(RPUB_PASSWORD)) {
                (Ok(username), Ok(password)) => {
                    info!("Authentication enabled");
                    AuthMode::Basic { username, password }
                }
                _ => {
                    warn!("Authentication disabled (RPUB_USERNAME and/or RPUB_PASSWORD not set)");
                    AuthMode::None
                }
            },
        };
        if matches!(mode, AuthMode::Oidc(_)) && public_url.is_none() {
            bail!("{RPUB_PUBLIC_URL} is required when OIDC is enabled");
        }

        let owner_email = var(RPUB_OIDC_OWNER_EMAIL);
        if matches!(mode, AuthMode::Oidc(_)) && owner_email.is_none() {
            warn!("{RPUB_OIDC_OWNER_EMAIL} is not set; existing data will not be assigned to any OIDC account");
        }
        let admin_emails = var(RPUB_OIDC_ADMIN_EMAILS)
            .unwrap_or_default()
            .split(',')
            .chain(owner_email.as_deref())
            .map(|e| e.trim().to_ascii_lowercase())
            .filter(|e| !e.is_empty())
            .collect();
        let groups = |name: &str| -> Vec<String> {
            var(name)
                .unwrap_or_default()
                .split(',')
                .map(|g| g.trim().to_string())
                .filter(|g| !g.is_empty())
                .collect()
        };

        Ok(Self {
            admin_groups: groups(oidc::RPUB_OIDC_ADMIN_GROUPS),
            allowed_groups: groups(oidc::RPUB_OIDC_ALLOWED_GROUPS),
            mode,
            secure_downloads: std::env::var(SECURE_OPDS)
                .map(|v| v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
            owner_email,
            admin_emails,
            secure_cookies: public_url.as_ref().is_some_and(|u| u.scheme() == "https"),
            public_origin: public_url.map(|u| u.origin().ascii_serialization()),
        })
    }

    /// Single-user configuration without authentication.
    #[cfg(test)]
    pub fn disabled() -> Self {
        Self {
            mode: AuthMode::None,
            secure_downloads: false,
            owner_email: None,
            admin_emails: Vec::new(),
            admin_groups: Vec::new(),
            allowed_groups: Vec::new(),
            public_origin: None,
            secure_cookies: false,
        }
    }

    pub fn kind(&self) -> AuthModeKind {
        match self.mode {
            AuthMode::None => AuthModeKind::None,
            AuthMode::Basic { .. } => AuthModeKind::Basic,
            AuthMode::Oidc(_) => AuthModeKind::Oidc,
        }
    }

    pub fn oidc(&self) -> Option<&oidc::OidcProvider> {
        match &self.mode {
            AuthMode::Oidc(provider) => Some(provider),
            _ => None,
        }
    }

    fn in_any(groups: &[String], wanted: &[String]) -> bool {
        groups.iter().any(|g| wanted.contains(g))
    }

    /// Whether a user with these identity-provider groups may use the app.
    pub fn is_allowed(&self, groups: &[String]) -> bool {
        match self.mode {
            AuthMode::Oidc(_) => {
                self.allowed_groups.is_empty()
                    || Self::in_any(groups, &self.allowed_groups)
                    || Self::in_any(groups, &self.admin_groups)
            }
            _ => true,
        }
    }

    pub fn is_admin(&self, user: &user_db::User) -> bool {
        match self.mode {
            AuthMode::Oidc(_) => {
                Self::in_any(&user.groups, &self.admin_groups)
                    || user.email_verified
                        && user
                            .email
                            .as_deref()
                            .is_some_and(|e| self.admin_emails.contains(&e.to_ascii_lowercase()))
            }
            _ => user.id == LOCAL_USER_ID,
        }
    }

    pub fn session_cookie(&self, value: &str, max_age_secs: i64) -> String {
        format!(
            "{SESSION_COOKIE}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age_secs}{}",
            if self.secure_cookies { "; Secure" } else { "" }
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurrentUser {
    pub id: i64,
    pub is_admin: bool,
}

impl CurrentUser {
    pub fn require_admin(&self) -> Result<(), (StatusCode, String)> {
        if self.is_admin {
            Ok(())
        } else {
            Err((StatusCode::FORBIDDEN, "Administrator access required".to_string()))
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for CurrentUser {
    type Rejection = (StatusCode, String);

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<CurrentUser>()
            .copied()
            .ok_or((StatusCode::UNAUTHORIZED, "Unauthorized".to_string()))
    }
}

pub fn random_secret() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
}

pub fn hash_secret(secret: &str) -> String {
    Sha256::digest(secret.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value)
}

enum Credential<'a> {
    Basic(String, String),
    Bearer(&'a str),
}

fn credential(headers: &HeaderMap) -> Option<Credential<'_>> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    if let Some(token) = value.strip_prefix("Bearer ") {
        return Some(Credential::Bearer(token.trim()));
    }
    let decoded = STANDARD.decode(value.strip_prefix("Basic ")?.trim()).ok()?;
    let decoded = String::from_utf8(decoded).ok()?;
    let (user, pass) = decoded.split_once(':')?;
    Some(Credential::Basic(user.to_string(), pass.to_string()))
}

fn secrets_match(a: &str, b: &str) -> bool {
    // Comparing digests avoids leaking the secret through comparison timing.
    hash_secret(a) == hash_secret(b)
}

/// Rejects cookie-authenticated state changes that come from another site.
fn is_same_origin(auth: &AuthConfig, method: &Method, headers: &HeaderMap) -> bool {
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return true;
    }
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        return auth.public_origin.as_deref() == Some(origin);
    }
    match headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        Some(site) => site == "same-origin" || site == "none",
        None => true,
    }
}

fn resolve_user_id(
    state: &AppState,
    method: &Method,
    headers: &HeaderMap,
    allow_anonymous: bool,
) -> Result<Result<i64, StatusCode>> {
    if matches!(state.auth.mode, AuthMode::None) {
        return Ok(Ok(LOCAL_USER_ID));
    }
    // Legacy instances may serve downloads without authentication.
    let fallback = if allow_anonymous && matches!(state.auth.mode, AuthMode::Basic { .. }) {
        Ok(LOCAL_USER_ID)
    } else {
        Err(StatusCode::UNAUTHORIZED)
    };

    let conn = state.db.lock().map_err(|_| anyhow::anyhow!("DB lock failed"))?;
    match credential(headers) {
        Some(Credential::Basic(user, pass)) => {
            if let AuthMode::Basic { username, password } = &state.auth.mode {
                if secrets_match(&user, username) && secrets_match(&pass, password) {
                    return Ok(Ok(LOCAL_USER_ID));
                }
            }
            // API tokens may be sent as the Basic Auth password, with any username.
            Ok(user_db::find_api_token_user(&conn, &hash_secret(&pass))?.ok_or(()).or(fallback))
        }
        Some(Credential::Bearer(token)) => {
            Ok(user_db::find_api_token_user(&conn, &hash_secret(token))?.ok_or(()).or(fallback))
        }
        None => {
            let session = match state.auth.mode {
                AuthMode::Oidc(_) => cookie(headers, SESSION_COOKIE),
                _ => None,
            };
            let Some(session) = session else {
                return Ok(fallback);
            };
            match user_db::find_session_user(&conn, &hash_secret(session))? {
                Some(_) if !is_same_origin(&state.auth, method, headers) => Ok(Err(StatusCode::FORBIDDEN)),
                Some(id) => Ok(Ok(id)),
                None => Ok(fallback),
            }
        }
    }
}

pub fn current_user(state: &AppState, user_id: i64) -> Result<Option<CurrentUser>> {
    let conn = state.db.lock().map_err(|_| anyhow::anyhow!("DB lock failed"))?;
    // Allowed groups are re-checked on every request so configuration changes apply immediately.
    Ok(user_db::get_user(&conn, user_id)?
        .filter(|user| state.auth.is_allowed(&user.groups))
        .map(|user| CurrentUser {
            id: user.id,
            is_admin: state.auth.is_admin(&user),
        }))
}

async fn authenticate(state: Arc<AppState>, mut req: Request, next: Next, allow_anonymous: bool) -> Response {
    let resolved = resolve_user_id(&state, req.method(), req.headers(), allow_anonymous).and_then(|id| {
        Ok(match id {
            Ok(id) => current_user(&state, id)?.ok_or(StatusCode::UNAUTHORIZED),
            Err(status) => Err(status),
        })
    });
    match resolved {
        Ok(Ok(user)) => {
            req.extensions_mut().insert(user);
            next.run(req).await
        }
        Ok(Err(status)) => (status, status.canonical_reason().unwrap_or_default().to_string()).into_response(),
        Err(e) => {
            tracing::error!("Authentication failed: {e:#}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// Requires an authenticated user for API routes.
pub async fn require_user(State(state): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    authenticate(state, req, next, false).await
}

/// Like [`require_user`], but legacy Basic Auth instances may leave downloads
/// unauthenticated (`SECURE_OPDS=false`). Downloads always require a user with OIDC.
pub async fn require_download_user(State(state): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    let allow_anonymous = !state.auth.secure_downloads;
    authenticate(state, req, next, allow_anonymous).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn parses_cookies_and_credentials() {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, HeaderValue::from_static("a=1; rsspub_session=abc; b=2"));
        assert_eq!(cookie(&headers, SESSION_COOKIE), Some("abc"));
        assert_eq!(cookie(&headers, "missing"), None);

        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic dXNlcjpwYTpzcw=="));
        assert!(matches!(credential(&headers), Some(Credential::Basic(u, p)) if u == "user" && p == "pa:ss"));
        headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer tok"));
        assert!(matches!(credential(&headers), Some(Credential::Bearer("tok"))));
    }

    #[test]
    fn same_origin_check_for_cookie_requests() {
        let auth = AuthConfig {
            public_origin: Some("https://rss.example.com".into()),
            ..AuthConfig::disabled()
        };
        let mut headers = HeaderMap::new();
        assert!(is_same_origin(&auth, &Method::POST, &headers));
        headers.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(!is_same_origin(&auth, &Method::POST, &headers));
        assert!(is_same_origin(&auth, &Method::GET, &headers));
        headers.insert(header::ORIGIN, HeaderValue::from_static("https://rss.example.com"));
        assert!(is_same_origin(&auth, &Method::DELETE, &headers));
        headers.insert(header::ORIGIN, HeaderValue::from_static("https://evil.example.com"));
        assert!(!is_same_origin(&auth, &Method::DELETE, &headers));
    }

    #[test]
    fn group_based_access_and_admin() {
        let url = url::Url::parse("https://rss.example.com").unwrap();
        let settings = oidc::OidcSettings::new("https://auth.example.com", "rsspub", None, &url, "openid").unwrap();
        let auth = AuthConfig {
            mode: AuthMode::Oidc(oidc::OidcProvider::new(settings).unwrap()),
            admin_emails: vec!["boss@example.com".into()],
            admin_groups: vec!["rsspub-admins".into()],
            allowed_groups: vec!["rsspub".into()],
            ..AuthConfig::disabled()
        };
        let user = |groups: &[&str], email: &str| user_db::User {
            id: 7,
            email: Some(email.into()),
            email_verified: true,
            name: None,
            has_identity: true,
            groups: groups.iter().map(|g| g.to_string()).collect(),
        };
        let groups = |g: &[&str]| g.iter().map(|g| g.to_string()).collect::<Vec<_>>();

        assert!(auth.is_allowed(&groups(&["rsspub"])));
        assert!(auth.is_allowed(&groups(&["rsspub-admins"])));
        assert!(!auth.is_allowed(&groups(&["other"])));
        assert!(!auth.is_allowed(&[]));

        assert!(auth.is_admin(&user(&["rsspub-admins"], "a@example.com")));
        assert!(!auth.is_admin(&user(&["rsspub"], "a@example.com")));
        assert!(auth.is_admin(&user(&["rsspub"], "Boss@Example.com")));

        // Without allowed groups, anyone the provider authenticates may sign in.
        let open = AuthConfig { allowed_groups: Vec::new(), ..auth };
        assert!(open.is_allowed(&[]));
        // Legacy modes ignore groups.
        assert!(AuthConfig { allowed_groups: groups(&["x"]), ..AuthConfig::disabled() }.is_allowed(&[]));
    }

    #[test]
    fn secrets_are_random_and_hashed() {
        let a = random_secret();
        assert_ne!(a, random_secret());
        assert_eq!(hash_secret(&a).len(), 64);
        assert_eq!(hash_secret(&a), hash_secret(&a));
    }
}
