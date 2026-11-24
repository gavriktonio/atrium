//! HTTP API under `/v1` (contracts in [`atrium_core::api`]): the capture
//! flow's form options, captures → inbox items, the Inbox (`inbox.*`, ADR
//! 0030) and the `suggestions.*` aliases from before it, the rendered model
//! input for debugging captures, tasks, projects, search, sync status and
//! the event stream; and the MCP server at `/mcp` ([`crate::mcp`]). Task,
//! project, inbox and search handlers are thin wrappers over
//! [`crate::service`], as are the MCP tools.
//!
//! Every route needs a bearer token: a per-client token from
//! [`crate::tokens`], or the legacy one named by `hub.api_token_env` (scope
//! `*`). [`auth`] resolves it to a [`Principal`], which handlers take as an
//! extractor and check with [`Principal::require`]: an unknown, revoked or
//! expired token is 401, a missing scope 403. Accepted inbox items are
//! written through the outbox, so they are retried and audited like every
//! other external write, with the principal's name as the actor.
//!
//! Handlers and the auth middleware never touch SQLite on the async runtime:
//! database work, including the synchronous [`crate::service`] functions,
//! runs through [`db::blocking`].

use std::sync::{Arc, RwLock};
use std::time::Duration;

use std::convert::Infallible;

use atrium_ai::jobs::guess_task_properties::prepare;
use atrium_ai::jobs::{GuessInput, guess_task_properties};
use atrium_core::api::{
    AcceptRequest, AcceptResponse, ApiError, CalendarStatus, CaptureRequest, CaptureResponse,
    CreateMeetingRequest, CreateSuggestionRequest, CreateTaskRequest, DatabaseInfo,
    DeleteMeetingQuery, DeleteTaskQuery, FinishHandoffJob, FormOptions, HandoffJob,
    HandoffJobRequest, HandoffJobs, HandoffMachine, HandoffRequest, LlmInput, LlmInputRequest,
    LocalJobsStatus, MachineReport, MachinesResponse, MeetingBody, MeetingItem, MeetingList,
    MeetingListQuery, MeetingWriteResult, MessageItem, MessageList, MessageListQuery,
    PeopleResponse, ProjectInfo, ProjectsQuery, ProjectsResponse, SearchResponse, TaskBody,
    TaskItem, TaskList, TaskListQuery, TaskReview, TaskReviewQuery, TodayResponse,
    UpdateMeetingRequest, UpdateProjectRequest, UpdateTaskRequest, WriteResult, WriteStatus,
};
use atrium_core::capture::CapturePayload;
use atrium_core::inbox::{
    AcceptItemRequest, AddInboxItemRequest, CompleteItemRequest, FeedbackRequest, InboxDecision,
    InboxHandoffRequest, InboxItem, InboxListQuery, ItemKind, ItemState, PushNoteRequest,
    ReturnItemRequest, SkipEmailRequest, SkippedEmail, SkippedQuery, SnoozeRequest,
};
use atrium_core::model::{Task, TaskDraft, TaskStatus};
use atrium_core::suggestion::{Action, Origin, Suggestion};
use atrium_store::outbox::Status;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{FromRequestParts, Path, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, on};
use axum::{Json, Router};
use chrono::Utc;
use chrono_tz::Tz;
use futures_util::Stream;
use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;

use crate::db;
use crate::inbox::{self, GuessMeta};
use crate::notion::{self, Sent};
use crate::ops;
use crate::registry::Registry;
use crate::service;
use crate::tasks::SyncStatus;
use crate::tokens::{self, Forbidden, Principal, Scope};

/// Longest accepted selection and context, in characters. The edge app
/// trims well below this; anything bigger is a bug or abuse.
const MAX_SELECTION: usize = 20_000;
const MAX_CONTEXT: usize = 10_000;
/// How often an idle event stream gets a keep-alive comment.
const EVENTS_KEEP_ALIVE: Duration = Duration::from_secs(15);

pub struct Api {
    pub hub: Arc<notion::Hub>,
    /// Inbox items and the Skipped log (ADR 0030).
    pub inbox: inbox::Store,
    /// Local-only AI jobs waiting for the Mac (email classification).
    pub local_jobs: crate::local_jobs::Queue,
    /// Email the hub read from Gmail (M8).
    pub messages: crate::messages::Store,
    /// Classifies email on the Mac's Ollama (ADR 0033); None without `ai`.
    pub classifier: Option<Arc<crate::classify::MailClassifier>>,
    /// Projects the user archived (hidden unless asked for).
    pub archive: crate::projects::Archive,
    /// Agent threads tasks were handed off to (ADR 0023).
    pub handoffs: crate::handoffs::Handoffs,
    pub registry: Arc<RwLock<Registry>>,
    pub ai: Option<Arc<atrium_ai::Router>>,
    /// Search over the knowledge base (Notion project pages, ...).
    pub knowledge: Option<Arc<crate::knowledge::Knowledge>>,
    /// The legacy token from `hub.api_token_env`, if set.
    pub token: Option<String>,
    pub tokens: tokens::Store,
    /// `hub.me` from the config, resolved against the people directory.
    pub me: Option<String>,
    pub timezone: Tz,
    /// How long a capture waits for its guesses before falling back to a
    /// plain suggestion.
    pub guess_timeout: Duration,
    /// How long accept waits for the write before answering "queued".
    pub send_timeout: Duration,
    /// Local copy of every mapped task, kept fresh by [`crate::sync`].
    pub tasks: crate::tasks::Cache,
    /// Live events for `GET /v1/events`.
    pub events: crate::events::Bus,
    /// `hub.mcp_allowed_origins`: browser origins `/mcp` accepts.
    pub mcp_allowed_origins: Vec<String>,
    /// Calendars: the meeting cache, calendar writes and the projection.
    pub calendars: Arc<crate::calendar::Calendars>,
}

