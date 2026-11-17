//! A small Google Calendar v3 client: list, get, insert, update, patch and
//! delete events, and read a calendar's name and time zone. One client per
//! Google account; it gets its access tokens from a [`TokenSource`].
//!
//! Rate limits (429, or 403 `rateLimitExceeded`) and server errors are
//! retried a few times with backoff inside one call; anything else is the
//! caller's (the outbox's) to retry.

use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::{Method, Url};
use serde::Deserialize;
use serde_json::Value;

use crate::auth::TokenSource;

const DEFAULT_BASE: &str = "https://www.googleapis.com/calendar/v3/";
const ATTEMPTS: u32 = 4;
const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum GoogleError {
    /// The key or the token exchange was refused.
    #[error("google auth: {0}")]
    Auth(String),
    /// No answer, or a server error that may pass.
    #[error("google unreachable: {0}")]
    Network(String),
    #[error("google API {status}: {message}")]
    Api {
        status: u16,
        reason: Option<String>,
        message: String,
    },
}

impl GoogleError {
    /// Whether trying again later may succeed.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Network(_) => true,
            Self::Auth(_) => false,
            Self::Api { status, reason, .. } => {
                *status == 429 || *status >= 500 || is_rate_limit(*status, reason.as_deref())
            }
        }
    }

    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Api { status, .. } => Some(*status),
            _ => None,
        }
    }
}

impl From<GoogleError> for atrium_core::Error {
    fn from(e: GoogleError) -> Self {
        if e.is_transient() {
            atrium_core::Error::Unavailable(e.to_string())
        } else {
            atrium_core::Error::connector(crate::CONNECTOR_ID, e.to_string())
        }
    }
}

fn is_rate_limit(status: u16, reason: Option<&str>) -> bool {
    status == 403 && matches!(reason, Some("rateLimitExceeded" | "userRateLimitExceeded"))
}

#[derive(Deserialize)]
struct ErrorBody {
    error: ErrorDetail,
}

#[derive(Deserialize)]
struct ErrorDetail {
    #[serde(default)]
    message: String,
    #[serde(default)]
    errors: Vec<ErrorItem>,
}

#[derive(Deserialize)]
struct ErrorItem {
    reason: Option<String>,
}

/// A calendar's metadata.
#[derive(Debug, Clone, Deserialize)]
pub struct CalendarMeta {
    pub id: String,
    #[serde(default)]
    pub summary: String,
    #[serde(rename = "timeZone")]
    pub time_zone: Option<String>,
}

/// Whether an `accessRole` lets Atrium change events.
pub fn can_write(role: &str) -> bool {
    matches!(role, "owner" | "writer")
}

/// Which events [`CalendarClient::list_events`] returns.
#[derive(Debug, Clone, Default)]
pub struct EventQuery {
    pub time_min: Option<DateTime<Utc>>,
    pub time_max: Option<DateTime<Utc>>,
    /// `key=value` on the events' private extended properties.
    pub private_property: Option<String>,
    /// Expand recurring events into instances.
    pub single_events: bool,
    /// Include cancelled (deleted) events.
    pub show_deleted: bool,
    /// Only events changed since then.
    pub updated_min: Option<DateTime<Utc>>,
}

pub struct CalendarClient {
    http: reqwest::Client,
    tokens: TokenSource,
    base: Url,
    retry_base: Duration,
}

impl CalendarClient {
    pub fn new(tokens: TokenSource, http: reqwest::Client) -> Self {
        Self {
            http,
            tokens,
            base: Url::parse(DEFAULT_BASE).expect("base URL"),
            retry_base: Duration::from_millis(500),
        }
    }

    /// A client for a service account; `writable` asks for the scope that
    /// may change events.
    pub fn for_key(key: crate::auth::ServiceAccountKey, writable: bool) -> Self {
        let scope = if writable {
            crate::auth::SCOPE_WRITE
        } else {
            crate::auth::SCOPE_READ
        };
        let http = reqwest::Client::new();
        Self::new(TokenSource::new(key, scope, http.clone()), http)
    }

