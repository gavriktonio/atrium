//! HTTP API under `/v1` (contracts in [`lifehub_core::api`]): the capture
//! flow's form options, captures → suggestions, accept/dismiss, and the
//! rendered model input for debugging captures.
//!
//! Every route needs the bearer token named by `hub.api_token_env`. Accepted
//! suggestions are written through the outbox, so they are retried and
//! audited like every other external write.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::extract::{Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use chrono_tz::Tz;
use lifehub_ai::jobs::guess_task_properties::{body_with_capture, prepare};
use lifehub_ai::jobs::{GuessInput, guess_task_properties};
use lifehub_core::api::{
    AcceptRequest, AcceptResponse, ApiError, CaptureRequest, CaptureResponse, FormOptions,
    LlmInput, LlmInputRequest, WriteStatus,
};
use lifehub_core::capture::CapturePayload;
use lifehub_core::model::TaskDraft;
use lifehub_core::suggestion::{Action, Origin, Suggestion, SuggestionStatus};
use lifehub_store::outbox::Status;
use serde::Deserialize;
use uuid::Uuid;

use crate::notion::{self, Sent, Write};
use crate::registry::Registry;
use crate::suggestions::{self, GuessMeta};

/// Longest accepted selection and context, in characters. The edge app
/// trims well below this; anything bigger is a bug or abuse.
const MAX_SELECTION: usize = 20_000;
const MAX_CONTEXT: usize = 10_000;
const MAX_TITLE: usize = 2_000;
const MAX_NOTES: usize = 20_000;

pub struct Api {
    pub hub: Arc<notion::Hub>,
    pub suggestions: suggestions::Store,
    pub registry: Arc<RwLock<Registry>>,
    pub ai: Option<Arc<lifehub_ai::Router>>,
    /// Search over the knowledge base (Notion project pages, ...).
    #[expect(
        dead_code,
        reason = "read by the search routes and MCP tool, not wired yet"
    )]
    pub knowledge: Option<Arc<crate::knowledge::Knowledge>>,
    pub token: String,
    /// `hub.me` from the config, resolved against the people directory.
    pub me: Option<String>,
    pub timezone: Tz,
    /// How long a capture waits for its guesses before falling back to a
    /// plain suggestion.
    pub guess_timeout: Duration,
    /// How long accept waits for the write before answering "queued".
    pub send_timeout: Duration,
}

pub fn routes(api: Arc<Api>) -> Router {
    Router::new()
        .route("/v1/form-options", get(form_options))
        .route("/v1/captures", post(capture))
        .route("/v1/suggestions", get(list_suggestions))
        .route("/v1/suggestions/{id}", get(get_suggestion))
        .route("/v1/suggestions/{id}/accept", post(accept))
        .route("/v1/suggestions/{id}/dismiss", post(dismiss))
        .route("/v1/debug/llm-input", post(llm_input))
        .route_layer(middleware::from_fn_with_state(api.clone(), auth))
        .with_state(api)
}

pub struct ApiErr(StatusCode, String);

impl ApiErr {
    fn new(status: StatusCode, msg: impl Into<String>) -> Self {
        Self(status, msg.into())
    }
}

impl IntoResponse for ApiErr {
    fn into_response(self) -> Response {
        (self.0, Json(ApiError { error: self.1 })).into_response()
    }
}

