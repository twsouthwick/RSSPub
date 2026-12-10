use crate::db::user_db::OidcIdentity;
use anyhow::{anyhow, bail, Context, Result};
use openidconnect::core::{CoreAuthenticationFlow, CoreClient, CoreProviderMetadata};
use openidconnect::{
    AccessTokenHash, AsyncHttpClient, AuthorizationCode, ClientId, ClientSecret, CsrfToken,
    EndpointMaybeSet, EndpointNotSet, EndpointSet, HttpRequest, HttpResponse, IssuerUrl, Nonce,
    OAuth2TokenResponse, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope, TokenResponse,
};
use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use tokio::sync::Mutex;
use tracing::warn;

const RPUB_OIDC_ISSUER_URL: &str = "RPUB_OIDC_ISSUER_URL";
const RPUB_OIDC_CLIENT_ID: &str = "RPUB_OIDC_CLIENT_ID";
const RPUB_OIDC_CLIENT_SECRET: &str = "RPUB_OIDC_CLIENT_SECRET";
const RPUB_OIDC_SCOPES: &str = "RPUB_OIDC_SCOPES";
const RPUB_OIDC_GROUPS_CLAIM: &str = "RPUB_OIDC_GROUPS_CLAIM";
pub const RPUB_OIDC_ADMIN_GROUPS: &str = "RPUB_OIDC_ADMIN_GROUPS";
pub const RPUB_OIDC_ALLOWED_GROUPS: &str = "RPUB_OIDC_ALLOWED_GROUPS";
const DEFAULT_GROUPS_CLAIM: &str = "groups";
const METADATA_TTL: Duration = Duration::from_secs(3600);

pub struct OidcSettings {
    issuer: IssuerUrl,
    client_id: ClientId,
    client_secret: Option<ClientSecret>,
    redirect_url: RedirectUrl,
    scopes: Vec<String>,
    groups_claim: String,
}

impl OidcSettings {
    pub fn new(
        issuer: &str,
        client_id: &str,
        client_secret: Option<&str>,
        public_url: &url::Url,
        scopes: &str,
    ) -> Result<Self> {
        let mut base = public_url.clone();
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        let redirect = base.join("auth/callback")?;
        Ok(Self {
            issuer: IssuerUrl::new(issuer.to_string()).context("Invalid OIDC issuer URL")?,
            client_id: ClientId::new(client_id.to_string()),
            client_secret: client_secret.map(|s| ClientSecret::new(s.to_string())),
            redirect_url: RedirectUrl::from_url(redirect),
            scopes: scopes
                .split_whitespace()
                .filter(|s| *s != "openid")
                .map(str::to_string)
                .collect(),
            groups_claim: DEFAULT_GROUPS_CLAIM.to_string(),
        })
    }

    pub fn with_groups_claim(mut self, claim: &str) -> Self {
        self.groups_claim = claim.to_string();
        self
    }

    /// Reads OIDC settings from the environment; returns `None` when OIDC isn't configured.
    pub fn from_env(public_url: Option<&url::Url>) -> Result<Option<Self>> {
        let var = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let (issuer, client_id) = match (var(RPUB_OIDC_ISSUER_URL), var(RPUB_OIDC_CLIENT_ID)) {
            (None, None) => return Ok(None),
            (Some(issuer), Some(client_id)) => (issuer, client_id),
            _ => bail!("{RPUB_OIDC_ISSUER_URL} and {RPUB_OIDC_CLIENT_ID} must be set together"),
        };
        let public_url = public_url.context("RPUB_PUBLIC_URL is required when OIDC is enabled")?;
        // Group-based access needs the provider to release group membership.
        let uses_groups = var(RPUB_OIDC_ADMIN_GROUPS).is_some() || var(RPUB_OIDC_ALLOWED_GROUPS).is_some();
        let default_scopes = if uses_groups {
            "openid email profile groups"
        } else {
            "openid email profile"
        };
        Ok(Some(
            Self::new(
                &issuer,
                &client_id,
                var(RPUB_OIDC_CLIENT_SECRET).as_deref(),
                public_url,
                &var(RPUB_OIDC_SCOPES).unwrap_or_else(|| default_scopes.to_string()),
            )?
            .with_groups_claim(&var(RPUB_OIDC_GROUPS_CLAIM).unwrap_or_else(|| DEFAULT_GROUPS_CLAIM.to_string())),
        ))
    }

    pub fn issuer_url(&self) -> &str {
        self.issuer.as_str()
    }
}

