//! A thin, typed Notion REST client for API version 2025-09-03.
//!
//! One [`NotionClient`] per integration token (account). Each client paces
//! its own requests (about 3 req/s, Notion's average limit per integration),
//! honours `Retry-After` on 429/529 and retries transient 5xx errors on
//! requests that are safe to repeat.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tokio::time::{Instant, sleep_until};

use crate::api::{
    ApiErrorBody, Block, DataSource, Database, ListResponse, Page, SearchResult, User,
};

pub const NOTION_VERSION: &str = "2025-09-03";
/// The version [`NotionClient::retrieve_page_markdown`] is sent with: the
/// Markdown endpoint exists only from 2026-03-11 on (ADR 0040).
pub const MARKDOWN_VERSION: &str = "2026-03-11";

/// `GET /v1/pages/{id}/markdown`.
#[derive(Debug, Clone, Deserialize)]
pub struct PageMarkdown {
    #[serde(default)]
    pub markdown: String,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub unknown_block_ids: Vec<String>,
}
pub const DEFAULT_BASE_URL: &str = "https://api.notion.com";
pub const CONNECTOR_ID: &str = "notion";

/// Errors from the Notion API, before they are mapped to [`atrium_core::Error`].
#[derive(Debug, thiserror::Error)]
pub enum NotionError {
    #[error("notion {status} {code}: {message}")]
    Api {
        status: u16,
        code: String,
        message: String,
        /// `additional_data.committed_resource_id`: Notion saved the write
        /// (e.g. created this page) but could not build the response.
        committed_resource_id: Option<String>,
    },
    #[error("notion rate limited, retry after {retry_after}s")]
    RateLimited { retry_after: u64 },
    /// The client is read-only and the request would write; nothing was sent.
    #[error("notion account is read-only: refused {method} {path}")]
    ReadOnly { method: String, path: String },
    /// No usable response. `maybe_sent` is false only when the request
    /// certainly never reached Notion (connection refused, bad request).
    #[error("notion transport: {message}")]
    Transport { message: String, maybe_sent: bool },
    #[error("notion response: {message}")]
    /// A 2xx response whose body could not be read as the expected type.
    /// For a write this means Notion applied it; `resource_id` is the
    /// top-level `id` of the body when one could still be found.
    Decode {
        message: String,
        resource_id: Option<String>,
    },
}

impl NotionError {
    pub fn code(&self) -> Option<&str> {
        match self {
            NotionError::Api { code, .. } => Some(code),
            _ => None,
        }
    }

    /// For a write: Notion may have applied it (timeout, a 5xx after the
    /// request was sent, or a 2xx whose body was unusable). Repeating the
    /// write is unsafe.
    pub fn is_ambiguous(&self) -> bool {
        match self {
            NotionError::Transport { maybe_sent, .. } => *maybe_sent,
            NotionError::Api { status, .. } => matches!(status, 500 | 502 | 503 | 504),
            NotionError::Decode { .. } => true,
            NotionError::RateLimited { .. } | NotionError::ReadOnly { .. } => false,
        }
    }

    /// The id of an object Notion reports as saved despite the error:
    /// `committed_resource_id`, or the `id` of an unparseable 2xx body.
    pub fn committed_id(&self) -> Option<&str> {
        match self {
            NotionError::Api {
                committed_resource_id,
                ..
            } => committed_resource_id.as_deref(),
            NotionError::Decode { resource_id, .. } => resource_id.as_deref(),
            _ => None,
        }
    }
}

impl From<NotionError> for atrium_core::Error {
    fn from(e: NotionError) -> Self {
        use atrium_core::Error;
        match e {
            NotionError::RateLimited { retry_after } => Error::RateLimited(retry_after),
            e @ NotionError::ReadOnly { .. } => Error::Config(e.to_string()),
            NotionError::Transport { message, .. } => {
                Error::Unavailable(format!("notion: {message}"))
            }
            NotionError::Api {
                status,
                code,
                message,
                ..
            } => match (status, code.as_str()) {
                (404, _) | (_, "object_not_found") => Error::NotFound(message),
                (429, _) => Error::RateLimited(1),
                (500..=599, _) => Error::Unavailable(format!("notion {code}: {message}")),
                _ => Error::connector(CONNECTOR_ID, format!("{code}: {message}")),
            },
            NotionError::Decode { message, .. } => Error::connector(CONNECTOR_ID, message),
        }
    }
}