impl From<anyhow::Error> for ApiErr {
    fn from(e: anyhow::Error) -> Self {
        tracing::error!(error = %e, "api error");
        Self(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}

type ApiResult<T> = Result<Json<T>, ApiErr>;

/// Compares in time independent of where the inputs differ.
fn same_secret(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn auth(State(api): State<Arc<Api>>, req: Request, next: Next) -> Response {
    let ok = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|t| same_secret(t.trim().as_bytes(), api.token.as_bytes()));
    if ok {
        next.run(req).await
    } else {
        ApiErr::new(StatusCode::UNAUTHORIZED, "missing or wrong bearer token").into_response()
    }
}

impl Api {
    fn registry(&self) -> Registry {
        self.registry.read().expect("registry lock").clone()
    }

    fn row(&self, id: Uuid) -> Result<suggestions::Row, ApiErr> {
        self.suggestions
            .get(id)?
            .ok_or_else(|| ApiErr::new(StatusCode::NOT_FOUND, format!("no suggestion {id}")))
    }

    /// Where the write for an outbox entry stands now.
    fn outbox_status(&self, outbox_id: i64) -> anyhow::Result<AcceptResponse> {
        let entry = self.hub.outbox().get(outbox_id)?;
        Ok(match entry {
            Some(e) if e.status == Status::Done => AcceptResponse {
                status: WriteStatus::Sent,
                url: self.suggestions.sent_url(outbox_id)?,
                error: None,
            },
            Some(e) if e.status == Status::Failed => AcceptResponse {
                status: WriteStatus::Failed,
                url: None,
                error: e.last_error,
            },
            Some(e) => AcceptResponse {
                status: WriteStatus::Queued,
                url: None,
                error: e.last_error,
            },
            None => AcceptResponse {
                status: WriteStatus::Failed,
                url: None,
                error: Some(format!("outbox entry {outbox_id} is missing")),
            },
        })
    }

    /// Flushes the account's queue and reports on `outbox_id`. The flush runs
    /// as its own task, so a slow write carries on after the timeout.
    async fn send_now(&self, account: &str, outbox_id: i64) -> anyhow::Result<AcceptResponse> {
        let hub = self.hub.clone();
        let account = account.to_owned();
        let flush = tokio::spawn(async move { hub.flush(&account).await });
        let Ok(Ok(flush)) = tokio::time::timeout(self.send_timeout, flush).await else {
            return self.outbox_status(outbox_id);
        };
        if let Some(e) = &flush.refused {
            tracing::warn!(error = %e, "flush refused a write");
        }
        let report = flush.reports.into_iter().find(|r| r.outbox_id == outbox_id);
        Ok(match report.map(|r| r.sent) {
            Some(Sent::Done(task)) => AcceptResponse {
                status: WriteStatus::Sent,
                url: task.url,
                error: None,
            },
            Some(Sent::WillRetry(e)) => AcceptResponse {
                status: WriteStatus::Queued,
                url: None,
                error: Some(e),
            },
            Some(Sent::GaveUp(e)) => AcceptResponse {
                status: WriteStatus::Failed,
                url: None,
                error: Some(e),
            },
            None => self.outbox_status(outbox_id)?,
        })
    }
}

async fn form_options(State(api): State<Arc<Api>>) -> ApiResult<FormOptions> {
    let reg = api.registry();
    let me = api.me.as_deref().and_then(|m| reg.resolve_me(m));
    Ok(Json(reg.form_options(me)))
}

fn check_capture(c: &CapturePayload) -> Result<(), ApiErr> {
    let too_long = |s: &Option<String>| s.as_ref().is_some_and(|s| s.chars().count() > MAX_CONTEXT);
    if c.selection.chars().count() > MAX_SELECTION {
        return Err(ApiErr::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("selection is over {MAX_SELECTION} characters"),
        ));
    }
    if too_long(&c.context_before) || too_long(&c.context_after) {
        return Err(ApiErr::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("context is over {MAX_CONTEXT} characters"),
        ));
    }
    Ok(())
}

/// The draft used when there are no guesses: the selection's first line as
/// the title, no notes.
fn plain_draft(c: &CapturePayload) -> TaskDraft {
    let first = c.selection.lines().map(str::trim).find(|l| !l.is_empty());
    TaskDraft {
        title: first.unwrap_or_default().chars().take(200).collect(),
        ..TaskDraft::default()
    }
}