#[derive(Debug)]
pub struct HttpError(String);

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for HttpError {}

/// Adapts the application's reqwest version to the OIDC library's HTTP interface.
struct HttpClient(reqwest::Client);

impl<'c> AsyncHttpClient<'c> for HttpClient {
    type Error = HttpError;
    type Future = Pin<Box<dyn Future<Output = Result<HttpResponse, HttpError>> + Send + 'c>>;

    fn call(&'c self, request: HttpRequest) -> Self::Future {
        Box::pin(async move {
            let error = |e: &dyn std::fmt::Display| HttpError(e.to_string());
            let request = reqwest::Request::try_from(request).map_err(|e| error(&e))?;
            let response = self.0.execute(request).await.map_err(|e| error(&e))?;
            let mut builder = openidconnect::http::Response::builder().status(response.status());
            for (name, value) in response.headers() {
                builder = builder.header(name, value);
            }
            let body = response.bytes().await.map_err(|e| error(&e))?;
            builder.body(body.to_vec()).map_err(|e| error(&e))
        })
    }
}

type Client = CoreClient<EndpointSet, EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointMaybeSet, EndpointMaybeSet>;

pub struct LoginRequest {
    pub url: url::Url,
    pub state: String,
    pub nonce: String,
    pub pkce_verifier: String,
}

pub struct OidcProvider {
    settings: OidcSettings,
    http: HttpClient,
    metadata: Mutex<Option<(Instant, CoreProviderMetadata)>>,
}

impl OidcProvider {
    pub fn new(settings: OidcSettings) -> Result<Self> {
        let http = reqwest::Client::builder()
            // Following redirects would expose token requests to SSRF.
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            settings,
            http: HttpClient(http),
            metadata: Mutex::new(None),
        })
    }

    async fn client(&self, refresh: bool) -> Result<(Client, Option<url::Url>)> {
        let mut cached = self.metadata.lock().await;
        let metadata = match cached.as_ref() {
            Some((fetched, metadata)) if !refresh && fetched.elapsed() < METADATA_TTL => metadata.clone(),
            _ => {
                let metadata = CoreProviderMetadata::discover_async(self.settings.issuer.clone(), &self.http)
                    .await
                    .context("OIDC discovery failed")?;
                *cached = Some((Instant::now(), metadata.clone()));
                metadata
            }
        };
        let userinfo = metadata.userinfo_endpoint().map(|u| u.url().clone());
        let client = CoreClient::from_provider_metadata(
            metadata,
            self.settings.client_id.clone(),
            self.settings.client_secret.clone(),
        )
        .set_redirect_uri(self.settings.redirect_url.clone());
        Ok((client, userinfo))
    }

    pub async fn begin(&self) -> Result<LoginRequest> {
        let (client, _) = self.client(false).await?;
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let mut request = client.authorize_url(
            CoreAuthenticationFlow::AuthorizationCode,
            CsrfToken::new_random,
            Nonce::new_random,
        );
        for scope in &self.settings.scopes {
            request = request.add_scope(Scope::new(scope.clone()));
        }
        let (url, state, nonce) = request.set_pkce_challenge(challenge).url();
        Ok(LoginRequest {
            url,
            state: state.secret().clone(),
            nonce: nonce.secret().clone(),
            pkce_verifier: verifier.secret().clone(),
        })
    }

    pub async fn complete(&self, code: String, nonce: String, pkce_verifier: String) -> Result<OidcIdentity> {
        let (client, userinfo) = self.client(false).await?;
        let response = client
            .exchange_code(AuthorizationCode::new(code))?
            .set_pkce_verifier(PkceCodeVerifier::new(pkce_verifier))
            .request_async(&self.http)
            .await
            .map_err(|e| anyhow!("OIDC token exchange failed: {e}"))?;
        let nonce = Nonce::new(nonce);
        let (mut identity, groups) = match identity(&client, &response, &nonce, &self.settings.groups_claim) {
            Ok(result) => result,
            // The provider may have rotated its signing keys since discovery.
            Err(_) => identity(&self.client(true).await?.0, &response, &nonce, &self.settings.groups_claim)?,
        };
        identity.groups = match groups {
            Some(groups) => groups,
            // Providers such as Authelia may only release groups from the userinfo endpoint.
            None => match userinfo {
                Some(url) => self
                    .userinfo_groups(url, response.access_token().secret(), &identity.subject)
                    .await
                    .unwrap_or_else(|e| {
                        warn!("Could not read groups from the OIDC userinfo endpoint: {e:#}");
                        Vec::new()
                    }),
                None => Vec::new(),
            },
        };
        Ok(identity)
    }

    async fn userinfo_groups(&self, url: url::Url, access_token: &str, subject: &str) -> Result<Vec<String>> {
        let response = self
            .http
            .0
            .get(url)
            .bearer_auth(access_token)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await?
            .error_for_status()?;
        let claims: serde_json::Value = response.json().await.context("Userinfo response is not JSON")?;
        if claims.get("sub").and_then(|s| s.as_str()) != Some(subject) {
            bail!("Userinfo subject does not match the ID token");
        }
        Ok(groups_from_claims(&claims, &self.settings.groups_claim).unwrap_or_default())
    }
}

