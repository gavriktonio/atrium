//! OAuth as the user, for Gmail: a service account cannot read a consumer
//! mailbox. The user signs in once on a machine with a browser
//! (`atrium-hub gmail sign-in`: the loopback flow with PKCE), which gives
//! a refresh token; the hub trades it for hour-long access tokens.
//!
//! The OAuth client must be a Desktop app in a Google Cloud project whose
//! consent screen is **published** (In production): while it is in
//! Testing, Google expires refresh tokens after seven days.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Url;
use serde::Deserialize;

use crate::client::GoogleError;

/// Read mail and labels, never change them; and pull the Pub/Sub
/// subscription that announces new mail.
pub const GMAIL_SCOPES: &str =
    "https://www.googleapis.com/auth/gmail.readonly https://www.googleapis.com/auth/pubsub";

pub const AUTH_URI: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
/// A token is renewed this long before it expires.
const RENEW_BEFORE: Duration = Duration::from_secs(120);

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default = "default_expiry")]
    expires_in: u64,
    refresh_token: Option<String>,
}

fn default_expiry() -> u64 {
    3600
}

#[derive(Deserialize)]
struct TokenError {
    error: String,
    #[serde(default)]
    error_description: String,
}

/// An OAuth client: its id and secret (a Desktop app's secret is not
/// confidential, but it is kept in an env var like every other).
#[derive(Clone)]
pub struct OAuthClient {
    pub client_id: String,
    client_secret: String,
    token_uri: String,
}

impl std::fmt::Debug for OAuthClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthClient")
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

impl OAuthClient {
    pub fn new(client_id: &str, client_secret: &str) -> Self {
        Self {
            client_id: client_id.trim().to_owned(),
            client_secret: client_secret.trim().to_owned(),
            token_uri: TOKEN_URI.to_owned(),
        }
    }

    /// Points token requests at another endpoint (tests).
    pub fn with_token_uri(mut self, uri: &str) -> Self {
        self.token_uri = uri.to_owned();
        self
    }

    async fn token_request(
        &self,
        http: &reqwest::Client,
        form: &[(&str, &str)],
    ) -> Result<TokenResponse, GoogleError> {
        let mut form = form.to_vec();
        form.extend([
            ("client_id", self.client_id.as_str()),
            ("client_secret", self.client_secret.as_str()),
        ]);
        let res = http
            .post(&self.token_uri)
            .form(&form)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|e| GoogleError::Network(format!("token request: {e}")))?;
        let status = res.status().as_u16();
        let text = res.text().await.unwrap_or_default();
        if status != 200 {
            let message = match serde_json::from_str::<TokenError>(&text) {
                // `invalid_grant`: the refresh token was revoked or expired.
                Ok(e) => format!("{}: {}", e.error, e.error_description),
                Err(_) => text.chars().take(300).collect(),
            };
            return Err(if status >= 500 {
                GoogleError::Network(format!("token endpoint answered {status}: {message}"))
            } else {
                GoogleError::Auth(format!("token endpoint answered {status}: {message}"))
            });
        }
        serde_json::from_str(&text)
            .map_err(|e| GoogleError::Network(format!("bad token response: {e}")))
    }
}

/// Access tokens from a refresh token, cached.
pub struct UserTokens {
    client: OAuthClient,
    refresh_token: String,
    http: reqwest::Client,
    cached: Mutex<Option<(String, Instant)>>,
    /// One token request at a time.
    fetching: tokio::sync::Mutex<()>,
}

impl UserTokens {
    pub fn new(client: OAuthClient, refresh_token: &str, http: reqwest::Client) -> Self {
        Self {
            client,
            refresh_token: refresh_token.trim().to_owned(),
            http,
            cached: Mutex::new(None),
            fetching: tokio::sync::Mutex::new(()),
        }
    }

    fn cached(&self) -> Option<String> {
        let c = self.cached.lock().expect("token cache");
        c.as_ref()
            .filter(|(_, until)| Instant::now() < *until)
            .map(|(t, _)| t.clone())
    }

    /// Forgets the cached token (after a 401).
    pub fn invalidate(&self) {
        *self.cached.lock().expect("token cache") = None;
    }

    pub async fn token(&self) -> Result<String, GoogleError> {
        if let Some(t) = self.cached() {
            return Ok(t);
        }
        let _one = self.fetching.lock().await;
        if let Some(t) = self.cached() {
            return Ok(t);
        }
        let t = self
            .client
            .token_request(
                &self.http,
                &[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", self.refresh_token.as_str()),
                ],
            )
            .await?;
        let life = Duration::from_secs(t.expires_in).saturating_sub(RENEW_BEFORE);
        *self.cached.lock().expect("token cache") =
            Some((t.access_token.clone(), Instant::now() + life));
        Ok(t.access_token)
    }
}