async fn capture(
    State(api): State<Arc<Api>>,
    Json(req): Json<CaptureRequest>,
) -> ApiResult<CaptureResponse> {
    check_capture(&req.capture)?;
    if let Some(row) = api.suggestions.by_client_id(req.client_id)? {
        return Ok(Json(CaptureResponse {
            suggestion: row.suggestion,
            guess_error: row.guess.error,
        }));
    }

    let mut meta = GuessMeta::default();
    let mut draft = None;
    let mut guesses = Vec::new();
    if req.capture.selection.trim().is_empty() {
        meta.error = Some("nothing was selected".into());
    } else if let Some(router) = &api.ai {
        let reg = api.registry();
        let me = api.me.as_deref().and_then(|m| reg.resolve_me(m));
        let input = GuessInput {
            capture: &req.capture,
            projects: &reg.projects,
            people: &reg.people,
            kb: None,
            me: me.as_ref(),
            timezone: api.timezone,
        };
        match tokio::time::timeout(api.guess_timeout, guess_task_properties(router, &input)).await {
            Ok(Ok(out)) => {
                meta.provider = Some(out.provider);
                meta.template = Some(out.template);
                meta.latency_ms = Some(out.latency_ms);
                draft = Some(out.draft);
                guesses = out.guesses;
            }
            Ok(Err(e)) => meta.error = Some(e.to_string()),
            Err(_) => {
                meta.error = Some(format!(
                    "guessing took over {}s",
                    api.guess_timeout.as_secs()
                ));
            }
        }
    } else {
        meta.error = Some("no AI provider is configured".into());
    }
    if let Some(e) = &meta.error {
        tracing::warn!(error = %e, "capture without guesses");
    }

    let mut draft = draft.unwrap_or_else(|| plain_draft(&req.capture));
    if draft.source_link.is_none() {
        draft.source_link = req.capture.link().map(String::from);
    }
    let suggestion = Suggestion {
        id: Uuid::new_v4(),
        action: Action::CreateTask(draft),
        origin: Origin::Capture(req.capture),
        guesses,
        status: SuggestionStatus::Pending,
        created_at: Utc::now(),
    };
    let row = api
        .suggestions
        .insert(&suggestion, Some(req.client_id), &meta)?;
    Ok(Json(CaptureResponse {
        suggestion: row.suggestion,
        guess_error: row.guess.error,
    }))
}

/// The guessing request a capture would get, rendered by the same code as
/// [`capture`]. Calls no model and stores nothing.
async fn llm_input(
    State(api): State<Arc<Api>>,
    Json(req): Json<LlmInputRequest>,
) -> ApiResult<LlmInput> {
    check_capture(&req.capture)?;
    let reg = api.registry();
    let me = api.me.as_deref().and_then(|m| reg.resolve_me(m));
    let input = GuessInput {
        capture: &req.capture,
        projects: &reg.projects,
        people: &reg.people,
        kb: None,
        me: me.as_ref(),
        timezone: api.timezone,
    };
    let r = prepare(&input).await;
    Ok(Json(LlmInput {
        template: r.template,
        system: r.system,
        user: r.user,
        schema: r.schema,
    }))
}

#[derive(Deserialize)]
struct ListQuery {
    status: Option<String>,
    limit: Option<usize>,
}

async fn list_suggestions(
    State(api): State<Arc<Api>>,
    Query(q): Query<ListQuery>,
) -> ApiResult<Vec<Suggestion>> {
    let status = match q.status.as_deref() {
        None => SuggestionStatus::Pending,
        Some(s) => suggestions::parse_status(s)
            .ok_or_else(|| ApiErr::new(StatusCode::BAD_REQUEST, format!("bad status {s:?}")))?,
    };
    let limit = q.limit.unwrap_or(50).min(500);
    Ok(Json(api.suggestions.list(status, limit)?))
}

async fn get_suggestion(
    State(api): State<Arc<Api>>,
    Path(id): Path<Uuid>,
) -> ApiResult<Suggestion> {
    Ok(Json(api.row(id)?.suggestion))
}