    /// Points the client at another base URL (tests).
    pub fn with_base(mut self, base: &str) -> Self {
        let mut base = base.to_owned();
        if !base.ends_with('/') {
            base.push('/');
        }
        self.base = Url::parse(&base).expect("base URL");
        self.retry_base = Duration::from_millis(1);
        self
    }

    /// The service account's address, which calendars are shared with.
    pub fn client_email(&self) -> &str {
        self.tokens.client_email()
    }

    fn url(&self, segments: &[&str]) -> Url {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("base URL has a path")
            .pop_if_empty()
            .extend(segments);
        url
    }

    async fn call(
        &self,
        method: Method,
        url: Url,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<Option<Value>, GoogleError> {
        send(
            &self.http,
            Auth::Service(&self.tokens),
            Request {
                method,
                url,
                query,
                body,
                timeout: TIMEOUT,
                retry_base: self.retry_base,
            },
        )
        .await
    }

    pub async fn calendar(&self, calendar: &str) -> Result<CalendarMeta, GoogleError> {
        let v = self
            .call(Method::GET, self.url(&["calendars", calendar]), &[], None)
            .await?
            .unwrap_or_default();
        serde_json::from_value(v).map_err(|e| GoogleError::Network(format!("bad calendar: {e}")))
    }

    /// Every event matching `q`, following pages.
    pub async fn list_events(
        &self,
        calendar: &str,
        q: &EventQuery,
    ) -> Result<Vec<Value>, GoogleError> {
        Ok(self.list_events_role(calendar, q).await?.0)
    }

    /// [`list_events`](Self::list_events), with the access Google gives
    /// Atrium to the calendar (`accessRole`: `owner`, `writer`, `reader`
    /// or `freeBusyReader`).
    pub async fn list_events_role(
        &self,
        calendar: &str,
        q: &EventQuery,
    ) -> Result<(Vec<Value>, Option<String>), GoogleError> {
        let url = self.url(&["calendars", calendar, "events"]);
        let mut query: Vec<(&str, String)> = vec![("maxResults", "2500".into())];
        if let Some(t) = q.time_min {
            query.push(("timeMin", t.to_rfc3339()));
        }
        if let Some(t) = q.time_max {
            query.push(("timeMax", t.to_rfc3339()));
        }
        if let Some(p) = &q.private_property {
            query.push(("privateExtendedProperty", p.clone()));
        }
        if q.single_events {
            query.push(("singleEvents", "true".into()));
            query.push(("orderBy", "startTime".into()));
        }
        if q.show_deleted {
            query.push(("showDeleted", "true".into()));
        }
        if let Some(t) = q.updated_min {
            query.push(("updatedMin", t.to_rfc3339()));
        }
        let mut out = Vec::new();
        let mut role = None;
        let mut page: Option<String> = None;
        loop {
            let mut qp = query.clone();
            if let Some(p) = &page {
                qp.push(("pageToken", p.clone()));
            }
            let v = self
                .call(Method::GET, url.clone(), &qp, None)
                .await?
                .unwrap_or_default();
            if let Some(items) = v.get("items").and_then(Value::as_array) {
                out.extend(items.iter().cloned());
            }
            if let Some(r) = v.get("accessRole").and_then(Value::as_str) {
                role = Some(r.to_owned());
            }
            match v.get("nextPageToken").and_then(Value::as_str) {
                Some(p) => page = Some(p.to_owned()),
                None => return Ok((out, role)),
            }
        }
    }

    /// One event; None when it does not exist. Deleted events may come back
    /// with `status: cancelled`.
    pub async fn get_event(&self, calendar: &str, id: &str) -> Result<Option<Value>, GoogleError> {
        match self
            .call(
                Method::GET,
                self.url(&["calendars", calendar, "events", id]),
                &[],
                None,
            )
            .await
        {
            Ok(v) => Ok(v),
            Err(e) if matches!(e.status(), Some(404 | 410)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Writes the whole event under `id`: an update, or an insert when the
    /// id is new. A deleted event with that id is restored. Safe to repeat.
    pub async fn put_event(
        &self,
        calendar: &str,
        id: &str,
        body: &Value,
    ) -> Result<Value, GoogleError> {
        let mut body = body.clone();
        body["id"] = id.into();
        body["status"] = "confirmed".into();
        let item = self.url(&["calendars", calendar, "events", id]);
        for _ in 0..2 {
            match self.call(Method::PUT, item.clone(), &[], Some(&body)).await {
                Ok(v) => return Ok(v.unwrap_or_default()),
                Err(e) if matches!(e.status(), Some(404 | 410)) => {}
                Err(e) => return Err(e),
            }
            let list = self.url(&["calendars", calendar, "events"]);
            match self.call(Method::POST, list, &[], Some(&body)).await {
                Ok(v) => return Ok(v.unwrap_or_default()),
                // Created meanwhile (or deleted, and the id is taken): update.
                Err(e) if e.status() == Some(409) => {}
                Err(e) => return Err(e),
            }
        }
        Err(GoogleError::Api {
            status: 409,
            reason: None,
            message: format!("event {id} could neither be updated nor inserted"),
        })
    }

    /// Changes only the fields in `patch`.
    pub async fn patch_event(
        &self,
        calendar: &str,
        id: &str,
        patch: &Value,
    ) -> Result<Value, GoogleError> {
        Ok(self
            .call(
                Method::PATCH,
                self.url(&["calendars", calendar, "events", id]),
                &[],
                Some(patch),
            )
            .await?
            .unwrap_or_default())
    }

    /// Deletes an event; one that is already gone counts as deleted.
    pub async fn delete_event(&self, calendar: &str, id: &str) -> Result<(), GoogleError> {
        match self
            .call(
                Method::DELETE,
                self.url(&["calendars", calendar, "events", id]),
                &[("sendUpdates", "none".into())],
                None,
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(e) if matches!(e.status(), Some(404 | 410)) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

/// Where a call's access token comes from.
#[derive(Clone, Copy)]
pub(crate) enum Auth<'a> {
    Service(&'a TokenSource),
    User(&'a crate::oauth::UserTokens),
}

impl Auth<'_> {
    async fn token(&self) -> Result<String, GoogleError> {
        match self {
            Self::Service(t) => t.token().await,
            Self::User(t) => t.token().await,
        }
    }

    fn invalidate(&self) {
        match self {
            Self::Service(t) => t.invalidate(),
            Self::User(t) => t.invalidate(),
        }
    }
}

/// One Google API request.
pub(crate) struct Request<'a> {
    pub method: Method,
    pub url: Url,
    pub query: &'a [(&'a str, String)],
    pub body: Option<&'a Value>,
    pub timeout: Duration,
    /// The first wait before a retry; it doubles each time.
    pub retry_base: Duration,
}

/// Sends a request with a fresh token, retrying rate limits and server
/// errors a few times, and a 401 once with a new token. Answers the JSON
/// body, None when it is empty.
pub(crate) async fn send(
    http: &reqwest::Client,
    auth: Auth<'_>,
    r: Request<'_>,
) -> Result<Option<Value>, GoogleError> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        let token = auth.token().await?;
        let mut req = http
            .request(r.method.clone(), r.url.clone())
            .bearer_auth(token)
            .timeout(r.timeout)
            .query(r.query);
        if let Some(b) = r.body {
            req = req.json(b);
        }
        let err =
            match req.send().await {
                Ok(res) => {
                    let status = res.status().as_u16();
                    let text = res.text().await.unwrap_or_default();
                    if (200..300).contains(&status) {
                        return Ok(if text.trim().is_empty() {
                            None
                        } else {
                            Some(serde_json::from_str(&text).map_err(|e| {
                                GoogleError::Network(format!("bad response body: {e}"))
                            })?)
                        });
                    }
                    if status == 401 && attempt == 1 {
                        auth.invalidate();
                        continue;
                    }
                    let (message, reason) = match serde_json::from_str::<ErrorBody>(&text) {
                        Ok(b) => (
                            b.error.message,
                            b.error.errors.into_iter().find_map(|e| e.reason),
                        ),
                        Err(_) => (text.chars().take(300).collect(), None),
                    };
                    GoogleError::Api {
                        status,
                        reason,
                        message,
                    }
                }
                Err(e) => GoogleError::Network(e.to_string()),
            };
        if !err.is_transient() || attempt >= ATTEMPTS {
            return Err(err);
        }
        let wait = r.retry_base * 2u32.pow(attempt - 1);
        tracing::debug!(error = %err, ?wait, "google call failed, retrying");
        tokio::time::sleep(wait).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{SCOPE_WRITE, ServiceAccountKey};
    use serde_json::json;
    use wiremock::matchers::{body_partial_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    pub async fn client(server: &MockServer) -> CalendarClient {
        let (pem, _) = crate::auth::tests::test_key();
        let key = ServiceAccountKey::new(
            "atrium@p.iam.gserviceaccount.com",
            &pem,
            &format!("{}/token", server.uri()),
        );
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "tok", "expires_in": 3600, "token_type": "Bearer"
            })))
            .mount(server)
            .await;
        let http = reqwest::Client::new();
        CalendarClient::new(TokenSource::new(key, SCOPE_WRITE, http.clone()), http)
            .with_base(&format!("{}/calendar/v3", server.uri()))
    }