/// Reads a groups claim that may be a list or a single string. Nested claims such as
/// Keycloak's `realm_access.roles` can be addressed with dots.
fn groups_from_claims(claims: &serde_json::Value, claim: &str) -> Option<Vec<String>> {
    let value = claim
        .split('.')
        .try_fold(claims, |value, key| value.get(key))?;
    match value {
        serde_json::Value::Array(items) => Some(
            items
                .iter()
                .filter_map(|item| item.as_str())
                .map(str::to_string)
                .collect(),
        ),
        serde_json::Value::String(group) => Some(vec![group.clone()]),
        _ => None,
    }
}

/// Reads the payload of an ID token whose signature has already been verified.
fn id_token_payload(token: &str) -> Option<serde_json::Value> {
    let payload = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn identity(
    client: &Client,
    response: &openidconnect::core::CoreTokenResponse,
    nonce: &Nonce,
    groups_claim: &str,
) -> Result<(OidcIdentity, Option<Vec<String>>)> {
    let id_token = response
        .id_token()
        .context("OIDC provider did not return an ID token")?;
    let verifier = client.id_token_verifier();
    let claims = id_token.claims(&verifier, nonce)?;
    if let Some(expected) = claims.access_token_hash() {
        let actual = AccessTokenHash::from_token(
            response.access_token(),
            id_token.signing_alg()?,
            id_token.signing_key(&verifier)?,
        )?;
        if actual != *expected {
            bail!("Invalid access token hash");
        }
    }
    let groups = id_token_payload(&id_token.to_string()).and_then(|payload| groups_from_claims(&payload, groups_claim));
    let identity = OidcIdentity {
        issuer: claims.issuer().to_string(),
        subject: claims.subject().to_string(),
        email: claims.email().map(|e| e.to_string()),
        email_verified: claims.email_verified().unwrap_or(false),
        name: claims
            .name()
            .and_then(|n| n.get(None))
            .map(|n| n.to_string())
            .or_else(|| claims.preferred_username().map(|n| n.to_string())),
        groups: Vec::new(),
    };
    Ok((identity, groups))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_group_claims() {
        let claims = json!({
            "groups": ["admins", "readers"],
            "role": "editor",
            "realm_access": { "roles": ["rsspub"] },
            "count": 3
        });
        assert_eq!(groups_from_claims(&claims, "groups"), Some(vec!["admins".into(), "readers".into()]));
        assert_eq!(groups_from_claims(&claims, "role"), Some(vec!["editor".into()]));
        assert_eq!(groups_from_claims(&claims, "realm_access.roles"), Some(vec!["rsspub".into()]));
        assert_eq!(groups_from_claims(&claims, "count"), None);
        assert_eq!(groups_from_claims(&claims, "missing"), None);
    }

    #[test]
    fn decodes_id_token_payload() {
        let payload = URL_SAFE_NO_PAD.encode(br#"{"groups":["a"]}"#);
        let token = format!("header.{payload}.signature");
        assert_eq!(id_token_payload(&token), Some(json!({ "groups": ["a"] })));
        assert_eq!(id_token_payload("bad"), None);
    }

    #[test]
    fn groups_scope_is_requested_only_when_configured() {
        let url = url::Url::parse("https://rss.example.com/app").unwrap();
        let settings = OidcSettings::new("https://auth.example.com", "rsspub", None, &url, "openid email groups").unwrap();
        assert_eq!(settings.scopes, vec!["email", "groups"]);
        assert_eq!(settings.redirect_url.as_str(), "https://rss.example.com/app/auth/callback");
        assert_eq!(settings.groups_claim, DEFAULT_GROUPS_CLAIM);
    }
}