/// Checks a submitted draft against the registry, adds the capture below
/// the notes in the body and fills in the source link.
fn prepare_draft(
    reg: &Registry,
    origin: &Origin,
    mut draft: TaskDraft,
) -> Result<TaskDraft, ApiErr> {
    let bad = |msg: String| ApiErr::new(StatusCode::UNPROCESSABLE_ENTITY, msg);
    draft.title = draft.title.trim().to_owned();
    if draft.title.is_empty() {
        return Err(bad("the title is empty".into()));
    }
    if draft.title.chars().count() > MAX_TITLE {
        return Err(bad(format!("the title is over {MAX_TITLE} characters")));
    }
    if draft
        .body
        .as_ref()
        .is_some_and(|b| b.chars().count() > MAX_NOTES)
    {
        return Err(bad(format!("the notes are over {MAX_NOTES} characters")));
    }
    let Some(target) = &draft.target else {
        return Err(bad("choose a task database".into()));
    };
    let Some(target) = reg.target(target) else {
        return Err(bad(format!(
            "{}:{}/{} is not a writable, mapped task database",
            target.connector, target.account, target.container_id
        )));
    };
    if let Some(p) = &draft.project
        && reg.project(p).is_none()
    {
        return Err(bad(format!("unknown project {p:?}")));
    }
    if let Some(p) = draft.assignees.iter().find(|p| reg.person(p).is_none()) {
        return Err(bad(format!("unknown person {p:?}")));
    }
    if let Some(p) = draft.assignees.iter().find(|p| !target.people.contains(p)) {
        let name = reg.person(p).map_or(p.as_str(), |p| p.name.as_str());
        return Err(bad(format!(
            "{name} cannot be assigned tasks in {}",
            target.name
        )));
    }
    if let Origin::Capture(c) = origin {
        if !c.selection.trim().is_empty() {
            draft.body = Some(body_with_capture(draft.body.as_deref(), c));
        }
        if draft.source_link.is_none() {
            draft.source_link = c.link().map(String::from);
        }
    }
    Ok(draft)
}

async fn accept(
    State(api): State<Arc<Api>>,
    Path(id): Path<Uuid>,
    Json(req): Json<AcceptRequest>,
) -> ApiResult<AcceptResponse> {
    let row = api.row(id)?;
    match row.suggestion.status {
        SuggestionStatus::Dismissed => {
            return Err(ApiErr::new(
                StatusCode::CONFLICT,
                "the suggestion was dismissed",
            ));
        }
        SuggestionStatus::Accepted => return Ok(Json(already_accepted(&api, id, &row)?)),
        SuggestionStatus::Pending => {}
    }

    let draft = prepare_draft(&api.registry(), &row.suggestion.origin, req.draft)?;
    let account = draft
        .target
        .as_ref()
        .map(|t| t.account.clone())
        .unwrap_or_default();
    let key = format!("suggestion:{id}:create_task");
    let write = Write::Create {
        draft: draft.clone(),
    };
    let queued = api
        .hub
        .queue(&account, "task.create", &write, &key)
        .map_err(|e| ApiErr::new(StatusCode::FORBIDDEN, e.to_string()))?;
    if !api.suggestions.accept(id, &draft, queued.id())? {
        // Decided by a concurrent request in the meantime.
        let row = api.row(id)?;
        return match row.suggestion.status {
            SuggestionStatus::Accepted => Ok(Json(already_accepted(&api, id, &row)?)),
            _ => Err(ApiErr::new(
                StatusCode::CONFLICT,
                "the suggestion was dismissed",
            )),
        };
    }
    let result = api.send_now(&account, queued.id()).await?;
    api.suggestions.set_result(id, &result)?;
    Ok(Json(result))
}

/// Accept is idempotent: a repeat reports where the first one's write stands.
fn already_accepted(api: &Api, id: Uuid, row: &suggestions::Row) -> anyhow::Result<AcceptResponse> {
    if let Some(r) = &row.result
        && r.status != WriteStatus::Queued
    {
        return Ok(r.clone());
    }
    let Some(outbox_id) = row.outbox_id else {
        anyhow::bail!("accepted suggestion {id} has no outbox entry");
    };
    let result = api.outbox_status(outbox_id)?;
    api.suggestions.set_result(id, &result)?;
    Ok(result)
}