    #[tokio::test]
    async fn lists_pages_with_the_token_and_encodes_the_calendar_id() {
        let server = MockServer::start().await;
        let c = client(&server).await;
        Mock::given(method("GET"))
            .and(path("/calendar/v3/calendars/you@gmail.com/events"))
            .and(header("authorization", "Bearer tok"))
            .and(query_param("singleEvents", "true"))
            .and(query_param("pageToken", "p2"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "items": [{ "id": "b" }] })),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/calendar/v3/calendars/you@gmail.com/events"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items": [{ "id": "a" }], "nextPageToken": "p2"
            })))
            .mount(&server)
            .await;
        let q = EventQuery {
            single_events: true,
            ..EventQuery::default()
        };
        let items = c.list_events("you@gmail.com", &q).await.unwrap();
        let ids: Vec<_> = items.iter().map(|i| i["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["a", "b"]);
    }

    #[tokio::test]
    async fn put_inserts_new_ids_and_delete_ignores_gone_events() {
        let server = MockServer::start().await;
        let c = client(&server).await;
        Mock::given(method("PUT"))
            .and(path("/calendar/v3/calendars/cal/events/atrium1"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({
                "error": { "code": 404, "message": "Not Found", "errors": [{ "reason": "notFound" }] }
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/calendar/v3/calendars/cal/events"))
            .and(body_partial_json(
                json!({ "id": "atrium1", "summary": "Sync", "status": "confirmed" }),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "atrium1" })))
            .expect(1)
            .mount(&server)
            .await;
        let v = c
            .put_event("cal", "atrium1", &json!({ "summary": "Sync" }))
            .await
            .unwrap();
        assert_eq!(v["id"], "atrium1");

        Mock::given(method("DELETE"))
            .respond_with(ResponseTemplate::new(410))
            .mount(&server)
            .await;
        c.delete_event("cal", "gone").await.unwrap();
    }

    #[tokio::test]
    async fn rate_limits_are_retried_and_other_errors_are_not() {
        let server = MockServer::start().await;
        let c = client(&server).await;
        Mock::given(method("GET"))
            .and(path("/calendar/v3/calendars/busy"))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({
                "error": { "message": "Rate Limit Exceeded", "errors": [{ "reason": "rateLimitExceeded" }] }
            })))
            .up_to_n_times(2)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/calendar/v3/calendars/busy"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "busy", "summary": "Busy", "timeZone": "Europe/Amsterdam"
            })))
            .mount(&server)
            .await;
        let meta = c.calendar("busy").await.unwrap();
        assert_eq!(meta.time_zone.as_deref(), Some("Europe/Amsterdam"));

        Mock::given(method("GET"))
            .and(path("/calendar/v3/calendars/secret"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({
                "error": { "message": "Not Found", "errors": [{ "reason": "notFound" }] }
            })))
            .expect(1)
            .mount(&server)
            .await;
        let err = c.calendar("secret").await.unwrap_err();
        assert!(!err.is_transient());
        assert_eq!(err.status(), Some(404));
    }
}
