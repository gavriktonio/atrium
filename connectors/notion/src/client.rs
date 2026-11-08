//! A thin, typed Notion REST client for API version 2025-09-03.
//!
//! One [`NotionClient`] per integration token (account). Each client paces
//! its own requests (about 3 req/s, Notion's average limit per integration),
//! honours `Retry-After` on 429/529 and retries transient 5xx errors on
//! requests that are safe to repeat.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tokio::time::{Instant, sleep_until};

use crate::api::{
    ApiErrorBody, Block, DataSource, Database, ListResponse, Page, SearchResult, User,
};

pub const NOTION_VERSION: &str = "2025-09-03";
pub const DEFAULT_BASE_URL: &str = "https://api.notion.com";
pub const CONNECTOR_ID: &str = "notion";

/// Errors from the Notion API, before they are mapped to [`lifehub_core::Error`].
#[derive(Debug, thiserror::Error)]
pub enum NotionError {
    #[error("notion {status} {code}: {message}")]
    Api {
        status: u16,
        code: String,
        message: String,
    },
    #[error("notion rate limited, retry after {retry_after}s")]
    RateLimited { retry_after: u64 },
    #[error("notion transport: {0}")]
    Transport(String),
    #[error("notion response: {0}")]
    Decode(String),
}

impl NotionError {
    pub fn code(&self) -> Option<&str> {
        match self {
            NotionError::Api { code, .. } => Some(code),
            _ => None,
        }
    }
}

impl From<NotionError> for lifehub_core::Error {
    fn from(e: NotionError) -> Self {
        use lifehub_core::Error;
        match e {
            NotionError::RateLimited { retry_after } => Error::RateLimited(retry_after),
            NotionError::Transport(m) => Error::Unavailable(format!("notion: {m}")),
            NotionError::Api {
                status,
                code,
                message,
            } => match (status, code.as_str()) {
                (404, _) | (_, "object_not_found") => Error::NotFound(message),
                (429, _) => Error::RateLimited(1),
                (500..=599, _) => Error::Unavailable(format!("notion {code}: {message}")),
                _ => Error::connector(CONNECTOR_ID, format!("{code}: {message}")),
            },
            NotionError::Decode(m) => Error::connector(CONNECTOR_ID, m),
        }
    }
}

type NResult<T> = std::result::Result<T, NotionError>;

/// Spaces requests at least `min_interval` apart and lets a `Retry-After`
/// pause every request on the same token.
#[derive(Debug)]
pub struct RateLimiter {
    min_interval: Duration,
    next: Mutex<Instant>,
}

impl RateLimiter {
    pub fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            next: Mutex::new(Instant::now()),
        }
    }

    /// Waits for this caller's slot.
    pub async fn acquire(&self) {
        let at = {
            let mut next = self.next.lock().expect("rate limiter poisoned");
            let at = (*next).max(Instant::now());
            *next = at + self.min_interval;
            at
        };
        sleep_until(at).await;
    }

    /// No request is sent before `until`.
    pub fn pause_until(&self, until: Instant) {
        let mut next = self.next.lock().expect("rate limiter poisoned");
        *next = (*next).max(until);
    }
}

/// Settings for a [`NotionClient`]; the defaults suit the real API.
#[derive(Debug, Clone)]
pub struct ClientOptions {
    pub base_url: String,
    /// 334 ms ≈ 3 requests per second.
    pub min_interval: Duration,
    /// Retries after 429/529 and, for repeatable requests, 5xx/transport errors.
    pub max_retries: u32,
    pub timeout: Duration,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_owned(),
            min_interval: Duration::from_millis(334),
            max_retries: 4,
            timeout: Duration::from_secs(30),
        }
    }
}

/// Whether a failed request may be sent again without side effects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Repeat {
    Safe,
    /// Creating a page: only a rejected request (429/529) is retried.
    OnlyIfRejected,
}

#[derive(Clone)]
pub struct NotionClient {
    inner: Arc<Inner>,
}

struct Inner {
    http: reqwest::Client,
    token: String,
    options: ClientOptions,
    limiter: RateLimiter,
}

impl std::fmt::Debug for NotionClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the token.
        f.debug_struct("NotionClient")
            .field("base_url", &self.inner.options.base_url)
            .finish_non_exhaustive()
    }
}

/// Body of `POST /v1/data_sources/{id}/query`.
#[derive(Debug, Clone, Default)]
pub struct Query {
    pub filter: Option<Value>,
    pub sorts: Vec<Value>,
    pub page_size: Option<u32>,
}