type NResult<T> = std::result::Result<T, NotionError>;

/// Spaces requests at least `min_interval` apart and lets a `Retry-After`
/// pause every request on the same token, including requests that already
/// hold a slot: the cooldown is checked again at dispatch time.
#[derive(Debug)]
pub struct RateLimiter {
    min_interval: Duration,
    state: Mutex<LimiterState>,
}

#[derive(Debug)]
struct LimiterState {
    /// Earliest time for the next reserved slot.
    next: Instant,
    /// No request is dispatched before this.
    paused_until: Instant,
}

impl RateLimiter {
    pub fn new(min_interval: Duration) -> Self {
        let now = Instant::now();
        Self {
            min_interval,
            state: Mutex::new(LimiterState {
                next: now,
                paused_until: now,
            }),
        }
    }

    /// Waits for this caller's slot, then for any cooldown that started
    /// while it was waiting.
    pub async fn acquire(&self) {
        loop {
            let at = {
                let mut st = self.state.lock().expect("rate limiter poisoned");
                let at = st.next.max(st.paused_until).max(Instant::now());
                st.next = at + self.min_interval;
                at
            };
            sleep_until(at).await;
            let paused_until = self
                .state
                .lock()
                .expect("rate limiter poisoned")
                .paused_until;
            if Instant::now() >= paused_until {
                return;
            }
            // A Retry-After arrived while we slept: take a slot after it.
        }
    }

    /// No request is dispatched before `until`.
    pub fn pause_until(&self, until: Instant) {
        let mut st = self.state.lock().expect("rate limiter poisoned");
        st.paused_until = st.paused_until.max(until);
        st.next = st.next.max(until);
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
    /// Refuse every request that could write (anything but GET, a data
    /// source query or a search) before it is sent.
    pub read_only: bool,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_owned(),
            min_interval: Duration::from_millis(334),
            max_retries: 4,
            timeout: Duration::from_secs(30),
            read_only: false,
        }
    }
}

/// A path built from ids must not be able to change the route: no dot
/// segments, empty segments, query or fragment markers or whitespace.
/// Percent-escapes are allowed, since Notion property ids arrive encoded
/// (e.g. `pj%3A1`, `f%5C%5C%3Ap`) and must be passed unchanged, except
/// escapes for `.`, `/`, `?`, `#`, `%` and control characters, which could
/// re-route the request once decoded.
fn is_plain_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/v1/") else {
        return false;
    };
    rest.split('/').all(|segment| {
        let bytes = segment.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'%' => match segment
                    .get(i + 1..i + 3)
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
                {
                    Some(b)
                        if (0x20..0x7f).contains(&b)
                            && !matches!(b, b'.' | b'/' | b'?' | b'#' | b'%') =>
                    {
                        i += 3
                    }
                    _ => return false,
                },
                c if c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_') => i += 1,
                _ => return false,
            }
        }
        !segment.is_empty()
    })
}