async fn dismiss(State(api): State<Arc<Api>>, Path(id): Path<Uuid>) -> ApiResult<Suggestion> {
    if !api.suggestions.dismiss(id)? {
        let row = api.row(id)?;
        if row.suggestion.status == SuggestionStatus::Accepted {
            return Err(ApiErr::new(
                StatusCode::CONFLICT,
                "the suggestion was accepted",
            ));
        }
    }
    Ok(Json(api.row(id)?.suggestion))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Target;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use lifehub_ai::providers::MockProvider;
    use lifehub_core::capture::CaptureMethod;
    use lifehub_core::config::Config;
    use lifehub_core::model::{ContainerRef, Identity, Person, Project, SourceRef};
    use lifehub_notion::client::ClientOptions;
    use lifehub_notion::{NotionClient, NotionConnector, NotionOptions};
    use lifehub_store::Db;
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TOKEN: &str = "test-token-0123456789";
    const DS: &str = "d5000000-0000-4000-8000-000000000001";
    const OTHER_DS: &str = "d5000000-0000-4000-8000-0000000000ff";
    const NEW_PAGE: &str = "c0000000-0000-4000-8000-0000000000a1";

    fn fixture(name: &str) -> Value {
        let text = match name {
            "data_source" => {
                include_str!("../../../connectors/notion/tests/fixtures/data_source_tasks.json")
            }
            _ => include_str!("../../../connectors/notion/tests/fixtures/page_task.json"),
        };
        serde_json::from_str(text).unwrap()
    }

    fn page() -> Value {
        let mut p = fixture("page");
        p["id"] = NEW_PAGE.into();
        p["url"] = format!("https://www.notion.so/{}", NEW_PAGE.replace('-', "")).into();
        p["last_edited_time"] = "2026-11-08T10:00:00.000Z".into();
        p
    }

    struct Setup {
        server: MockServer,
        api: Arc<Api>,
        target: ContainerRef,
        ai: Option<Arc<MockProvider>>,
    }

    impl Setup {
        fn app(&self) -> Router {
            routes(self.api.clone())
        }

        async fn call(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
            call(self.app(), method, uri, Some(TOKEN), body).await
        }

        async fn pages_created(&self) -> usize {
            let reqs = self.server.received_requests().await.unwrap();
            reqs.iter()
                .filter(|r| r.method.as_str() == "POST" && r.url.path() == "/v1/pages")
                .count()
        }
    }

    async fn call(
        app: Router,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(uri);
        if let Some(t) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
        let req = match body {
            Some(b) => req
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(b.to_string())),
            None => req.body(Body::empty()),
        }
        .unwrap();
        let res = app.oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, json)
    }

    /// The project has one target, so the model leaves it to the app.
    fn guess_answer() -> Value {
        let f = |v: Value| json!({ "value": v, "confidence": 0.9, "reason": "test", "alternatives": [] });
        json!({
            "title": f(json!("Profile the shader cache")),
            "project": f(json!("pixengine")),
            "target": f(json!(null)),
            "assignees": f(json!(["anton"])),
            "priority": f(json!("high")),
            "due": { "phrase": null, "confidence": 0.9, "reason": "" },
            "body": "The renderer refactor blocks the demo."
        })
    }

    async fn setup(with_ai: bool) -> Setup {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/data_sources/{DS}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(fixture("data_source")))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "list", "results": [], "next_cursor": null, "has_more": false
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/pages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(page()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/pages/{NEW_PAGE}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(page()))
            .mount(&server)
            .await;

        let client = NotionClient::with_options(
            "t",
            ClientOptions {
                base_url: server.uri(),
                min_interval: Duration::ZERO,
                ..ClientOptions::default()
            },
        );
        let mut connector = NotionConnector::new(NotionOptions::default());
        connector.add_account("work", client, vec![]);
        connector
            .add_mapping(
                lifehub_core::mapping::Mapping::from_yaml(include_str!(
                    "../../../connectors/notion/tests/fixtures/mapping_tasks.yaml"
                ))
                .unwrap(),
            )
            .unwrap();
        let target = connector.container("work", DS);
        let config = Config::from_yaml(
            "hub: { bind: '127.0.0.1:7410', data_dir: /nonexistent }\n\
             notion: [{ id: work, token_env: PATH, writable: true }]",
        )
        .unwrap();
        let db = Db::open_in_memory().unwrap();
        crate::migrate(&db).unwrap();
        let hub =
            Arc::new(notion::Hub::with_connector(config.clone(), connector, db.clone()).unwrap());

        let reg = Registry {
            projects: vec![Project {
                id: "pixengine".into(),
                name: "PixEngine".into(),
                aliases: vec![],
                keywords: vec![],
                page: Some(SourceRef {
                    container: ContainerRef {
                        connector: "notion".into(),
                        account: "work".into(),
                        container_id: "workspace".into(),
                    },
                    external_id: "a0000000-0000-4000-8000-000000000001".into(),
                }),
                task_containers: vec![target.clone()],
                calendar_containers: vec![],
                people: vec!["anton".into()],
            }],
            people: vec![
                Person {
                    id: "anton".into(),
                    name: "Anton".into(),
                    aliases: vec![],
                    emails: vec![],
                    identities: vec![Identity {
                        connector: "notion".into(),
                        account: "work".into(),
                        external_id: "b0000000-0000-4000-8000-000000000001".into(),
                    }],
                },
                Person {
                    id: "guest".into(),
                    name: "Guest".into(),
                    aliases: vec![],
                    emails: vec![],
                    identities: vec![],
                },
            ],
            targets: vec![Target {
                container: target.clone(),
                name: "Tasks".into(),
                project: Some("PixEngine".into()),
                people: vec!["anton".into()],
            }],
            refreshed_at: Some(Utc::now()),
        };
        hub.connector().set_directory(reg.directory());

        let ai = with_ai.then(|| Arc::new(MockProvider::fixed("ollama", guess_answer()).local()));
        let knowledge = Arc::new(crate::knowledge::Knowledge::open(db.clone(), &config).unwrap());
        let api = Arc::new(Api {
            hub,
            suggestions: suggestions::Store::new(db),
            registry: Arc::new(RwLock::new(reg)),
            ai: ai.clone().map(|m| {
                Arc::new(lifehub_ai::Router::new(vec![
                    m as Arc<dyn lifehub_ai::LlmProvider>,
                ]))
            }),
            knowledge: Some(knowledge),
            token: TOKEN.into(),
            me: Some("anton".into()),
            timezone: Tz::UTC,
            guess_timeout: Duration::from_secs(5),
            send_timeout: Duration::from_secs(10),
        });
        Setup {
            server,
            api,
            target,
            ai,
        }
    }

    fn capture_body(client_id: Uuid) -> Value {
        json!(CaptureRequest {
            client_id,
            capture: CapturePayload {
                selection: "Anton to profile the shader cache\non the Quest build".into(),
                context_before: Some("we agreed the renderer refactor blocks the demo".into()),
                context_after: None,
                app_name: Some("OpenWhispr".into()),
                bundle_id: None,
                window_title: Some("Meeting note".into()),
                url: Some("https://example.com/note/1".into()),
                method: CaptureMethod::Accessibility,
                captured_at: Utc::now(),
            },
        })
    }

    #[tokio::test]
    async fn every_route_needs_the_token() {
        let s = setup(false).await;
        let (status, body) = call(s.app(), "GET", "/v1/form-options", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(body["error"].as_str().unwrap().contains("token"));
        let (status, _) = call(s.app(), "GET", "/v1/form-options", Some("wrong"), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = s.call("GET", "/v1/form-options", None).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn form_options_offer_writable_targets_and_me() {
        let s = setup(false).await;
        let (_, body) = s.call("GET", "/v1/form-options", None).await;
        let opts: FormOptions = serde_json::from_value(body).unwrap();
        assert_eq!(opts.me.as_deref(), Some("anton"));
        assert_eq!(opts.targets.len(), 1);
        assert_eq!(opts.targets[0].target, s.target);
        assert_eq!(opts.projects[0].targets, vec![s.target.clone()]);
        assert_eq!(opts.projects[0].people, ["anton"]);
    }

    #[tokio::test]
    async fn capture_then_accept_writes_once_through_the_outbox() {
        let s = setup(true).await;
        let (status, body) = s
            .call("POST", "/v1/captures", Some(capture_body(Uuid::new_v4())))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let res: CaptureResponse = serde_json::from_value(body).unwrap();
        assert_eq!(res.guess_error, None);
        let Action::CreateTask(draft) = &res.suggestion.action;
        assert_eq!(draft.title, "Profile the shader cache");
        assert_eq!(draft.project.as_deref(), Some("pixengine"));
        assert_eq!(draft.target.as_ref(), Some(&s.target));
        assert_eq!(draft.assignees, ["anton"]);
        assert_eq!(
            draft.source_link.as_deref(),
            Some("https://example.com/note/1")
        );
        assert!(!res.suggestion.guesses.is_empty());

        let id = res.suggestion.id;
        let accept = json!(AcceptRequest {
            draft: draft.clone()
        });
        let (status, body) = s
            .call(
                "POST",
                &format!("/v1/suggestions/{id}/accept"),
                Some(accept.clone()),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let res: AcceptResponse = serde_json::from_value(body).unwrap();
        assert_eq!(res.status, WriteStatus::Sent, "{res:?}");
        assert!(res.url.unwrap().contains(&NEW_PAGE.replace('-', "")));

        // The page body carries the selection and where it came from.
        let reqs = s.server.received_requests().await.unwrap();
        let create = reqs
            .iter()
            .find(|r| r.method.as_str() == "POST" && r.url.path() == "/v1/pages")
            .unwrap();
        let sent = String::from_utf8_lossy(&create.body);
        let notes = sent.find("The renderer refactor blocks the demo.");
        let source = sent.find("Captured from OpenWhispr — Meeting note");
        assert!(notes.is_some() && notes < source, "{sent}");

        // Accepting again reports the same write and creates nothing.
        let (_, body) = s
            .call(
                "POST",
                &format!("/v1/suggestions/{id}/accept"),
                Some(accept),
            )
            .await;
        assert_eq!(body["status"], "sent");
        assert_eq!(s.pages_created().await, 1);
        let (_, body) = s.call("GET", &format!("/v1/suggestions/{id}"), None).await;
        assert_eq!(body["status"], "accepted");
        assert_eq!(
            s.api.hub.outbox().counts().unwrap(),
            vec![(Status::Done, 1)]
        );
    }

    #[tokio::test]
    async fn a_repeated_capture_returns_the_first_suggestion() {
        let s = setup(true).await;
        let cid = Uuid::new_v4();
        let (_, a) = s
            .call("POST", "/v1/captures", Some(capture_body(cid)))
            .await;
        let (_, b) = s
            .call("POST", "/v1/captures", Some(capture_body(cid)))
            .await;
        assert_eq!(a["suggestion"]["id"], b["suggestion"]["id"]);
        assert_eq!(s.ai.as_ref().unwrap().calls(), 1);
        let (_, list) = s.call("GET", "/v1/suggestions?status=pending", None).await;
        assert_eq!(list.as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn llm_input_renders_the_prompt_without_side_effects() {
        let s = setup(true).await;
        let capture = capture_body(Uuid::new_v4())["capture"].clone();
        let (status, body) = s
            .call(
                "POST",
                "/v1/debug/llm-input",
                Some(json!({ "capture": capture })),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        let input: LlmInput = serde_json::from_value(body).unwrap();
        assert_eq!(
            input.template,
            lifehub_ai::jobs::guess_task_properties::TEMPLATE
        );
        assert!(input.user.contains("on the Quest build"));
        assert!(input.user.contains("we agreed the renderer refactor"));
        assert!(input.user.contains("pixengine"));
        assert!(input.schema.is_object());
        assert_eq!(s.ai.as_ref().unwrap().calls(), 0);
        let (_, list) = s.call("GET", "/v1/suggestions?status=pending", None).await;
        assert!(list.as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn without_ai_the_selection_becomes_the_title() {
        let s = setup(false).await;
        let (_, body) = s
            .call("POST", "/v1/captures", Some(capture_body(Uuid::new_v4())))
            .await;
        let res: CaptureResponse = serde_json::from_value(body).unwrap();
        assert!(res.guess_error.unwrap().contains("no AI provider"));
        let Action::CreateTask(draft) = &res.suggestion.action;
        assert_eq!(draft.title, "Anton to profile the shader cache");
        assert_eq!(draft.target, None);
    }

    #[tokio::test]
    async fn drafts_outside_the_registry_are_rejected() {
        let s = setup(false).await;
        let (_, body) = s
            .call("POST", "/v1/captures", Some(capture_body(Uuid::new_v4())))
            .await;
        let id = body["suggestion"]["id"].as_str().unwrap().to_owned();
        let uri = format!("/v1/suggestions/{id}/accept");
        let with = |target: Option<ContainerRef>, title: &str| {
            json!(AcceptRequest {
                draft: TaskDraft {
                    title: title.into(),
                    target,
                    ..TaskDraft::default()
                }
            })
        };
        let other = s.api.hub.connector().container("work", OTHER_DS);
        for body in [
            with(None, "x"),
            with(Some(other), "x"),
            with(Some(s.target.clone()), "   "),
        ] {
            let (status, res) = s.call("POST", &uri, Some(body)).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{res}");
        }
        let mut bad_person = with(Some(s.target.clone()), "x");
        bad_person["draft"]["assignees"] = json!(["nobody"]);
        let (status, _) = s.call("POST", &uri, Some(bad_person)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let mut unassignable = with(Some(s.target.clone()), "x");
        unassignable["draft"]["assignees"] = json!(["guest"]);
        let (status, res) = s.call("POST", &uri, Some(unassignable)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(res["error"], "Guest cannot be assigned tasks in Tasks");
        assert_eq!(s.pages_created().await, 0);
        let (_, body) = s.call("GET", &format!("/v1/suggestions/{id}"), None).await;
        assert_eq!(body["status"], "pending");
    }

    #[tokio::test]
    async fn dismissed_suggestions_cannot_be_accepted() {
        let s = setup(false).await;
        let (_, body) = s
            .call("POST", "/v1/captures", Some(capture_body(Uuid::new_v4())))
            .await;
        let id = body["suggestion"]["id"].as_str().unwrap().to_owned();
        let (status, body) = s
            .call("POST", &format!("/v1/suggestions/{id}/dismiss"), None)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "dismissed");
        // Dismissing twice is fine.
        let (status, _) = s
            .call("POST", &format!("/v1/suggestions/{id}/dismiss"), None)
            .await;
        assert_eq!(status, StatusCode::OK);
        let accept = json!(AcceptRequest {
            draft: TaskDraft {
                title: "x".into(),
                target: Some(s.target.clone()),
                ..TaskDraft::default()
            }
        });
        let (status, _) = s
            .call(
                "POST",
                &format!("/v1/suggestions/{id}/accept"),
                Some(accept),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (_, list) = s.call("GET", "/v1/suggestions", None).await;
        assert!(list.as_array().unwrap().is_empty());
        let (status, _) = s
            .call("GET", &format!("/v1/suggestions/{}", Uuid::new_v4()), None)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn oversized_captures_are_refused() {
        let s = setup(false).await;
        let mut body = capture_body(Uuid::new_v4());
        body["capture"]["selection"] = json!("x".repeat(MAX_SELECTION + 1));
        let (status, _) = s.call("POST", "/v1/captures", Some(body)).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    }
}