/// One sign-in in progress: the PKCE verifier and the state that the
/// redirect must carry back.
pub struct SignIn {
    pub redirect_uri: String,
    pub state: String,
    verifier: String,
}

fn random_token() -> String {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("system randomness");
    URL_SAFE_NO_PAD.encode(bytes)
}

impl SignIn {
    /// A sign-in that will be redirected to `redirect_uri` (a loopback
    /// address the caller listens on, e.g. `http://127.0.0.1:53682/`).
    pub fn new(redirect_uri: &str) -> Self {
        Self {
            redirect_uri: redirect_uri.to_owned(),
            state: random_token(),
            verifier: random_token(),
        }
    }

    /// The page to open in a browser. `prompt=consent` with offline access
    /// makes Google return a refresh token even when the user signed in
    /// before.
    pub fn url(&self, client: &OAuthClient, scopes: &str) -> String {
        let challenge = URL_SAFE_NO_PAD.encode(digest(&SHA256, self.verifier.as_bytes()));
        let mut url = Url::parse(AUTH_URI).expect("auth URI");
        url.query_pairs_mut()
            .append_pair("client_id", &client.client_id)
            .append_pair("redirect_uri", &self.redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", scopes)
            .append_pair("access_type", "offline")
            .append_pair("prompt", "consent")
            .append_pair("state", &self.state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        url.into()
    }

    /// Reads the redirect's query (`code`, `state`, or `error`): the code,
    /// once the state matches.
    pub fn code_from(&self, query: &str) -> Result<String, GoogleError> {
        let url = Url::parse(&format!("http://loopback/?{query}"))
            .map_err(|e| GoogleError::Auth(format!("bad redirect: {e}")))?;
        let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        let get = |k: &str| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        if let Some(e) = get("error") {
            return Err(GoogleError::Auth(format!("sign-in refused: {e}")));
        }
        if get("state").as_deref() != Some(self.state.as_str()) {
            return Err(GoogleError::Auth(
                "the redirect's state does not match".into(),
            ));
        }
        get("code").ok_or_else(|| GoogleError::Auth("the redirect has no code".into()))
    }

    /// Trades the code for tokens; answers the refresh token.
    pub async fn finish(
        &self,
        client: &OAuthClient,
        http: &reqwest::Client,
        code: &str,
    ) -> Result<String, GoogleError> {
        let t = client
            .token_request(
                http,
                &[
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("redirect_uri", self.redirect_uri.as_str()),
                    ("code_verifier", self.verifier.as_str()),
                ],
            )
            .await?;
        t.refresh_token.ok_or_else(|| {
            GoogleError::Auth(
                "Google sent no refresh token; remove Atrium's access at \
                 myaccount.google.com/permissions and sign in again"
                    .into(),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn refresh_tokens_become_cached_access_tokens() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("grant_type=refresh_token"))
            .and(body_string_contains("refresh_token=r1"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"access_token": "a1", "expires_in": 3600})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let client =
            OAuthClient::new("id", "secret").with_token_uri(&format!("{}/token", server.uri()));
        let t = UserTokens::new(client, "r1\n", reqwest::Client::new());
        assert_eq!(t.token().await.unwrap(), "a1");
        assert_eq!(t.token().await.unwrap(), "a1", "cached");
    }

    #[tokio::test]
    async fn a_revoked_refresh_token_is_an_auth_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(400).set_body_json(
                serde_json::json!({"error": "invalid_grant", "error_description": "Token has been expired or revoked."}),
            ))
            .mount(&server)
            .await;
        let client = OAuthClient::new("id", "secret").with_token_uri(&server.uri());
        let err = UserTokens::new(client, "r", reqwest::Client::new())
            .token()
            .await
            .unwrap_err();
        assert!(
            matches!(&err, GoogleError::Auth(m) if m.contains("invalid_grant")),
            "{err}"
        );
        assert!(!err.is_transient());
    }

    #[tokio::test]
    async fn sign_in_checks_the_state_and_trades_the_code() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_string_contains("grant_type=authorization_code"))
            .and(body_string_contains("code=c1"))
            .and(body_string_contains("code_verifier="))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({"access_token": "a", "refresh_token": "r-new"}),
                ),
            )
            .mount(&server)
            .await;
        let client = OAuthClient::new("id", "secret").with_token_uri(&server.uri());
        let s = SignIn::new("http://127.0.0.1:5000/");
        let url = s.url(&client, GMAIL_SCOPES);
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("access_type=offline"));
        assert!(url.contains(&format!("state={}", s.state)));
        assert!(!url.contains(&s.verifier), "the verifier stays secret");

        assert!(s.code_from("code=c1&state=wrong").is_err());
        assert!(s.code_from("error=access_denied").is_err());
        let code = s.code_from(&format!("code=c1&state={}", s.state)).unwrap();
        let refresh = s
            .finish(&client, &reqwest::Client::new(), &code)
            .await
            .unwrap();
        assert_eq!(refresh, "r-new");
    }
}
