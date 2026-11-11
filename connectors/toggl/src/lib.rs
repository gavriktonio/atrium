//! Toggl Track connector (M7, ADR 0026): a small read-only client for the
//! Toggl Track v9 API. The hub's time-tracking job mirrors the entries it
//! reads into Notion; nothing here writes to Toggl.
//!
//! - [`TogglClient::entries_since`]: entries changed since a moment,
//!   deletions included (`/me/time_entries?since=`).
//! - [`TogglClient::entries_between`]: entries that started in a window
//!   (`/me/time_entries?start_date=&end_date=`).
//! - [`TogglClient::projects`], [`TogglClient::clients`],
//!   [`TogglClient::workspace`]: names for the ids on an entry.
//!
//! Rate limits (429) and server errors are retried a few times with
//! backoff inside one call. The free plan's hourly quota (402) is not: the
//! caller tries again at its next run.

use std::time::Duration;

use base64::Engine;
use chrono::{DateTime, Utc};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;

/// The `connector` of Toggl refs and audit rows.
pub const CONNECTOR_ID: &str = "toggl";
const DEFAULT_BASE: &str = "https://api.track.toggl.com";
const ATTEMPTS: u32 = 4;
const TIMEOUT: Duration = Duration::from_secs(60);
/// Longest `Retry-After` waited for inside one call.
const MAX_WAIT: Duration = Duration::from_secs(60);

#[derive(Debug, thiserror::Error)]
pub enum TogglError {
    /// No answer, or a server error that may pass.
    #[error("toggl unreachable: {0}")]
    Network(String),
    /// The plan's hourly API quota is used up.
    #[error("toggl API quota used up: {0}")]
    Quota(String),
    #[error("toggl API {status}: {message}")]
    Api { status: u16, message: String },
    #[error("toggl response: {0}")]
    Decode(String),
}

impl TogglError {
    /// Whether trying again later may succeed.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Network(_) | Self::Quota(_) => true,
            Self::Api { status, .. } => *status == 429 || *status >= 500,
            Self::Decode(_) => false,
        }
    }
}

impl From<TogglError> for atrium_core::Error {
    fn from(e: TogglError) -> Self {
        if e.is_transient() {
            atrium_core::Error::Unavailable(e.to_string())
        } else {
            atrium_core::Error::connector(CONNECTOR_ID, e.to_string())
        }
    }
}

type TResult<T> = std::result::Result<T, TogglError>;

/// One time entry as `/me/time_entries` returns it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TimeEntry {
    pub id: i64,
    #[serde(default)]
    pub workspace_id: Option<i64>,
    #[serde(default)]
    pub project_id: Option<i64>,
    #[serde(default)]
    pub task_id: Option<i64>,
    #[serde(default)]
    pub user_id: Option<i64>,
    #[serde(default)]
    pub description: Option<String>,
    pub start: DateTime<Utc>,
    /// `None` while the timer runs.
    #[serde(default)]
    pub stop: Option<DateTime<Utc>>,
    /// Seconds; negative while the timer runs.
    #[serde(default)]
    pub duration: i64,
    #[serde(default)]
    pub billable: bool,
    /// Tag names.
    #[serde(default, deserialize_with = "null_as_default")]
    pub tags: Vec<String>,
    /// Last change.
    pub at: DateTime<Utc>,
    #[serde(default)]
    pub server_deleted_at: Option<DateTime<Utc>>,
    /// With `meta=true`.
    #[serde(default)]
    pub project_name: Option<String>,
    #[serde(default)]
    pub client_name: Option<String>,
    #[serde(default)]
    pub task_name: Option<String>,
}

impl TimeEntry {
    pub fn is_running(&self) -> bool {
        self.stop.is_none() || self.duration < 0
    }