impl Query {
    fn body(&self, cursor: Option<&str>) -> Value {
        let mut body = Map::new();
        if let Some(f) = &self.filter {
            body.insert("filter".into(), f.clone());
        }
        if !self.sorts.is_empty() {
            body.insert("sorts".into(), Value::Array(self.sorts.clone()));
        }
        if let Some(n) = self.page_size {
            body.insert("page_size".into(), n.into());
        }
        if let Some(c) = cursor {
            body.insert("start_cursor".into(), c.into());
        }
        Value::Object(body)
    }
}

impl NotionClient {
    pub fn new(token: impl Into<String>) -> Self {
        Self::with_options(token, ClientOptions::default())
    }

    pub fn with_options(token: impl Into<String>, options: ClientOptions) -> Self {
        let http = reqwest::Client::builder()
            .timeout(options.timeout)
            .user_agent(concat!("lifehub-notion/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("reqwest client");
        Self {
            inner: Arc::new(Inner {
                http,
                token: token.into(),
                limiter: RateLimiter::new(options.min_interval),
                options,
            }),
        }
    }

    async fn send<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
        repeat: Repeat,
    ) -> NResult<T> {
        let url = format!(
            "{}{}",
            self.inner.options.base_url.trim_end_matches('/'),
            path
        );
        let mut attempt = 0;
        loop {
            self.inner.limiter.acquire().await;
            let mut req = self
                .inner
                .http
                .request(method.clone(), &url)
                .bearer_auth(&self.inner.token)
                .header("Notion-Version", NOTION_VERSION);
            if !query.is_empty() {
                req = req.query(query);
            }
            if let Some(b) = body {
                req = req.json(b);
            }
            let can_retry = attempt < self.inner.options.max_retries;
            attempt += 1;
            let resp = match req.send().await {
                Ok(r) => r,
                Err(e) if can_retry && repeat == Repeat::Safe && !e.is_builder() => {
                    tracing::warn!(%path, "notion transport error, retrying: {e}");
                    self.backoff(attempt, None);
                    continue;
                }
                Err(e) => return Err(NotionError::Transport(e.to_string())),
            };
            let status = resp.status();
            if status.is_success() {
                let bytes = resp
                    .bytes()
                    .await
                    .map_err(|e| NotionError::Transport(e.to_string()))?;
                return serde_json::from_slice(&bytes)
                    .map_err(|e| NotionError::Decode(format!("{path}: {e}")));
            }
            let retry_after = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok());
            let rejected = status == StatusCode::TOO_MANY_REQUESTS || status.as_u16() == 529;
            let transient = matches!(status.as_u16(), 500 | 502 | 503 | 504);
            if can_retry && (rejected || (transient && repeat == Repeat::Safe)) {
                tracing::warn!(%path, %status, ?retry_after, "notion asked us to back off");
                self.backoff(attempt, retry_after);
                continue;
            }
            if rejected {
                return Err(NotionError::RateLimited {
                    retry_after: retry_after.unwrap_or(1),
                });
            }
            let text = resp.text().await.unwrap_or_default();
            let parsed: Option<ApiErrorBody> = serde_json::from_str(&text).ok();
            return Err(match parsed {
                Some(b) => NotionError::Api {
                    status: status.as_u16(),
                    code: b.code,
                    message: b.message,
                },
                None => NotionError::Api {
                    status: status.as_u16(),
                    code: String::new(),
                    message: text.chars().take(200).collect(),
                },
            });
        }
    }

    /// Pauses the whole token: `Retry-After` seconds, or exponential backoff.
    fn backoff(&self, attempt: u32, retry_after: Option<u64>) {
        let wait = match retry_after {
            Some(s) => Duration::from_secs(s),
            None => Duration::from_millis(500 * 2u64.pow(attempt.min(6))),
        };
        self.inner.limiter.pause_until(Instant::now() + wait);
    }

    pub async fn retrieve_database(&self, id: &str) -> NResult<Database> {
        self.send(
            Method::GET,
            &format!("/v1/databases/{id}"),
            &[],
            None,
            Repeat::Safe,
        )
        .await
    }

    pub async fn retrieve_data_source(&self, id: &str) -> NResult<DataSource> {
        self.send(
            Method::GET,
            &format!("/v1/data_sources/{id}"),
            &[],
            None,
            Repeat::Safe,
        )
        .await
    }

    pub async fn retrieve_block(&self, id: &str) -> NResult<Block> {
        self.send(
            Method::GET,
            &format!("/v1/blocks/{id}"),
            &[],
            None,
            Repeat::Safe,
        )
        .await
    }

    pub async fn retrieve_page(&self, id: &str) -> NResult<Page> {
        self.send(
            Method::GET,
            &format!("/v1/pages/{id}"),
            &[],
            None,
            Repeat::Safe,
        )
        .await
    }