/// Requests a read-only client may send: GETs, data source queries and
/// searches (POSTs that only read). Matched against the exact routes.
fn is_read_request(method: &Method, path: &str) -> bool {
    if !is_plain_path(path) {
        return false;
    }
    if *method == Method::GET {
        return true;
    }
    if *method != Method::POST {
        return false;
    }
    if path == "/v1/search" {
        return true;
    }
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    matches!(segments.as_slice(), ["v1", "data_sources", id, "query"]
        if id.len() >= 32 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))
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
    /// Property ids to return (`filter_properties`); empty returns all.
    /// Rollups and relations can make rows large, so a reader of many rows
    /// should name what it needs.
    pub filter_properties: Vec<String>,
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

    /// The same client, refusing every write (see [`ClientOptions::read_only`]).
    pub fn into_read_only(self) -> Self {
        let options = ClientOptions {
            read_only: true,
            ..self.inner.options.clone()
        };
        Self::with_options(self.inner.token.clone(), options)
    }

    pub fn is_read_only(&self) -> bool {
        self.inner.options.read_only
    }

    pub fn with_options(token: impl Into<String>, options: ClientOptions) -> Self {
        let http = reqwest::Client::builder()
            .timeout(options.timeout)
            .user_agent(concat!("atrium-notion/", env!("CARGO_PKG_VERSION")))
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
        self.send_as(NOTION_VERSION, method, path, query, body, repeat)
            .await
    }

    /// [`Self::send`] under another `Notion-Version`, for the one endpoint
    /// that needs a newer version than the rest of the client
    /// ([`Self::retrieve_page_markdown`]).
    async fn send_as<T: DeserializeOwned>(
        &self,
        version: &str,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
        repeat: Repeat,
    ) -> NResult<T> {
        // Ids are interpolated into paths; refuse anything that could
        // re-route the request (e.g. `../`), for every client.
        if !is_plain_path(path) {
            return Err(NotionError::Transport {
                message: format!("refusing unsafe request path {path:?}"),
                maybe_sent: false,
            });
        }
        if self.inner.options.read_only && !is_read_request(&method, path) {
            return Err(NotionError::ReadOnly {
                method: method.to_string(),
                path: path.to_owned(),
            });
        }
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
                .header("Notion-Version", version);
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
                Err(e) => {
                    return Err(NotionError::Transport {
                        maybe_sent: !(e.is_connect() || e.is_builder()),
                        message: e.to_string(),
                    });
                }
            };
            let status = resp.status();
            if status.is_success() {
                let bytes = resp.bytes().await.map_err(|e| NotionError::Transport {
                    message: e.to_string(),
                    maybe_sent: true,
                })?;
                return serde_json::from_slice(&bytes).map_err(|e| NotionError::Decode {
                    message: format!("{path}: {e}"),
                    resource_id: serde_json::from_slice::<Value>(&bytes)
                        .ok()
                        .and_then(|v| v.get("id").and_then(Value::as_str).map(str::to_owned)),
                });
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
                // Out of retries: still make every other request on this token wait.
                let retry_after = retry_after.unwrap_or(1);
                self.inner
                    .limiter
                    .pause_until(Instant::now() + Duration::from_secs(retry_after));
                return Err(NotionError::RateLimited { retry_after });
            }
            let text = resp.text().await.unwrap_or_default();
            let parsed: Option<ApiErrorBody> = serde_json::from_str(&text).ok();
            return Err(match parsed {
                Some(b) => NotionError::Api {
                    status: status.as_u16(),
                    committed_resource_id: b
                        .additional_data
                        .as_ref()
                        .and_then(|d| d.get("committed_resource_id"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    code: b.code,
                    message: b.message,
                },
                None => NotionError::Api {
                    status: status.as_u16(),
                    code: String::new(),
                    message: text.chars().take(200).collect(),
                    committed_resource_id: None,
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

    /// A page's content as Markdown in one request (`GET
    /// /v1/pages/{id}/markdown`, Notion-Version [`MARKDOWN_VERSION`],
    /// `markdown_version=v2`). Child pages and databases appear as
    /// `<page url="…">` / `<database url="…">` tags; see
    /// [`crate::content::render_markdown_endpoint`].
    pub async fn retrieve_page_markdown(&self, id: &str) -> NResult<PageMarkdown> {
        self.send_as(
            MARKDOWN_VERSION,
            Method::GET,
            &format!("/v1/pages/{id}/markdown"),
            &[("markdown_version", "v2".to_owned())],
            None,
            Repeat::Safe,
        )
        .await
    }

    /// One page of `POST /v1/search` results, most recently edited first.
    pub async fn search_page(
        &self,
        object: Option<&str>,
        cursor: Option<&str>,
        page_size: u32,
    ) -> NResult<ListResponse<SearchResult>> {
        let mut body = json!({
            "page_size": page_size.clamp(1, 100),
            "sort": { "timestamp": "last_edited_time", "direction": "descending" },
        });
        if let Some(o) = object {
            body["filter"] = json!({ "property": "object", "value": o });
        }
        if let Some(c) = cursor {
            body["start_cursor"] = c.into();
        }
        let page: ListResponse<Value> = self
            .send(Method::POST, "/v1/search", &[], Some(&body), Repeat::Safe)
            .await?;
        Ok(ListResponse {
            results: page
                .results
                .into_iter()
                .filter_map(SearchResult::parse)
                .collect(),
            next_cursor: page.next_cursor,
            has_more: page.has_more,
        })
    }

    /// One page of query results. Non-page results (wiki data sources) are skipped.
    pub async fn query_data_source(
        &self,
        id: &str,
        query: &Query,
        cursor: Option<&str>,
    ) -> NResult<ListResponse<Page>> {
        let body = query.body(cursor);
        let params: Vec<(&str, String)> = query
            .filter_properties
            .iter()
            .map(|p| ("filter_properties", p.clone()))
            .collect();
        let raw: ListResponse<Value> = self
            .send(
                Method::POST,
                &format!("/v1/data_sources/{id}/query"),
                &params,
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
        self.block_children_up_to(id, usize::MAX).await
    }

    /// The first `max` direct children of a block or page; stops paging
    /// once it has them.
    pub async fn block_children_up_to(&self, id: &str, max: usize) -> NResult<Vec<Block>> {
        let mut out = Vec::new();
        if max == 0 {
            return Ok(out);
        }
        let mut cursor: Option<String> = None;
        loop {
            let size = (max - out.len()).min(100);
            let mut query = vec![("page_size", size.to_string())];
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
            if out.len() >= max {
                out.truncate(max);
                return Ok(out);
            }
            match (page.has_more, page.next_cursor) {
                (true, Some(c)) => cursor = Some(c),
                _ => return Ok(out),
            }
        }
    }

    /// All items of one page property (`GET /v1/pages/{id}/properties/{prop}`),
    /// for relation/people values the page object truncates at 25.
    /// `property_id` is passed as returned by the API (already URL-encoded).
    pub async fn property_items_all(
        &self,
        page_id: &str,
        property_id: &str,
    ) -> NResult<Vec<Value>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut query = vec![("page_size", "100".to_owned())];
            if let Some(c) = &cursor {
                query.push(("start_cursor", c.clone()));
            }
            let page: ListResponse<Value> = self
                .send(
                    Method::GET,
                    &format!("/v1/pages/{page_id}/properties/{property_id}"),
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

    /// `POST /v1/pages/{id}/move`: puts the page under another parent
    /// (`{"parent": {"type": "page_id", "page_id": ...}}`). Moving twice to
    /// the same parent is harmless.
    pub async fn move_page(&self, id: &str, body: &Value) -> NResult<Page> {
        self.send(
            Method::POST,
            &format!("/v1/pages/{id}/move"),
            &[],
            Some(body),
            Repeat::Safe,
        )
        .await
    }

    /// `PATCH /v1/blocks/{id}/children`: adds `children` (at most 100) after
    /// block `after`, or at the end. Returns the new top-level blocks. Not
    /// retried on 5xx, since that could add them twice.
    pub async fn append_children(
        &self,
        id: &str,
        children: &[Value],
        after: Option<&str>,
    ) -> NResult<Vec<Block>> {
        let mut body = serde_json::json!({ "children": children });
        if let Some(a) = after {
            body["after"] = Value::String(a.to_owned());
        }
        let page: ListResponse<Block> = self
            .send(
                Method::PATCH,
                &format!("/v1/blocks/{id}/children"),
                &[],
                Some(&body),
                Repeat::OnlyIfRejected,
            )
            .await?;
        Ok(page.results)
    }

    /// `PATCH /v1/blocks/{id}`: changes a block's content.
    pub async fn update_block(&self, id: &str, body: &Value) -> NResult<Block> {
        self.send(
            Method::PATCH,
            &format!("/v1/blocks/{id}"),
            &[],
            Some(body),
            Repeat::Safe,
        )
        .await
    }

    /// `DELETE /v1/blocks/{id}`: moves a block to the trash.
    pub async fn delete_block(&self, id: &str) -> NResult<Block> {
        self.send(
            Method::DELETE,
            &format!("/v1/blocks/{id}"),
            &[],
            None,
            Repeat::Safe,
        )
        .await
    }
}

#[cfg(test)]
mod read_only_tests {
    use super::*;

    #[test]
    fn only_exact_read_routes_pass() {
        let ds = "/v1/data_sources/1f2e3d4c5b6a79881f2e3d4c5b6a7988/query";
        assert!(is_read_request(&Method::POST, ds));
        assert!(is_read_request(&Method::POST, "/v1/search"));
        assert!(is_read_request(&Method::GET, "/v1/pages/abc"));
        for bad in [
            "/v1/data_sources/../file_uploads?ignored=/query",
            "/v1/data_sources/x/query",
            "/v1/data_sources/1f2e3d4c5b6a79881f2e3d4c5b6a7988/../../pages/query",
            "/v1/data_sources/%2e%2e/query",
            "/v1/data_sources/%2E%2E%2Ffile_uploads%3F/query",
            "/v1/pages",
        ] {
            assert!(!is_read_request(&Method::POST, bad), "{bad}");
        }
        assert!(!is_read_request(&Method::PATCH, "/v1/pages/abc"));
        assert!(!is_read_request(&Method::GET, "/v1/pages/../file_uploads"));
        // Encoded property ids are passed unchanged.
        for ok in ["pj%3A1", "f%5C%5C%3Ap", "%3E%7Cx%5B"] {
            let p = format!("/v1/pages/abc/properties/{ok}");
            assert!(is_read_request(&Method::GET, &p), "{p}");
        }
        for bad in [
            "%2e%2e", "%2F", "a%3Fb", "a%23b", "%252e", "a%0Ab", "a%7F", "a%zz", "a.b", "",
        ] {
            let p = format!("/v1/pages/abc/properties/{bad}");
            assert!(!is_plain_path(&p), "{p}");
        }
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
                read_only: false,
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
    async fn reads_page_markdown_under_its_own_version() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/pages/p1/markdown"))
            .and(header("notion-version", MARKDOWN_VERSION))
            .and(wiremock::matchers::query_param("markdown_version", "v2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "page_markdown", "id": "p1",
                "markdown": "# Invented\n\nText.", "truncated": true,
                "unknown_block_ids": ["b9"]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let md = client(&server).retrieve_page_markdown("p1").await.unwrap();
        assert_eq!(md.markdown, "# Invented\n\nText.");
        assert!(md.truncated);
        assert_eq!(md.unknown_block_ids, ["b9"]);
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
            atrium_core::Error::from(err),
            atrium_core::Error::RateLimited(0)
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
            atrium_core::Error::from(err),
            atrium_core::Error::NotFound(_)
        ));
        let err = atrium_core::Error::from(c.retrieve_page("bad").await.unwrap_err());
        assert!(matches!(err, atrium_core::Error::Connector { .. }));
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
            atrium_core::Error::from(err),
            atrium_core::Error::Unavailable(_)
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

    /// #3: a Retry-After that arrives while callers already hold slots
    /// delays them too, and they stay spaced out afterwards.
    #[tokio::test(start_paused = true)]
    async fn pause_mid_wait_delays_reserved_slots() {
        let l = Arc::new(RateLimiter::new(Duration::from_millis(100)));
        let start = Instant::now();
        l.acquire().await;
        let waiters: Vec<_> = (0..3)
            .map(|_| {
                let l = l.clone();
                tokio::spawn(async move {
                    l.acquire().await;
                    start.elapsed()
                })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(50)).await;
        l.pause_until(start + Duration::from_secs(5));
        let mut done = Vec::new();
        for w in waiters {
            done.push(w.await.unwrap());
        }
        done.sort();
        assert!(done[0] >= Duration::from_secs(5), "{done:?}");
        assert!(done[1] - done[0] >= Duration::from_millis(100), "{done:?}");
        assert!(done[2] - done[1] >= Duration::from_millis(100), "{done:?}");
    }

    /// #3: when retries run out on a 429, its Retry-After still pauses the
    /// next request on the same token.
    #[tokio::test]
    async fn exhausted_429_pauses_the_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/pages/p1"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "1"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/pages/p2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(page_json("p2")))
            .mount(&server)
            .await;
        let c = NotionClient::with_options(
            "t",
            ClientOptions {
                base_url: server.uri(),
                min_interval: Duration::from_millis(1),
                max_retries: 0,
                timeout: Duration::from_secs(5),
                read_only: false,
            },
        );
        let err = c.retrieve_page("p1").await.unwrap_err();
        assert!(matches!(err, NotionError::RateLimited { retry_after: 1 }));
        let started = std::time::Instant::now();
        c.retrieve_page("p2").await.unwrap();
        assert!(started.elapsed() >= Duration::from_millis(950));
    }

    #[test]
    fn ambiguous_write_errors() {
        let api = |status| NotionError::Api {
            status,
            code: String::new(),
            message: String::new(),
            committed_resource_id: None,
        };
        assert!(api(503).is_ambiguous());
        assert!(api(504).is_ambiguous());
        assert!(!api(400).is_ambiguous());
        assert!(
            NotionError::Transport {
                message: "timeout".into(),
                maybe_sent: true
            }
            .is_ambiguous()
        );
        assert!(
            !NotionError::Transport {
                message: "refused".into(),
                maybe_sent: false
            }
            .is_ambiguous()
        );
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
    #[tokio::test]
    async fn query_names_the_properties_it_wants() {
        use wiremock::matchers::query_param;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/data_sources/ds1/query"))
            .and(query_param("filter_properties", "title"))
            .and(query_param("filter_properties", "a%3Cb"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "list", "results": [], "next_cursor": null, "has_more": false
            })))
            .expect(1)
            .mount(&server)
            .await;
        let q = Query {
            filter_properties: vec!["title".into(), "a%3Cb".into()],
            ..Query::default()
        };
        let got = client(&server)
            .query_data_source("ds1", &q, None)
            .await
            .unwrap();
        assert!(got.results.is_empty());
    }

    #[tokio::test]
    async fn block_children_up_to_stops_paging_at_the_cap() {
        use wiremock::matchers::query_param;
        let server = MockServer::start().await;
        let blocks = |from: usize, n: usize| -> Vec<Value> {
            (from..from + n)
                .map(|i| json!({ "object": "block", "id": format!("b{i}"), "type": "paragraph", "paragraph": {} }))
                .collect()
        };
        Mock::given(method("GET"))
            .and(path("/v1/blocks/p1/children"))
            .and(query_param("page_size", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "list", "results": blocks(0, 100), "next_cursor": "c2", "has_more": true
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/blocks/p1/children"))
            .and(query_param("page_size", "30"))
            .and(query_param("start_cursor", "c2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "list", "results": blocks(100, 30), "next_cursor": "c3", "has_more": true
            })))
            .expect(1)
            .mount(&server)
            .await;
        let got = client(&server)
            .block_children_up_to("p1", 130)
            .await
            .unwrap();
        assert_eq!(got.len(), 130);
        assert_eq!(got[129].id, "b129");
        assert!(
            client(&server)
                .block_children_up_to("p1", 0)
                .await
                .unwrap()
                .is_empty()
        );
    }
}