    pub fn is_deleted(&self) -> bool {
        self.server_deleted_at.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Project {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub client_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Client {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Workspace {
    pub id: i64,
    pub name: String,
}

fn null_as_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Clone)]
pub struct TogglClient {
    http: reqwest::Client,
    base: String,
    auth: String,
}

impl std::fmt::Debug for TogglClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the token.
        f.debug_struct("TogglClient")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl TogglClient {
    pub fn new(token: &str) -> Self {
        Self::with_base(token, DEFAULT_BASE)
    }

    /// A client for another API root (tests).
    pub fn with_base(token: &str, base: &str) -> Self {
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .user_agent(concat!("atrium-toggl/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("reqwest client");
        let basic = base64::engine::general_purpose::STANDARD.encode(format!("{token}:api_token"));
        Self {
            http,
            base: base.trim_end_matches('/').to_owned(),
            auth: format!("Basic {basic}"),
        }
    }

    pub async fn workspace(&self, workspace: i64) -> TResult<Workspace> {
        self.get(&format!("/api/v9/workspaces/{workspace}"), &[])
            .await
    }

    /// Every project, archived ones too.
    pub async fn projects(&self, workspace: i64) -> TResult<Vec<Project>> {
        let mut out = Vec::new();
        for page in 1.. {
            let batch: Vec<Project> = self
                .get(
                    &format!("/api/v9/workspaces/{workspace}/projects"),
                    &[
                        ("active", "both".into()),
                        ("per_page", "200".into()),
                        ("page", page.to_string()),
                    ],
                )
                .await
                .map(Option::<Vec<Project>>::unwrap_or_default)?;
            let last = batch.len() < 200;
            out.extend(batch);
            if last {
                break;
            }
        }
        Ok(out)
    }

    /// Every client, archived ones too.
    pub async fn clients(&self, workspace: i64) -> TResult<Vec<Client>> {
        self.get::<Option<Vec<Client>>>(
            &format!("/api/v9/workspaces/{workspace}/clients"),
            &[("status", "both".into())],
        )
        .await
        .map(Option::unwrap_or_default)
    }

    /// Entries changed since `since`, deleted ones included.
    pub async fn entries_since(&self, since: DateTime<Utc>) -> TResult<Vec<TimeEntry>> {
        self.get(
            "/api/v9/me/time_entries",
            &[
                ("since", since.timestamp().to_string()),
                ("meta", "true".into()),
            ],
        )
        .await
    }

    /// Entries that started in `[from, to)`.
    pub async fn entries_between(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> TResult<Vec<TimeEntry>> {
        let fmt = |t: DateTime<Utc>| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        self.get(
            "/api/v9/me/time_entries",
            &[
                ("start_date", fmt(from)),
                ("end_date", fmt(to)),
                ("meta", "true".into()),
            ],
        )
        .await
    }

    async fn get<T: DeserializeOwned>(&self, path: &str, query: &[(&str, String)]) -> TResult<T> {
        let url = format!("{}{path}", self.base);
        let mut attempt = 0;
        loop {
            attempt += 1;
            let sent = self
                .http
                .request(Method::GET, &url)
                .header("Authorization", &self.auth)
                .query(query)
                .send()
                .await;
            let res = match sent {
                Ok(r) => r,
                Err(e) if attempt < ATTEMPTS => {
                    tracing::debug!(error = %e, "toggl request failed, retrying");
                    tokio::time::sleep(backoff(attempt)).await;
                    continue;
                }
                Err(e) => return Err(TogglError::Network(e.to_string())),
            };
            let status = res.status();
            if status.is_success() {
                let text = res
                    .text()
                    .await
                    .map_err(|e| TogglError::Network(e.to_string()))?;
                return serde_json::from_str(&text).map_err(|e| TogglError::Decode(e.to_string()));
            }
            let wait = res
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(Duration::from_secs);
            let message: String = res
                .text()
                .await
                .unwrap_or_default()
                .chars()
                .take(500)
                .collect();
            if status == StatusCode::PAYMENT_REQUIRED {
                return Err(TogglError::Quota(message));
            }
            let retry = status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error();
            if retry && attempt < ATTEMPTS {
                let wait = wait.unwrap_or_else(|| backoff(attempt)).min(MAX_WAIT);
                tokio::time::sleep(wait).await;
                continue;
            }
            if status.is_server_error() {
                return Err(TogglError::Network(format!("{status}: {message}")));
            }
            return Err(TogglError::Api {
                status: status.as_u16(),
                message,
            });
        }
    }
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_secs(1 << attempt.min(5))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn entry_json(id: i64) -> serde_json::Value {
        serde_json::json!({
            "id": id, "workspace_id": 7, "project_id": 11, "task_id": null,
            "user_id": 3, "description": "Write the report",
            "start": "2026-06-26T09:03:00+00:00", "stop": "2026-06-26T09:31:15Z",
            "duration": 1695, "billable": true, "tags": null,
            "at": "2026-06-26T10:15:15.911822Z", "server_deleted_at": null,
            "project_name": "Example project", "client_name": "Example client"
        })
    }

    #[tokio::test]
    async fn reads_changed_entries_with_basic_auth() {
        let server = MockServer::start().await;
        // "secret:api_token" in base64.
        Mock::given(method("GET"))
            .and(path("/api/v9/me/time_entries"))
            .and(query_param("since", "1782468328"))
            .and(query_param("meta", "true"))
            .and(header("authorization", "Basic c2VjcmV0OmFwaV90b2tlbg=="))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                entry_json(1),
                { "id": 2, "start": "2026-06-25T08:00:00Z", "stop": null, "duration": -1782468000,
                  "at": "2026-06-26T10:00:00Z", "server_deleted_at": "2026-06-26T10:00:00Z" }
            ])))
            .mount(&server)
            .await;
        let c = TogglClient::with_base("secret", &server.uri());
        let since = DateTime::from_timestamp(1_782_468_328, 0).unwrap();
        let got = c.entries_since(since).await.unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].duration, 1695);
        assert!(got[0].tags.is_empty());
        assert_eq!(got[0].project_name.as_deref(), Some("Example project"));
        assert!(!got[0].is_running() && !got[0].is_deleted());
        assert!(got[1].is_running() && got[1].is_deleted());
    }

    #[tokio::test]
    async fn retries_rate_limits_but_not_the_quota() {
        let server = MockServer::start().await;
        Mock::given(path("/api/v9/workspaces/7/clients"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(path("/api/v9/workspaces/7/clients"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!(null)))
            .mount(&server)
            .await;
        Mock::given(path("/api/v9/workspaces/7"))
            .respond_with(ResponseTemplate::new(402).set_body_string("hourly limit"))
            .mount(&server)
            .await;
        let c = TogglClient::with_base("t", &server.uri());
        assert!(c.clients(7).await.unwrap().is_empty());
        let err = c.workspace(7).await.unwrap_err();
        assert!(matches!(err, TogglError::Quota(_)), "{err}");
        assert!(err.is_transient());
    }

    #[tokio::test]
    async fn pages_through_projects() {
        let server = MockServer::start().await;
        let full: Vec<_> = (0..200)
            .map(|i| serde_json::json!({ "id": i, "name": format!("p{i}") }))
            .collect();
        Mock::given(path("/api/v9/workspaces/7/projects"))
            .and(query_param("page", "1"))
            .and(query_param("active", "both"))
            .respond_with(ResponseTemplate::new(200).set_body_json(full))
            .mount(&server)
            .await;
        Mock::given(path("/api/v9/workspaces/7/projects"))
            .and(query_param("page", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                { "id": 500, "name": "last", "client_id": 4 }
            ])))
            .mount(&server)
            .await;
        let c = TogglClient::with_base("t", &server.uri());
        let got = c.projects(7).await.unwrap();
        assert_eq!(got.len(), 201);
        assert_eq!(got[200].client_id, Some(4));
    }
}