    /// One page of query results. Non-page results (wiki data sources) are skipped.
    pub async fn query_data_source(
        &self,
        id: &str,
        query: &Query,
        cursor: Option<&str>,
    ) -> NResult<ListResponse<Page>> {
        let body = query.body(cursor);
        let raw: ListResponse<Value> = self
            .send(
                Method::POST,
                &format!("/v1/data_sources/{id}/query"),
                &[],
                Some(&body),
                Repeat::Safe,
            )
            .await?;
        Ok(ListResponse {
            results: raw
                .results
                .into_iter()
                .filter_map(|v| match SearchResult::parse(v) {
                    Some(SearchResult::Page(p)) => Some(*p),
                    _ => None,
                })
                .collect(),
            next_cursor: raw.next_cursor,
            has_more: raw.has_more,
        })
    }

    /// All pages matching `query`, following `next_cursor`.
    pub async fn query_data_source_all(&self, id: &str, query: &Query) -> NResult<Vec<Page>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = self.query_data_source(id, query, cursor.as_deref()).await?;
            out.extend(page.results);
            match (page.has_more, page.next_cursor) {
                (true, Some(c)) => cursor = Some(c),
                _ => return Ok(out),
            }
        }
    }

    /// `POST /v1/search`. `object` is `page` or `data_source`; `None` searches both.
    pub async fn search_all(
        &self,
        text: Option<&str>,
        object: Option<&str>,
    ) -> NResult<Vec<SearchResult>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut body = json!({
                "page_size": 100,
                "sort": { "timestamp": "last_edited_time", "direction": "descending" },
            });
            if let Some(t) = text {
                body["query"] = t.into();
            }
            if let Some(o) = object {
                body["filter"] = json!({ "property": "object", "value": o });
            }
            if let Some(c) = &cursor {
                body["start_cursor"] = c.as_str().into();
            }
            let page: ListResponse<Value> = self
                .send(Method::POST, "/v1/search", &[], Some(&body), Repeat::Safe)
                .await?;
            out.extend(page.results.into_iter().filter_map(SearchResult::parse));
            match (page.has_more, page.next_cursor) {
                (true, Some(c)) => cursor = Some(c),
                _ => return Ok(out),
            }
        }
    }

    /// All direct children of a block or page.
    pub async fn block_children_all(&self, id: &str) -> NResult<Vec<Block>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut query = vec![("page_size", "100".to_owned())];
            if let Some(c) = &cursor {
                query.push(("start_cursor", c.clone()));
            }
            let page: ListResponse<Block> = self
                .send(
                    Method::GET,
                    &format!("/v1/blocks/{id}/children"),
                    &query,
                    None,
                    Repeat::Safe,
                )
                .await?;
            out.extend(page.results);
            match (page.has_more, page.next_cursor) {
                (true, Some(c)) => cursor = Some(c),
                _ => return Ok(out),
            }
        }
    }

    /// `GET /v1/users`, all pages. Needs the "read user information" capability.
    pub async fn list_users(&self) -> NResult<Vec<User>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut query = vec![("page_size", "100".to_owned())];
            if let Some(c) = &cursor {
                query.push(("start_cursor", c.clone()));
            }
            let page: ListResponse<User> = self
                .send(Method::GET, "/v1/users", &query, None, Repeat::Safe)
                .await?;
            out.extend(page.results);
            match (page.has_more, page.next_cursor) {
                (true, Some(c)) => cursor = Some(c),
                _ => return Ok(out),
            }
        }
    }

    /// `POST /v1/pages`. Not retried on 5xx, since that could duplicate the page.
    pub async fn create_page(&self, body: &Value) -> NResult<Page> {
        self.send(
            Method::POST,
            "/v1/pages",
            &[],
            Some(body),
            Repeat::OnlyIfRejected,
        )
        .await
    }

    /// `PATCH /v1/pages/{id}`. Setting the same properties twice is harmless.
    pub async fn update_page(&self, id: &str, body: &Value) -> NResult<Page> {
        self.send(
            Method::PATCH,
            &format!("/v1/pages/{id}"),
            &[],
            Some(body),
            Repeat::Safe,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn client(server: &MockServer) -> NotionClient {
        NotionClient::with_options(
            "secret-test-token",
            ClientOptions {
                base_url: server.uri(),
                min_interval: Duration::from_millis(1),
                max_retries: 2,
                timeout: Duration::from_secs(5),
            },
        )
    }

    fn page_json(id: &str) -> Value {
        let mut p: Value =
            serde_json::from_str(include_str!("../tests/fixtures/page_task.json")).unwrap();
        p["id"] = id.into();
        p
    }

    #[tokio::test]
    async fn sends_auth_and_version_headers() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/data_sources/ds1"))
            .and(header("authorization", "Bearer secret-test-token"))
            .and(header("notion-version", NOTION_VERSION))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(include_str!("../tests/fixtures/data_source_tasks.json")),
            )
            .expect(1)
            .mount(&server)
            .await;
        let ds = client(&server).retrieve_data_source("ds1").await.unwrap();
        assert_eq!(ds.name(), "Tasks");
    }

    #[tokio::test]
    async fn retries_after_429_with_retry_after() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/pages/p1"))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("Retry-After", "1")
                    .set_body_json(json!({"object":"error","status":429,"code":"rate_limited","message":"slow down"})),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/pages/p1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(page_json("p1")))
            .mount(&server)
            .await;
        let started = std::time::Instant::now();
        let page = client(&server).retrieve_page("p1").await.unwrap();
        assert_eq!(page.id, "p1");
        assert!(started.elapsed() >= Duration::from_millis(950));
    }

    #[tokio::test]
    async fn gives_up_on_persistent_429() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "0"))
            .expect(3)
            .mount(&server)
            .await;
        let err = client(&server).retrieve_page("p1").await.unwrap_err();
        assert!(matches!(err, NotionError::RateLimited { retry_after: 0 }));
        assert!(matches!(
            lifehub_core::Error::from(err),
            lifehub_core::Error::RateLimited(0)
        ));
    }

    #[tokio::test]
    async fn maps_api_errors() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/pages/missing"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({
                "object": "error", "status": 404, "code": "object_not_found",
                "message": "Could not find page"
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/pages/bad"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "object": "error", "status": 400, "code": "validation_error", "message": "nope"
            })))
            .mount(&server)
            .await;
        let c = client(&server);
        let err = c.retrieve_page("missing").await.unwrap_err();
        assert_eq!(err.code(), Some("object_not_found"));
        assert!(matches!(
            lifehub_core::Error::from(err),
            lifehub_core::Error::NotFound(_)
        ));
        let err = lifehub_core::Error::from(c.retrieve_page("bad").await.unwrap_err());
        assert!(matches!(err, lifehub_core::Error::Connector { .. }));
        assert!(err.to_string().contains("validation_error"));
    }

    #[tokio::test]
    async fn create_page_is_not_retried_on_5xx() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/pages"))
            .respond_with(ResponseTemplate::new(502))
            .expect(1)
            .mount(&server)
            .await;
        let err = client(&server).create_page(&json!({})).await.unwrap_err();
        assert!(matches!(
            lifehub_core::Error::from(err),
            lifehub_core::Error::Unavailable(_)
        ));
    }

    #[tokio::test]
    async fn retries_transient_5xx_on_reads() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/pages/p1"))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/pages/p1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(page_json("p1")))
            .mount(&server)
            .await;
        assert_eq!(client(&server).retrieve_page("p1").await.unwrap().id, "p1");
    }

    #[tokio::test]
    async fn query_follows_cursors_and_skips_non_pages() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/data_sources/ds1/query"))
            .and(body_partial_json(json!({ "start_cursor": "c2" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "list", "type": "page_or_data_source", "page_or_data_source": {},
                "results": [page_json("p3")], "next_cursor": null, "has_more": false
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/data_sources/ds1/query"))
            .and(body_partial_json(json!({ "page_size": 2 })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "list", "type": "page_or_data_source", "page_or_data_source": {},
                "results": [page_json("p1"), {"object": "data_source", "id": "wiki"}, page_json("p2")],
                "next_cursor": "c2", "has_more": true
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let q = Query {
            page_size: Some(2),
            ..Query::default()
        };
        let pages = client(&server)
            .query_data_source_all("ds1", &q)
            .await
            .unwrap();
        let ids: Vec<_> = pages.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["p1", "p2", "p3"]);
    }

    #[test]
    fn debug_hides_token() {
        let c = NotionClient::new("secret-test-token");
        assert!(!format!("{c:?}").contains("secret"));
    }

    #[tokio::test(start_paused = true)]
    async fn limiter_spaces_requests() {
        let l = RateLimiter::new(Duration::from_millis(334));
        let start = Instant::now();
        for _ in 0..4 {
            l.acquire().await;
        }
        assert!(start.elapsed() >= Duration::from_millis(1002));
        l.pause_until(Instant::now() + Duration::from_secs(5));
        let before = Instant::now();
        l.acquire().await;
        assert!(before.elapsed() >= Duration::from_secs(5));
    }
}