/// Mounts every operation in [`ops::OPS`], and nothing else, so the
/// catalog (and the OpenAPI document made from it) cannot drift from what
/// the hub serves.
pub fn routes(api: Arc<Api>) -> Router {
    let mut paths: Vec<(&str, MethodRouter<Arc<Api>>)> = Vec::new();
    for op in ops::OPS {
        let route = handler(op);
        match paths.iter_mut().find(|(p, _)| *p == op.path) {
            Some((_, r)) => *r = std::mem::take(r).merge(route),
            None => paths.push((op.path, route)),
        }
    }
    paths
        .into_iter()
        .fold(Router::new(), |router, (path, r)| router.route(path, r))
        .route_service("/mcp", crate::mcp::service(api.clone()))
        .route_layer(middleware::from_fn_with_state(api.clone(), auth))
        .with_state(api)
}

/// The handler of one operation, on its method.
fn handler(op: &ops::Op) -> MethodRouter<Arc<Api>> {
    let m = op.method.filter();
    match op.id {
        "tasks.today" => on(m, today),
        "tasks.list" => on(m, list_tasks),
        "tasks.review" => on(m, review_tasks),
        "tasks.get" => on(m, get_task),
        "tasks.body" => on(m, get_task_body),
        "tasks.create" => on(m, create_task),
        "tasks.update" => on(m, update_task),
        "tasks.handoff" => on(m, handoff_task),
        "tasks.handoff.request" => on(m, request_handoff),
        "handoff.machines" => on(m, list_machines),
        "handoff.machines.report" => on(m, report_machine),
        "handoff.jobs.pending" => on(m, pending_jobs),
        "handoff.jobs.get" => on(m, get_job),
        "handoff.jobs.claim" => on(m, claim_job),
        "handoff.jobs.finish" => on(m, finish_job),
        "projects.list" => on(m, list_projects),
        "projects.update" => on(m, update_project),
        "people.list" => on(m, list_people),
        "databases.get" => on(m, get_database),
        "suggestions.list" => on(m, list_suggestions),
        "suggestions.get" => on(m, get_suggestion),
        "suggestions.create" => on(m, create_suggestion),
        "suggestions.accept" => on(m, accept),
        "suggestions.dismiss" => on(m, dismiss),
        "inbox.list" => on(m, list_inbox),
        "inbox.get" => on(m, get_inbox_item),
        "inbox.add" => on(m, add_inbox_item),
        "inbox.accept" => on(m, accept_inbox_item),
        "inbox.complete" => on(m, complete_inbox_item),
        "inbox.dismiss" => on(m, dismiss_inbox_item),
        "inbox.snooze" => on(m, snooze_inbox_item),
        "inbox.feedback" => on(m, feedback_inbox_item),
        "inbox.handoff" => on(m, handoff_inbox_item),
        "inbox.handoff.request" => on(m, request_item_handoff),
        "inbox.return" => on(m, return_inbox_item),
        "inbox.push_note" => on(m, push_note),
        "inbox.process_note" => on(m, process_note),
        "inbox.skipped" => on(m, list_skipped),
        "inbox.skip" => on(m, skip_email),
        "inbox.promote" => on(m, promote_skipped),
        "captures.create" => on(m, capture),
        "form_options.get" => on(m, form_options),
        "debug.llm_input" => on(m, llm_input),
        "knowledge.search" => on(m, search),
        "sync.status" => on(m, sync_status),
        "local_jobs.status" => on(m, local_jobs_status),
        "messages.list" => on(m, list_messages),
        "email.classify" => on(m, classify_email),
        "messages.get" => on(m, get_message),
        "meetings.list" => on(m, list_meetings),
        "meetings.get" => on(m, get_meeting),
        "meetings.body" => on(m, get_meeting_body),
        "meetings.create" => on(m, create_meeting),
        "meetings.update" => on(m, update_meeting),
        "meetings.delete" => on(m, delete_meeting),
        "tasks.delete" => on(m, delete_task),
        "calendar.status" => on(m, calendar_status),
        "events.stream" => on(m, events),
        "openapi.get" => on(m, openapi),
        other => panic!("operation {other} has no handler in api::handler"),
    }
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

impl From<Forbidden> for ApiErr {
    fn from(e: Forbidden) -> Self {
        Self(StatusCode::FORBIDDEN, e.to_string())
    }
}

impl From<service::Error> for ApiErr {
    fn from(e: service::Error) -> Self {
        use service::Error as E;
        let status = match &e {
            E::BadInput(_) => StatusCode::BAD_REQUEST,
            E::Forbidden(_) => StatusCode::FORBIDDEN,
            E::NotFound(_) => StatusCode::NOT_FOUND,
            E::Conflict(_) => StatusCode::CONFLICT,
            E::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            E::Internal(e) => {
                tracing::error!(error = %e, "api error");
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        Self(status, e.to_string())
    }
}

impl From<QueryRejection> for ApiErr {
    fn from(e: QueryRejection) -> Self {
        Self(StatusCode::BAD_REQUEST, e.body_text())
    }
}

impl From<JsonRejection> for ApiErr {
    fn from(e: JsonRejection) -> Self {
        Self(StatusCode::BAD_REQUEST, e.body_text())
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

/// Middleware for every `/v1` route (and later ones such as MCP): resolves
/// the bearer token to a [`Principal`] and puts it in the request extensions,
/// or answers 401.
pub async fn auth(State(api): State<Arc<Api>>, mut req: Request, next: Next) -> Response {
    let token = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|t| t.trim().to_owned());
    let store = api.clone();
    match db::blocking(move || token.map(|t| store.authenticate(&t)).transpose()).await {
        Ok(Some(Some(principal))) => {
            req.extensions_mut().insert(principal);
            next.run(req).await
        }
        Ok(_) => {
            ApiErr::new(StatusCode::UNAUTHORIZED, "missing or wrong bearer token").into_response()
        }
        Err(e) => ApiErr::from(e).into_response(),
    }
}

/// The caller, as resolved by [`auth`]. Handlers check scopes with
/// `principal.require(&Scope::...)?`, which turns into a 403.
impl<S: Send + Sync> FromRequestParts<S> for Principal {
    type Rejection = ApiErr;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiErr> {
        parts
            .extensions
            .get::<Principal>()
            .cloned()
            .ok_or_else(|| ApiErr::new(StatusCode::UNAUTHORIZED, "missing or wrong bearer token"))
    }
}

impl Api {
    /// The legacy token, then per-client tokens.
    fn authenticate(&self, token: &str) -> anyhow::Result<Option<Principal>> {
        if let Some(legacy) = &self.token
            && same_secret(token.as_bytes(), legacy.as_bytes())
        {
            return Ok(Some(Principal::legacy()));
        }
        self.tokens.authenticate(token)
    }

    pub(crate) fn registry(&self) -> Registry {
        self.registry.read().expect("registry lock").clone()
    }

    /// Where the write for an outbox entry stands now.
    pub(crate) fn outbox_status(&self, outbox_id: i64) -> anyhow::Result<AcceptResponse> {
        outbox_status(&self.hub, &self.inbox, outbox_id)
    }

    /// [`Self::outbox_status`], off the runtime.
    async fn outbox_status_blocking(&self, outbox_id: i64) -> anyhow::Result<AcceptResponse> {
        let (hub, inbox) = (self.hub.clone(), self.inbox.clone());
        db::blocking(move || outbox_status(&hub, &inbox, outbox_id)).await
    }

    /// Flushes the account's queue and reports on `outbox_id`, with the
    /// task written if this flush sent it. The flush runs as its own task,
    /// so a slow write carries on after the timeout.
    pub(crate) async fn send_now(
        &self,
        account: &str,
        outbox_id: i64,
    ) -> anyhow::Result<(AcceptResponse, Option<Task>)> {
        let hub = self.hub.clone();
        let account = account.to_owned();
        let flush = tokio::spawn(async move { hub.flush(&account).await });
        let Ok(Ok(flush)) = tokio::time::timeout(self.send_timeout, flush).await else {
            return Ok((self.outbox_status_blocking(outbox_id).await?, None));
        };
        if let Some(e) = &flush.refused {
            tracing::warn!(error = %e, "flush refused a write");
        }
        let report = flush.reports.into_iter().find(|r| r.outbox_id == outbox_id);
        Ok(match report.map(|r| r.sent) {
            Some(Sent::Done(task)) => (
                AcceptResponse {
                    status: WriteStatus::Sent,
                    url: task.url.clone(),
                    error: None,
                },
                Some(*task),
            ),
            Some(Sent::WillRetry(e)) => (
                AcceptResponse {
                    status: WriteStatus::Queued,
                    url: None,
                    error: Some(e),
                },
                None,
            ),
            Some(Sent::GaveUp(e)) => (
                AcceptResponse {
                    status: WriteStatus::Failed,
                    url: None,
                    error: Some(e),
                },
                None,
            ),
            None => (self.outbox_status_blocking(outbox_id).await?, None),
        })
    }
}

/// Where the write for an outbox entry stands now.
fn outbox_status(
    hub: &notion::Hub,
    inbox: &inbox::Store,
    outbox_id: i64,
) -> anyhow::Result<AcceptResponse> {
    let entry = hub.outbox().get(outbox_id)?;
    Ok(match entry {
        Some(e) if e.status == Status::Done => AcceptResponse {
            status: WriteStatus::Sent,
            url: inbox.sent_url(outbox_id)?,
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

async fn form_options(State(api): State<Arc<Api>>, caller: Principal) -> ApiResult<FormOptions> {
    caller.require(&Scope::Capture)?;
    let reg = api.registry();
    let me = api.me.as_deref().and_then(|m| reg.resolve_me(m));
    let archive = api.archive.clone();
    let archived = db::blocking(move || archive.ids()).await?;
    Ok(Json(reg.form_options(me, &archived)))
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
    caller: Principal,
    Json(req): Json<CaptureRequest>,
) -> ApiResult<CaptureResponse> {
    caller.require(&Scope::Capture)?;
    check_capture(&req.capture)?;
    let (store, key) = (api.inbox.clone(), req.client_id.to_string());
    if let Some(row) = db::blocking(move || store.by_key(&key)).await? {
        return Ok(Json(capture_response(row)?));
    }

    let mut meta = GuessMeta::default();
    let mut draft = None;
    let mut guesses = Vec::new();
    if req.capture.selection.trim().is_empty() {
        meta.error = Some("nothing was selected".into());
    } else if let Some(router) = &api.ai {
        let reg = api.registry();
        let me = api.me.as_deref().and_then(|m| reg.resolve_me(m));
        let archive = api.archive.clone();
        let archived = db::blocking(move || archive.ids()).await?;
        let projects: Vec<_> = reg
            .projects
            .iter()
            .filter(|p| !archived.contains(&p.id))
            .cloned()
            .collect();
        let input = GuessInput {
            capture: &req.capture,
            projects: &projects,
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
    // A capture is something new to do.
    if draft.status.is_none() && draft.status_option.is_none() {
        draft.status = Some(TaskStatus::Todo);
    }
    if draft.source_link.is_none() {
        draft.source_link = req.capture.link().map(String::from);
    }
    let id = Uuid::new_v4();
    let source = Origin::Capture(req.capture);
    let item = InboxItem {
        id,
        kind: ItemKind::Suggestion,
        title: draft.title.clone(),
        action: Some(Action::CreateTask(draft)),
        note: None,
        source_key: service::inbox::source_key(id, &source),
        source,
        guesses,
        state: ItemState::Ready,
        snoozed_until: None,
        steps: None,
        handoff: None,
        returned: None,
        account: None,
        added_by: caller.name.clone(),
        created_at: Utc::now(),
        decided_at: None,
        decided_by: None,
        result: None,
        feedback: None,
    };
    let (a, key) = (api.clone(), req.client_id.to_string());
    let row =
        db::blocking(move || service::inbox::insert(&a, &a.registry(), item, Some(&key), &meta))
            .await?;
    Ok(Json(capture_response(row)?))
}

/// A capture's item as the suggestion the capture form shows.
fn capture_response(row: inbox::Row) -> Result<CaptureResponse, ApiErr> {
    let suggestion = service::inbox::to_suggestion(&row.item)
        .ok_or_else(|| anyhow::anyhow!("the item for capture {} creates no task", row.item.id))?;
    Ok(CaptureResponse {
        suggestion,
        guess_error: row.guess.error,
    })
}

/// The guessing request a capture would get, rendered by the same code as
/// [`capture`]. Calls no model and stores nothing.
async fn llm_input(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Json(req): Json<LlmInputRequest>,
) -> ApiResult<LlmInput> {
    caller.require(&Scope::Capture)?;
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

#[derive(Deserialize, JsonSchema)]
pub(crate) struct SuggestionListQuery {
    /// `pending` (the default), `accepted` or `dismissed`.
    status: Option<String>,
    /// Default 50, at most 500.
    limit: Option<usize>,
}

async fn list_suggestions(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Query(q): Query<SuggestionListQuery>,
) -> ApiResult<Vec<Suggestion>> {
    caller.require(&Scope::SuggestionsReview)?;
    let state = match q.status.as_deref() {
        None | Some("pending") => ItemState::Ready,
        Some("accepted") => ItemState::Done,
        Some("dismissed") => ItemState::Dismissed,
        Some(s) => {
            return Err(ApiErr::new(
                StatusCode::BAD_REQUEST,
                format!("bad status {s:?}"),
            ));
        }
    };
    let limit = q.limit.unwrap_or(50).min(500);
    let list = db::blocking(move || -> Result<Vec<Suggestion>, ApiErr> {
        let reg = api.registry();
        let filter = inbox::Filter {
            states: vec![state],
            kind: Some(ItemKind::Suggestion),
            source_key: None,
            hide_snoozed: true,
            now: Utc::now(),
        };
        let items = api.inbox.list(&filter, limit, |i| {
            matches!(i.action, Some(Action::CreateTask(_)))
                && service::may_see_suggestion(
                    &api,
                    &caller,
                    service::inbox::item_account(&reg, i).as_deref(),
                )
        })?;
        Ok(items
            .iter()
            .filter_map(service::inbox::to_suggestion)
            .collect())
    })
    .await?;
    Ok(Json(list))
}

/// The suggestion an item is, if the caller may see it; 404 otherwise.
fn suggestion_of(api: &Api, caller: &Principal, id: Uuid) -> Result<Suggestion, ApiErr> {
    let gone = || ApiErr::new(StatusCode::NOT_FOUND, format!("no suggestion {id}"));
    let row = match service::inbox::visible_row(api, caller, id) {
        Err(service::Error::NotFound(_)) => return Err(gone()),
        other => other?,
    };
    service::inbox::to_suggestion(&row.item).ok_or_else(gone)
}

async fn get_suggestion(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<Uuid>,
) -> ApiResult<Suggestion> {
    caller.require(&Scope::SuggestionsReview)?;
    Ok(Json(
        db::blocking(move || suggestion_of(&api, &caller, id)).await?,
    ))
}

/// A bad draft is 422 here, as before inbox items.
fn unprocessable(e: service::Error) -> ApiErr {
    match e {
        service::Error::BadInput(m) => ApiErr::new(StatusCode::UNPROCESSABLE_ENTITY, m),
        e => ApiErr::from(e),
    }
}

async fn accept(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<Uuid>,
    Json(req): Json<AcceptRequest>,
) -> ApiResult<AcceptResponse> {
    caller.require(&Scope::SuggestionsReview)?;
    // A draft without a target is refused below (422).
    if let Some(target) = &req.draft.target {
        caller.require(&Scope::TasksWrite(Some(target.account.clone())))?;
    }
    let (a, c) = (api.clone(), caller.clone());
    db::blocking(move || suggestion_of(&a, &c, id)).await?;
    let req = AcceptItemRequest {
        action: Some(Action::CreateTask(req.draft)),
    };
    let decision = service::inbox::accept(&api, &caller, id, req)
        .await
        .map_err(unprocessable)?;
    Ok(Json(decision.write))
}

async fn dismiss(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<Uuid>,
) -> ApiResult<Suggestion> {
    caller.require(&Scope::SuggestionsReview)?;
    Ok(Json(
        db::blocking(move || -> Result<Suggestion, ApiErr> {
            suggestion_of(&api, &caller, id)?;
            let item = service::inbox::dismiss(&api, &caller, id)?;
            service::inbox::to_suggestion(&item)
                .ok_or_else(|| ApiErr::new(StatusCode::NOT_FOUND, format!("no suggestion {id}")))
        })
        .await?,
    ))
}

// ---- The Inbox (ADR 0030): see [`service::inbox`] ----

async fn list_inbox(
    State(api): State<Arc<Api>>,
    caller: Principal,
    q: Result<Query<InboxListQuery>, QueryRejection>,
) -> ApiResult<Vec<InboxItem>> {
    let q = q?.0;
    Ok(Json(
        db::blocking(move || service::inbox::list(&api, &caller, q)).await?,
    ))
}

async fn get_inbox_item(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<Uuid>,
) -> ApiResult<InboxItem> {
    Ok(Json(
        db::blocking(move || service::inbox::get(&api, &caller, id)).await?,
    ))
}

async fn add_inbox_item(
    State(api): State<Arc<Api>>,
    caller: Principal,
    req: Result<Json<AddInboxItemRequest>, JsonRejection>,
) -> ApiResult<InboxItem> {
    let req = req?.0;
    Ok(Json(
        db::blocking(move || service::inbox::add(&api, &caller, req)).await?,
    ))
}

async fn accept_inbox_item(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<Uuid>,
    req: Result<Json<AcceptItemRequest>, JsonRejection>,
) -> ApiResult<InboxDecision> {
    let req = req?.0;
    Ok(Json(service::inbox::accept(&api, &caller, id, req).await?))
}

async fn complete_inbox_item(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<Uuid>,
    req: Result<Json<CompleteItemRequest>, JsonRejection>,
) -> ApiResult<InboxDecision> {
    let req = req?.0;
    Ok(Json(
        service::inbox::complete(&api, &caller, id, req).await?,
    ))
}

async fn dismiss_inbox_item(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<Uuid>,
) -> ApiResult<InboxItem> {
    Ok(Json(
        db::blocking(move || service::inbox::dismiss(&api, &caller, id)).await?,
    ))
}

async fn snooze_inbox_item(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<Uuid>,
    req: Result<Json<SnoozeRequest>, JsonRejection>,
) -> ApiResult<InboxItem> {
    let req = req?.0;
    Ok(Json(
        db::blocking(move || service::inbox::snooze(&api, &caller, id, req)).await?,
    ))
}

async fn feedback_inbox_item(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<Uuid>,
    req: Result<Json<FeedbackRequest>, JsonRejection>,
) -> ApiResult<InboxItem> {
    let req = req?.0;
    Ok(Json(
        db::blocking(move || service::inbox::feedback(&api, &caller, id, req)).await?,
    ))
}

async fn handoff_inbox_item(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<Uuid>,
    req: Result<Json<InboxHandoffRequest>, JsonRejection>,
) -> ApiResult<InboxItem> {
    let req = req?.0;
    Ok(Json(
        db::blocking(move || service::inbox::handoff(&api, &caller, id, req)).await?,
    ))
}

async fn request_item_handoff(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<Uuid>,
    req: Result<Json<HandoffJobRequest>, JsonRejection>,
) -> ApiResult<HandoffJob> {
    let req = req?.0;
    Ok(Json(
        db::blocking(move || service::inbox::request_handoff(&api, &caller, id, req)).await?,
    ))
}

async fn return_inbox_item(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<Uuid>,
    req: Result<Json<ReturnItemRequest>, JsonRejection>,
) -> ApiResult<InboxItem> {
    let req = req?.0;
    Ok(Json(
        db::blocking(move || service::inbox::give_back(&api, &caller, id, req)).await?,
    ))
}

async fn push_note(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<Uuid>,
    req: Result<Json<PushNoteRequest>, JsonRejection>,
) -> ApiResult<InboxItem> {
    let req = req?.0;
    Ok(Json(
        service::inbox::push_note(&api, &caller, id, req).await?,
    ))
}

async fn process_note(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<Uuid>,
    req: Result<Json<InboxHandoffRequest>, JsonRejection>,
) -> ApiResult<InboxItem> {
    let req = req?.0;
    Ok(Json(
        db::blocking(move || service::inbox::process_note(&api, &caller, id, req)).await?,
    ))
}

async fn list_skipped(
    State(api): State<Arc<Api>>,
    caller: Principal,
    q: Result<Query<SkippedQuery>, QueryRejection>,
) -> ApiResult<Vec<SkippedEmail>> {
    let q = q?.0;
    Ok(Json(
        db::blocking(move || service::inbox::skipped(&api, &caller, q)).await?,
    ))
}

async fn skip_email(
    State(api): State<Arc<Api>>,
    caller: Principal,
    req: Result<Json<SkipEmailRequest>, JsonRejection>,
) -> ApiResult<SkippedEmail> {
    let req = req?.0;
    Ok(Json(
        db::blocking(move || service::inbox::skip(&api, &caller, req)).await?,
    ))
}

async fn promote_skipped(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(skipped): Path<i64>,
) -> ApiResult<InboxItem> {
    Ok(Json(
        db::blocking(move || service::inbox::promote(&api, &caller, skipped)).await?,
    ))
}

// ---- Tasks, projects, agent suggestions, search: see [`crate::service`] ----

async fn today(State(api): State<Arc<Api>>, caller: Principal) -> ApiResult<TodayResponse> {
    Ok(Json(
        db::blocking(move || service::today(&api, &caller)).await?,
    ))
}

async fn list_tasks(
    State(api): State<Arc<Api>>,
    caller: Principal,
    q: Result<Query<TaskListQuery>, QueryRejection>,
) -> ApiResult<TaskList> {
    let q = q?.0;
    Ok(Json(
        db::blocking(move || service::list_tasks(&api, &caller, q)).await?,
    ))
}

async fn review_tasks(
    State(api): State<Arc<Api>>,
    caller: Principal,
    q: Result<Query<TaskReviewQuery>, QueryRejection>,
) -> ApiResult<TaskReview> {
    let q = q?.0;
    Ok(Json(
        db::blocking(move || service::review_tasks(&api, &caller, q)).await?,
    ))
}

async fn get_task(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(task): Path<String>,
) -> ApiResult<TaskItem> {
    Ok(Json(
        db::blocking(move || service::get_task(&api, &caller, &task)).await?,
    ))
}

async fn get_task_body(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(task): Path<String>,
) -> ApiResult<TaskBody> {
    Ok(Json(service::get_task_body(&api, &caller, &task).await?))
}

async fn get_database(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(r): Path<String>,
) -> ApiResult<DatabaseInfo> {
    Ok(Json(
        db::blocking(move || service::get_database(&api, &caller, &r)).await?,
    ))
}

async fn create_task(
    State(api): State<Arc<Api>>,
    caller: Principal,
    req: Result<Json<CreateTaskRequest>, JsonRejection>,
) -> ApiResult<WriteResult> {
    Ok(Json(service::create_task(&api, &caller, req?.0).await?))
}

async fn update_task(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(task): Path<String>,
    req: Result<Json<UpdateTaskRequest>, JsonRejection>,
) -> ApiResult<WriteResult> {
    Ok(Json(
        service::update_task(&api, &caller, &task, req?.0).await?,
    ))
}

async fn handoff_task(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(task): Path<String>,
    req: Result<Json<HandoffRequest>, JsonRejection>,
) -> ApiResult<TaskItem> {
    let req = req?.0;
    Ok(Json(
        db::blocking(move || service::handoff_task(&api, &caller, &task, req)).await?,
    ))
}

async fn request_handoff(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(task): Path<String>,
    req: Result<Json<HandoffJobRequest>, JsonRejection>,
) -> ApiResult<HandoffJob> {
    let req = req?.0;
    Ok(Json(
        db::blocking(move || service::handoff::request_handoff(&api, &caller, &task, req)).await?,
    ))
}

async fn list_machines(
    State(api): State<Arc<Api>>,
    caller: Principal,
) -> ApiResult<MachinesResponse> {
    Ok(Json(
        db::blocking(move || service::handoff::list_machines(&api, &caller)).await?,
    ))
}

async fn report_machine(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<String>,
    req: Result<Json<MachineReport>, JsonRejection>,
) -> ApiResult<HandoffMachine> {
    let req = req?.0;
    Ok(Json(
        db::blocking(move || service::handoff::report_machine(&api, &caller, &id, req)).await?,
    ))
}

async fn pending_jobs(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<String>,
) -> ApiResult<HandoffJobs> {
    Ok(Json(
        db::blocking(move || service::handoff::pending_jobs(&api, &caller, &id)).await?,
    ))
}

async fn get_job(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<i64>,
) -> ApiResult<HandoffJob> {
    Ok(Json(
        db::blocking(move || service::handoff::get_job(&api, &caller, id)).await?,
    ))
}

async fn claim_job(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<i64>,
) -> ApiResult<HandoffJob> {
    Ok(Json(
        db::blocking(move || service::handoff::claim_job(&api, &caller, id)).await?,
    ))
}

async fn finish_job(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<i64>,
    req: Result<Json<FinishHandoffJob>, JsonRejection>,
) -> ApiResult<HandoffJob> {
    let req = req?.0;
    Ok(Json(
        db::blocking(move || service::handoff::finish_job(&api, &caller, id, req)).await?,
    ))
}

async fn list_projects(
    State(api): State<Arc<Api>>,
    caller: Principal,
    q: Result<Query<ProjectsQuery>, QueryRejection>,
) -> ApiResult<ProjectsResponse> {
    let Query(q) = q?;
    Ok(Json(
        db::blocking(move || service::list_projects(&api, &caller, q)).await?,
    ))
}

async fn list_people(State(api): State<Arc<Api>>, caller: Principal) -> ApiResult<PeopleResponse> {
    Ok(Json(
        db::blocking(move || service::list_people(&api, &caller)).await?,
    ))
}

async fn update_project(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(id): Path<String>,
    req: Result<Json<UpdateProjectRequest>, JsonRejection>,
) -> ApiResult<ProjectInfo> {
    let req = req?.0;
    Ok(Json(
        db::blocking(move || service::update_project(&api, &caller, &id, req)).await?,
    ))
}

async fn create_suggestion(
    State(api): State<Arc<Api>>,
    caller: Principal,
    req: Result<Json<CreateSuggestionRequest>, JsonRejection>,
) -> ApiResult<Suggestion> {
    let req = req?.0;
    Ok(Json(
        db::blocking(move || service::create_suggestion(&api, &caller, req)).await?,
    ))
}

#[derive(Deserialize, JsonSchema)]
pub(crate) struct SearchQuery {
    /// What to look for, in words.
    q: String,
    /// Only this project (an id from projects.list).
    project: Option<String>,
    /// Pages of archived projects are left out unless set, or unless
    /// `project` names one.
    #[serde(default)]
    include_archived: bool,
    /// How many sections to return (default 5, at most 20).
    limit: Option<usize>,
}

async fn search(
    State(api): State<Arc<Api>>,
    caller: Principal,
    q: Result<Query<SearchQuery>, QueryRejection>,
) -> ApiResult<SearchResponse> {
    let Query(q) = q?;
    Ok(Json(
        service::search(&api, &caller, &q.q, q.project, q.include_archived, q.limit).await?,
    ))
}

async fn sync_status(State(api): State<Arc<Api>>, caller: Principal) -> ApiResult<Vec<SyncStatus>> {
    Ok(Json(
        db::blocking(move || service::sync_status(&api, &caller)).await?,
    ))
}

async fn local_jobs_status(
    State(api): State<Arc<Api>>,
    caller: Principal,
) -> ApiResult<LocalJobsStatus> {
    Ok(Json(
        db::blocking(move || service::local_jobs_status(&api, &caller)).await?,
    ))
}

/// `GET /v1/openapi.json`: the operation catalog as OpenAPI 3.1. Any valid
/// token may read it.
async fn list_meetings(
    State(api): State<Arc<Api>>,
    caller: Principal,
    q: Result<Query<MeetingListQuery>, QueryRejection>,
) -> ApiResult<MeetingList> {
    let Query(q) = q?;
    let list = db::blocking(move || service::meetings::list_meetings(&api, &caller, q)).await?;
    Ok(Json(list))
}

async fn get_meeting(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(r): Path<String>,
) -> ApiResult<MeetingItem> {
    let item = db::blocking(move || service::meetings::get_meeting(&api, &caller, &r)).await?;
    Ok(Json(item))
}

async fn get_meeting_body(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(r): Path<String>,
) -> ApiResult<MeetingBody> {
    Ok(Json(
        service::meetings::get_meeting_body(&api, &caller, &r).await?,
    ))
}

async fn list_messages(
    State(api): State<Arc<Api>>,
    caller: Principal,
    q: Result<Query<MessageListQuery>, QueryRejection>,
) -> ApiResult<MessageList> {
    let Query(q) = q?;
    let list = db::blocking(move || service::messages::list_messages(&api, &caller, q)).await?;
    Ok(Json(list))
}

async fn classify_email(
    State(api): State<Arc<Api>>,
    caller: Principal,
    body: Result<Json<atrium_ai::email::Email>, JsonRejection>,
) -> ApiResult<atrium_ai::email::Decision> {
    let Json(email) = body?;
    Ok(Json(service::classify_email(&api, &caller, email).await?))
}

async fn get_message(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(r): Path<String>,
) -> ApiResult<MessageItem> {
    let item = db::blocking(move || service::messages::get_message(&api, &caller, &r)).await?;
    Ok(Json(item))
}

async fn create_meeting(
    State(api): State<Arc<Api>>,
    caller: Principal,
    body: Result<Json<CreateMeetingRequest>, JsonRejection>,
) -> ApiResult<MeetingWriteResult> {
    let Json(req) = body?;
    Ok(Json(
        service::meetings::create_meeting(&api, &caller, req).await?,
    ))
}

async fn update_meeting(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(r): Path<String>,
    body: Result<Json<UpdateMeetingRequest>, JsonRejection>,
) -> ApiResult<MeetingWriteResult> {
    let Json(req) = body?;
    Ok(Json(
        service::meetings::update_meeting(&api, &caller, &r, req).await?,
    ))
}

async fn delete_task(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(r): Path<String>,
    q: Result<Query<DeleteTaskQuery>, QueryRejection>,
) -> ApiResult<WriteResult> {
    let Query(q) = q?;
    Ok(Json(service::delete_task(&api, &caller, &r, q).await?))
}

async fn delete_meeting(
    State(api): State<Arc<Api>>,
    caller: Principal,
    Path(r): Path<String>,
    q: Result<Query<DeleteMeetingQuery>, QueryRejection>,
) -> ApiResult<MeetingWriteResult> {
    let Query(q) = q?;
    Ok(Json(
        service::meetings::delete_meeting(&api, &caller, &r, q).await?,
    ))
}

async fn calendar_status(
    State(api): State<Arc<Api>>,
    caller: Principal,
) -> ApiResult<CalendarStatus> {
    let status = db::blocking(move || service::meetings::calendar_status(&api, &caller)).await?;
    Ok(Json(status))
}

async fn openapi(_caller: Principal) -> Json<&'static serde_json::Value> {
    Json(ops::document())
}

/// `GET /v1/events`: the events of accounts the caller may read, as SSE,
/// with keep-alive comments. Ends when the hub shuts down.
async fn events(
    State(api): State<Arc<Api>>,
    caller: Principal,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiErr> {
    caller.require(&Scope::Events)?;
    let stream = futures_util::stream::unfold(
        (api.events.subscribe(), api, caller),
        |(mut sub, api, caller)| async move {
            loop {
                let event = sub.next().await?;
                if service::visible(&api, &caller, &event) {
                    let sse = Event::default()
                        .event(event.name())
                        .json_data(&event)
                        .unwrap_or_default();
                    return Some((Ok(sse), (sub, api, caller)));
                }
            }
        },
    );
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(EVENTS_KEEP_ALIVE)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Target;
    use atrium_ai::providers::MockProvider;
    use atrium_core::capture::CaptureMethod;
    use atrium_core::config::Config;
    use atrium_core::model::{ContainerRef, Identity, Person, Project, SourceRef};
    use atrium_notion::client::ClientOptions;
    use atrium_notion::{NotionClient, NotionConnector, NotionOptions};
    use atrium_store::Db;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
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
        db: Db,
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

        /// A per-client token with these scopes.
        fn token(&self, name: &str, scopes: &[&str]) -> String {
            let scopes: Vec<Scope> = scopes.iter().map(|s| s.parse().unwrap()).collect();
            self.api.tokens.create(name, &scopes, None).unwrap().token
        }

        /// A pending suggestion made through the legacy token.
        async fn suggestion(&self) -> String {
            let (_, body) = self
                .call("POST", "/v1/captures", Some(capture_body(Uuid::new_v4())))
                .await;
            body["suggestion"]["id"].as_str().unwrap().to_owned()
        }

        /// The actor in the newest audit record.
        fn audited_actor(&self) -> Value {
            let audit = self.db.recent_audit(1).unwrap();
            audit[0].detail.as_ref().unwrap()["actor"].clone()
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
                atrium_core::mapping::Mapping::from_yaml(include_str!(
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
                project_id: Some("pixengine".into()),
                key_prefix: None,
                project_field: false,
                size_field: false,
                subtask_field: false,
                dependency_field: false,
                status_field: false,
            }],
            read_only: vec![],
            discovered: vec![],
            refreshed_at: Some(Utc::now()),
        };
        hub.connector().set_directory(reg.directory());

        let ai = with_ai.then(|| Arc::new(MockProvider::fixed("ollama", guess_answer()).local()));
        let knowledge = Arc::new(crate::knowledge::Knowledge::open(db.clone(), &config).unwrap());
        let registry = Arc::new(RwLock::new(reg));
        let calendars = Arc::new(crate::calendar::Calendars::for_tests(
            hub.clone(),
            vec![],
            crate::meetings::Cache::new(db.clone()),
            atrium_store::outbox::Outbox::new(db.clone()),
            registry.clone(),
            Tz::UTC,
        ));
        let api = Arc::new(Api {
            calendars,
            hub,
            inbox: inbox::Store::new(db.clone()),
            local_jobs: crate::local_jobs::Queue::new(db.clone()),
            messages: crate::messages::Store::new(db.clone()),
            classifier: None,
            archive: crate::projects::Archive::new(db.clone()),
            handoffs: crate::handoffs::Handoffs::new(db.clone()),
            registry,
            ai: ai.clone().map(|m| {
                Arc::new(atrium_ai::Router::new(vec![
                    m as Arc<dyn atrium_ai::LlmProvider>,
                ]))
            }),
            knowledge: Some(knowledge),
            token: Some(TOKEN.into()),
            tokens: tokens::Store::new(db.clone()),
            me: Some("anton".into()),
            timezone: Tz::UTC,
            guess_timeout: Duration::from_secs(5),
            send_timeout: Duration::from_secs(10),
            tasks: crate::tasks::Cache::new(db.clone()),
            events: crate::events::Bus::default(),
            mcp_allowed_origins: Vec::new(),
        });
        Setup {
            server,
            db,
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
    async fn every_operation_in_the_catalog_is_served() {
        let s = setup(false).await;
        for op in ops::OPS {
            let uri = op
                .path
                .replace("{ref}", "notion:work:x:y")
                .replace("{id}", &Uuid::new_v4().to_string());
            let method = match op.method {
                ops::Method::Get => "GET",
                ops::Method::Post => "POST",
                ops::Method::Patch => "PATCH",
                ops::Method::Delete => "DELETE",
            };
            let req = Request::builder()
                .method(method)
                .uri(&uri)
                .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
                .body(Body::empty())
                .unwrap();
            // Status only: the event stream never ends.
            let res = s.app().oneshot(req).await.unwrap();
            let status = res.status();
            assert_ne!(status, StatusCode::METHOD_NOT_ALLOWED, "{}", op.id);
            // A handler's 404 (unknown task) is JSON; an unrouted path is not.
            let json = res
                .headers()
                .get(header::CONTENT_TYPE)
                .is_some_and(|v| v.as_bytes().starts_with(b"application/json"));
            assert!(
                status != StatusCode::NOT_FOUND || json,
                "{} is not routed",
                op.id
            );
        }
    }

    #[tokio::test]
    async fn any_token_may_read_the_openapi_document() {
        let s = setup(false).await;
        let token = s.token("narrow", &["events"]);
        let (status, doc) = call(s.app(), "GET", "/v1/openapi.json", Some(&token), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(doc["openapi"], "3.1.0");
        assert_eq!(
            doc["paths"]["/v1/tasks"]["post"]["operationId"],
            "tasks.create"
        );
        let (status, _) = call(s.app(), "GET", "/v1/openapi.json", None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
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
        let Action::CreateTask(draft) = &res.suggestion.action else {
            panic!("a capture creates a task");
        };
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
        // The legacy token is recorded as the actor.
        assert_eq!(s.audited_actor(), tokens::LEGACY_PRINCIPAL);
    }

    #[tokio::test]
    async fn scopes_decide_which_routes_a_token_may_use() {
        let s = setup(false).await;
        let id = s.suggestion().await;
        let edge = s.token("edge", &["capture"]);
        let (status, _) = call(s.app(), "GET", "/v1/form-options", Some(&edge), None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = call(
            s.app(),
            "POST",
            "/v1/captures",
            Some(&edge),
            Some(capture_body(Uuid::new_v4())),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        for (method, uri) in [
            ("GET", "/v1/suggestions".to_owned()),
            ("GET", format!("/v1/suggestions/{id}")),
            ("POST", format!("/v1/suggestions/{id}/dismiss")),
        ] {
            let (status, body) = call(s.app(), method, &uri, Some(&edge), None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
            assert_eq!(
                body["error"],
                "token \"edge\" lacks the scope suggestions:review"
            );
        }

        // The capture has no database: only a token that can read every
        // account may review it.
        let review = s.token("review", &["suggestions:review", "tasks:read"]);
        let (status, _) = call(s.app(), "GET", "/v1/form-options", Some(&review), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, body) = call(
            s.app(),
            "POST",
            &format!("/v1/suggestions/{id}/dismiss"),
            Some(&review),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "dismissed");
        let id: Uuid = id.parse().unwrap();
        assert_eq!(
            s.api.inbox.decided_by(id).unwrap().as_deref(),
            Some("review")
        );

        // Revocation takes effect on the next request; unknown tokens are 401.
        assert!(s.api.tokens.revoke("edge").unwrap());
        let (status, _) = call(s.app(), "GET", "/v1/form-options", Some(&edge), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let unknown = format!("lh_{}", "A".repeat(43));
        let (status, _) = call(s.app(), "GET", "/v1/form-options", Some(&unknown), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn accept_needs_write_access_to_the_target_account() {
        let s = setup(false).await;
        let id = s.suggestion().await;
        let uri = format!("/v1/suggestions/{id}/accept");
        let accept = json!(AcceptRequest {
            draft: TaskDraft {
                title: "Profile the shader cache".into(),
                target: Some(s.target.clone()),
                status: Some(TaskStatus::Todo),
                ..TaskDraft::default()
            }
        });
        for (name, scopes) in [
            ("no-write", &["suggestions:review"][..]),
            ("read-only", &["suggestions:review", "tasks:read:work"]),
            ("elsewhere", &["suggestions:review", "tasks:write:personal"]),
            ("no-review", &["tasks:write:work"]),
        ] {
            let token = s.token(name, scopes);
            let (status, body) =
                call(s.app(), "POST", &uri, Some(&token), Some(accept.clone())).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{name}: {body}");
        }
        let (_, body) = call(
            s.app(),
            "POST",
            &uri,
            Some(&s.token("x", &["suggestions:review"])),
            Some(accept.clone()),
        )
        .await;
        assert_eq!(
            body["error"],
            "token \"x\" lacks the scope tasks:write:work"
        );
        assert_eq!(s.pages_created().await, 0);
        assert!(s.api.hub.outbox().counts().unwrap().is_empty());

        let hermes = s.token(
            "hermes",
            &["suggestions:review", "tasks:read", "tasks:write:work"],
        );
        let (status, body) = call(s.app(), "POST", &uri, Some(&hermes), Some(accept)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["status"], "sent");
        assert_eq!(s.pages_created().await, 1);
        assert_eq!(s.audited_actor(), "hermes");
        let id: Uuid = id.parse().unwrap();
        assert_eq!(
            s.api.inbox.decided_by(id).unwrap().as_deref(),
            Some("hermes")
        );
    }

    #[tokio::test]
    async fn without_any_token_every_request_is_refused() {
        let s = setup(false).await;
        let api = Arc::new(Api {
            calendars: s.api.calendars.clone(),
            hub: s.api.hub.clone(),
            inbox: s.api.inbox.clone(),
            local_jobs: s.api.local_jobs.clone(),
            messages: s.api.messages.clone(),
            classifier: s.api.classifier.clone(),
            archive: s.api.archive.clone(),
            handoffs: s.api.handoffs.clone(),
            registry: s.api.registry.clone(),
            ai: None,
            knowledge: None,
            token: None,
            tokens: s.api.tokens.clone(),
            me: None,
            timezone: Tz::UTC,
            guess_timeout: Duration::from_secs(5),
            send_timeout: Duration::from_secs(10),
            tasks: s.api.tasks.clone(),
            events: s.api.events.clone(),
            mcp_allowed_origins: Vec::new(),
        });
        for token in [None, Some(TOKEN), Some("")] {
            let (status, _) =
                call(routes(api.clone()), "GET", "/v1/form-options", token, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{token:?}");
        }
    }

    #[tokio::test]
    async fn cli_writes_are_audited_as_cli() {
        let s = setup(false).await;
        let write = notion::Write::Create {
            draft: TaskDraft {
                title: "From the terminal".into(),
                target: Some(s.target.clone()),
                status: Some(TaskStatus::Todo),
                ..TaskDraft::default()
            },
        };
        s.api
            .hub
            .queue("work", "task.create", &write, "cli:test", tokens::CLI_ACTOR)
            .unwrap();
        let flush = s.api.hub.flush("work").await;
        assert!(flush.refused.is_none());
        assert!(matches!(flush.reports[0].sent, Sent::Done(_)));
        assert_eq!(s.audited_actor(), "cli");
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
            atrium_ai::jobs::guess_task_properties::TEMPLATE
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
        let Action::CreateTask(draft) = &res.suggestion.action else {
            panic!("a capture creates a task");
        };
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
    async fn mcp_refuses_every_origin_by_default() {
        let s = setup(false).await;
        let req = |origin: Option<&str>| {
            let mut req = Request::post("/mcp")
                .header(header::HOST, "hermes-live:7410")
                .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT, "application/json, text/event-stream")
                .header("mcp-protocol-version", "2025-06-18");
            if let Some(o) = origin {
                req = req.header(header::ORIGIN, o);
            }
            let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} });
            req.body(Body::from(body.to_string())).unwrap()
        };
        let res = s
            .app()
            .oneshot(req(Some("http://localhost:3000")))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        let res = s.app().oneshot(req(None)).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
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
