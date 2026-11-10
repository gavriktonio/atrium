//! Service account auth: the hub signs a JWT with the account's private key
//! (RS256) and trades it for an access token at Google's token endpoint
//! (the OAuth 2.0 JWT bearer flow). Tokens last an hour and are cached until
//! shortly before they expire. The user gives the service account access by
//! sharing calendars with its email address.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::json;

use crate::client::GoogleError;

/// Read and write events, and read calendar metadata (name, time zone).
pub const SCOPE_WRITE: &str = "https://www.googleapis.com/auth/calendar.events https://www.googleapis.com/auth/calendar.readonly";
/// Read events and calendar metadata.
pub const SCOPE_READ: &str = "https://www.googleapis.com/auth/calendar.events.readonly https://www.googleapis.com/auth/calendar.readonly";

const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
/// A token is renewed this long before it expires.
const RENEW_BEFORE: Duration = Duration::from_secs(120);

/// The fields of a service account's JSON key that the hub needs.
#[derive(Clone, Deserialize)]
pub struct ServiceAccountKey {
    pub client_email: String,
    /// PKCS#8, PEM.
    private_key: String,
    #[serde(default = "default_token_uri")]
    pub token_uri: String,
}

fn default_token_uri() -> String {
    DEFAULT_TOKEN_URI.to_owned()
}

impl std::fmt::Debug for ServiceAccountKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceAccountKey")
            .field("client_email", &self.client_email)
            .field("token_uri", &self.token_uri)
            .finish_non_exhaustive()
    }
}

impl ServiceAccountKey {
    /// Parses the JSON key Google downloads, or its base64 (for env files
    /// that cannot hold quotes and newlines). The key must sign.
    pub fn parse(text: &str) -> Result<Self, GoogleError> {
        let text = text.trim();
        let json = if text.starts_with('{') {
            text.to_owned()
        } else {
            let bytes = STANDARD
                .decode(text.split_whitespace().collect::<String>())
                .map_err(|e| GoogleError::Auth(format!("key is neither JSON nor base64: {e}")))?;
            String::from_utf8(bytes)
                .map_err(|_| GoogleError::Auth("base64 key is not UTF-8".into()))?
        };
        let key: Self = serde_json::from_str(&json)
            .map_err(|e| GoogleError::Auth(format!("bad service account key: {e}")))?;
        key.signer()?;
        Ok(key)
    }

    /// A key from parts (tests).
    pub fn new(client_email: &str, private_key_pem: &str, token_uri: &str) -> Self {
        Self {
            client_email: client_email.to_owned(),
            private_key: private_key_pem.to_owned(),
            token_uri: token_uri.to_owned(),
        }
    }

    fn signer(&self) -> Result<RsaKeyPair, GoogleError> {
        let b64: String = self
            .private_key
            .lines()
            .map(str::trim)
            .filter(|l| !l.starts_with("-----"))
            .collect();
        let der = STANDARD
            .decode(b64)
            .map_err(|e| GoogleError::Auth(format!("private key is not PEM: {e}")))?;
        RsaKeyPair::from_pkcs8(&der)
            .map_err(|e| GoogleError::Auth(format!("private key rejected: {e}")))
    }

    /// The signed assertion for `scope`, valid for an hour from `now`
    /// (unix seconds).
    pub fn assertion(&self, scope: &str, now: i64) -> Result<String, GoogleError> {
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
        let claims = json!({
            "iss": self.client_email,
            "scope": scope,
            "aud": self.token_uri,
            "iat": now,
            "exp": now + 3600,
        });
        let claims = URL_SAFE_NO_PAD.encode(claims.to_string());
        let message = format!("{header}.{claims}");
        let key = self.signer()?;
        let mut sig = vec![0; key.public_modulus_len()];
        key.sign(
            &RSA_PKCS1_SHA256,
            &SystemRandom::new(),
            message.as_bytes(),
            &mut sig,
        )
        .map_err(|_| GoogleError::Auth("signing failed".into()))?;
        Ok(format!("{message}.{}", URL_SAFE_NO_PAD.encode(sig)))
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default = "default_expiry")]
    expires_in: u64,
}

fn default_expiry() -> u64 {
    3600
}

/// Access tokens for one service account and scope, cached.
pub struct TokenSource {
    key: ServiceAccountKey,
    scope: &'static str,
    http: reqwest::Client,
    cached: Mutex<Option<(String, Instant)>>,
    /// One token request at a time.
    fetching: tokio::sync::Mutex<()>,
}

impl TokenSource {
    pub fn new(key: ServiceAccountKey, scope: &'static str, http: reqwest::Client) -> Self {
        Self {
            key,
            scope,
            http,
            cached: Mutex::new(None),
            fetching: tokio::sync::Mutex::new(()),
        }
    }

    pub fn client_email(&self) -> &str {
        &self.key.client_email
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
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let assertion = self.key.assertion(self.scope, now)?;
        let res = self
            .http
            .post(&self.key.token_uri)
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                ("assertion", assertion.as_str()),
            ])
            .send()
            .await
            .map_err(|e| GoogleError::Network(format!("token request: {e}")))?;
        let status = res.status().as_u16();
        if status != 200 {
            let body = res.text().await.unwrap_or_default();
            return Err(if status >= 500 {
                GoogleError::Network(format!("token endpoint answered {status}: {body}"))
            } else {
                GoogleError::Auth(format!("token endpoint answered {status}: {body}"))
            });
        }
        let t: TokenResponse = res
            .json()
            .await
            .map_err(|e| GoogleError::Network(format!("bad token response: {e}")))?;
        let life = Duration::from_secs(t.expires_in).saturating_sub(RENEW_BEFORE);
        *self.cached.lock().expect("token cache") =
            Some((t.access_token.clone(), Instant::now() + life));
        Ok(t.access_token)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use aws_lc_rs::encoding::AsDer;
    use aws_lc_rs::rsa::KeySize;
    use aws_lc_rs::signature::{RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};

    /// A fresh RSA key as PEM, and its public key for verifying.
    pub(crate) fn test_key() -> (String, Vec<u8>) {
        let pair = RsaKeyPair::generate(KeySize::Rsa2048).unwrap();
        let der = pair.as_der().unwrap();
        let body = STANDARD.encode(der.as_ref());
        let pem = format!("-----BEGIN PRIVATE KEY-----\n{body}\n-----END PRIVATE KEY-----\n");
        use aws_lc_rs::signature::KeyPair;
        (pem, pair.public_key().as_ref().to_vec())
    }

    #[test]
    fn signs_a_verifiable_assertion_and_parses_base64_keys() {
        let (pem, public) = test_key();
        let json = json!({
            "type": "service_account", "client_email": "atrium@p.iam.gserviceaccount.com",
            "private_key": pem, "token_uri": "https://oauth2.example/token"
        })
        .to_string();
        let key = ServiceAccountKey::parse(&json).unwrap();
        let b64 = ServiceAccountKey::parse(&STANDARD.encode(&json)).unwrap();
        assert_eq!(b64.client_email, key.client_email);

        let jwt = key.assertion(SCOPE_READ, 1_700_000_000).unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let claims: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["aud"], "https://oauth2.example/token");
        assert_eq!(claims["exp"], 1_700_003_600);
        let sig = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, public)
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig)
            .unwrap();

        assert!(ServiceAccountKey::parse("not a key").is_err());
        let bad =
            json!({ "client_email": "a", "private_key": "-----BEGIN-----\nAAAA\n-----END-----" });
        assert!(ServiceAccountKey::parse(&bad.to_string()).is_err());
        assert!(!format!("{key:?}").contains("PRIVATE"));
    }
}
