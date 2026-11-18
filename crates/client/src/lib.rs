//! A typed client for the hub's `/v1` API ([`atrium_core::api`]), shared by
//! every Rust client: the edge app and the `atrium` CLI.
//!
//! Each operation of the hub's catalog (`GET /v1/openapi.json`, ADR 0012)
//! that a client needs has a method here. [`HubClient::request`] calls any
//! route by method and path, so a client can also reach operations this
//! crate does not wrap yet.

use std::time::Duration;

use atrium_core::api::{
    AcceptRequest, AcceptResponse, ApiError, CalendarStatus, CaptureRequest, CaptureResponse,
    CreateMeetingRequest, CreateSuggestionRequest, CreateTaskRequest, DatabaseInfo,
    DeleteMeetingQuery, DeleteTaskQuery, FinishHandoffJob, FormOptions, HandoffJob,
    HandoffJobRequest, HandoffJobs, HandoffMachine, HandoffRequest, HubEvent, LlmInput,
    LlmInputRequest, MachineReport, MachinesResponse, MeetingItem, MeetingList, MeetingListQuery,
    MeetingWriteResult, ProjectInfo, ProjectsQuery, ProjectsResponse, SearchResponse, TaskBody,
    TaskItem, TaskList, TaskListQuery, TaskReview, TaskReviewQuery, TodayResponse,
    UpdateMeetingRequest, UpdateProjectRequest, UpdateTaskRequest, WriteResult,
};
use atrium_core::capture::CapturePayload;
use atrium_core::inbox::{
    AcceptItemRequest, AddInboxItemRequest, CompleteItemRequest, FeedbackRequest, InboxDecision,
    InboxHandoffRequest, InboxItem, InboxListQuery, PushNoteRequest, ReturnItemRequest,
    SkipEmailRequest, SkippedEmail, SkippedQuery, SnoozeRequest,
};
use atrium_core::knowledge::{
    AppendKnowledgeRequest, CreateKnowledgeRequest, DeleteKnowledgeQuery, KnowledgeBody,
    KnowledgeDocument, KnowledgeDocumentList, KnowledgeFilter, KnowledgeKind, KnowledgeListQuery,
    KnowledgeRefreshReport, KnowledgeSearchQuery, KnowledgeSourceList, KnowledgeWriteResult,
    MoveKnowledgeRequest, RefreshKnowledgeRequest, UpdateKnowledgeRequest,
};
use atrium_core::model::TaskDraft;
use atrium_core::suggestion::{Suggestion, SuggestionStatus};
use reqwest::{Method, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The hub could not be reached (offline, tailnet down, timeout).
    #[error("the hub is unreachable: {0}")]
    Unreachable(String),
    /// The hub answered with an error.
    #[error("the hub refused ({status}): {message}")]
    Api { status: u16, message: String },
}

impl ClientError {
    pub fn is_unreachable(&self) -> bool {
        matches!(self, Self::Unreachable(_))
    }

    /// The request itself is wrong (4xx); retrying it will not help.
    pub fn is_rejected(&self) -> bool {
        matches!(self, Self::Api { status, .. } if (400..500).contains(status))
    }
}

pub type Result<T, E = ClientError> = std::result::Result<T, E>;

/// Percent-encodes one path segment (a task ref, an id).
pub fn segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~:@".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A [`KnowledgeFilter`] as query pairs; `source` and `where` repeat.
fn filter_pairs(f: &KnowledgeFilter, out: &mut Vec<(&'static str, String)>) {
    let one = [
        ("project", &f.project),
        ("under", &f.under),
        ("parent", &f.parent),
        ("database", &f.database),
    ];
    for (k, v) in one {
        if let Some(v) = v {
            out.push((k, v.clone()));
        }
    }
    out.extend(f.source.iter().map(|s| ("source", s.clone())));
    out.extend(f.where_.iter().map(|w| ("where", w.clone())));
    if let Some(k) = f.kind {
        let k = match k {
            KnowledgeKind::Page => "page",
            KnowledgeKind::Row => "row",
        };
        out.push(("kind", k.into()));
    }
    if f.top_level {
        out.push(("top_level", "true".into()));
    }
    if f.include_archived {
        out.push(("include_archived", "true".into()));
    }
}

#[derive(Clone)]
pub struct HubClient {
    base: String,
    token: String,
    http: reqwest::Client,
    /// For the event stream, which must not time out.
    stream_http: reqwest::Client,
}

impl HubClient {
    /// `base` is e.g. `http://hermes-live:7410`. `timeout` covers one
    /// request; a capture waits for the AI's guesses, so keep it generous.
    pub fn new(base: &str, token: &str, timeout: Duration) -> Self {
        Self::with_agent(
            base,
            token,
            timeout,
            concat!("atrium-client/", env!("CARGO_PKG_VERSION")),
        )
    }

    /// Like [`HubClient::new`], sending `agent` as the User-Agent.
    pub fn with_agent(base: &str, token: &str, timeout: Duration, agent: &str) -> Self {
        let builder = || {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .user_agent(agent)
        };
        Self {
            base: base.trim_end_matches('/').to_owned(),
            token: token.to_owned(),
            http: builder().timeout(timeout).build().expect("reqwest client"),
            stream_http: builder().build().expect("reqwest client"),
        }
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> Result<reqwest::Response> {
        let res = req
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| ClientError::Unreachable(e.to_string()))?;
        let status = res.status();
        if status.is_success() {
            return Ok(res);
        }
        // A proxy or a restarting hub answers 502/503: treat as unreachable.
        if matches!(
            status,
            StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT
        ) {
            return Err(ClientError::Unreachable(format!("hub answered {status}")));
        }
        let message = res
            .json::<ApiError>()
            .await
            .map(|e| e.error)
            .unwrap_or_else(|_| status.to_string());
        Err(ClientError::Api {
            status: status.as_u16(),
            message,
        })
    }

    async fn call<Q: Serialize, B: Serialize, T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query: Option<&Q>,
        body: Option<&B>,
    ) -> Result<T> {
        let mut req = self.http.request(method, format!("{}{path}", self.base));
        if let Some(q) = query {
            req = req.query(q);
        }
        if let Some(b) = body {
            req = req.json(b);
        }
        self.send(req)
            .await?
            .json()
            .await
            .map_err(|e| ClientError::Unreachable(format!("bad response: {e}")))
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.call::<(), (), _>(Method::GET, path, None, None).await
    }

    async fn post<B: Serialize, T: DeserializeOwned>(&self, path: &str, body: &B) -> Result<T> {
        self.call::<(), _, _>(Method::POST, path, None, Some(body))
            .await
    }

    /// Any route: `path` may carry a query string, `body` is sent as JSON.
    pub async fn request(&self, method: Method, path: &str, body: Option<&Value>) -> Result<Value> {
        self.call::<(), _, _>(method, path, None, body).await
    }

    pub async fn health(&self) -> Result<()> {
        self.get::<Value>("/health").await.map(|_| ())
    }

    /// `openapi.get`: every operation the hub offers, as OpenAPI 3.1.
    pub async fn openapi(&self) -> Result<Value> {
        self.get("/v1/openapi.json").await
    }

    // ---- Tasks and projects ----

    /// `tasks.today`
    pub async fn today(&self) -> Result<TodayResponse> {
        self.get("/v1/today").await
    }

    /// `tasks.list`
    pub async fn list_tasks(&self, q: &TaskListQuery) -> Result<TaskList> {
        self.call::<_, (), _>(Method::GET, "/v1/tasks", Some(q), None)
            .await
    }

    /// `tasks.review`
    pub async fn review_tasks(&self, q: &TaskReviewQuery) -> Result<TaskReview> {
        self.call::<_, (), _>(Method::GET, "/v1/tasks/review", Some(q), None)
            .await
    }

    /// `tasks.get`
    pub async fn get_task(&self, task_ref: &str) -> Result<TaskItem> {
        self.get(&format!("/v1/tasks/{}", segment(task_ref))).await
    }

    /// `tasks.body`
    pub async fn task_body(&self, task_ref: &str) -> Result<TaskBody> {
        self.get(&format!("/v1/tasks/{}/body", segment(task_ref)))
            .await
    }

    /// `databases.get`
    pub async fn database(&self, db_ref: &str) -> Result<DatabaseInfo> {
        self.get(&format!("/v1/databases/{}", segment(db_ref)))
            .await
    }

    /// `tasks.create`
    pub async fn create_task(&self, req: &CreateTaskRequest) -> Result<WriteResult> {
        self.post("/v1/tasks", req).await
    }

    /// `tasks.update`
    pub async fn update_task(
        &self,
        task_ref: &str,
        req: &UpdateTaskRequest,
    ) -> Result<WriteResult> {
        let path = format!("/v1/tasks/{}", segment(task_ref));
        self.call::<(), _, _>(Method::PATCH, &path, None, Some(req))
            .await
    }

    /// `tasks.delete`: the task goes to Notion's trash.
    pub async fn delete_task(&self, task_ref: &str, q: &DeleteTaskQuery) -> Result<WriteResult> {
        let path = format!("/v1/tasks/{}", segment(task_ref));
        self.call::<_, (), _>(Method::DELETE, &path, Some(q), None)
            .await
    }

    /// `projects.list`, without archived projects.
    pub async fn projects(&self) -> Result<ProjectsResponse> {
        self.get("/v1/projects").await
    }

    /// `projects.list` with its query (`include_archived`).
    pub async fn list_projects(&self, q: &ProjectsQuery) -> Result<ProjectsResponse> {
        self.call::<_, (), _>(Method::GET, "/v1/projects", Some(q), None)
            .await
    }

    /// `projects.update`: archive or restore a project.
    pub async fn update_project(
        &self,
        project: &str,
        req: &UpdateProjectRequest,
    ) -> Result<ProjectInfo> {
        let path = format!("/v1/projects/{}", segment(project));
        self.call::<(), _, _>(Method::PATCH, &path, None, Some(req))
            .await
    }

    /// `tasks.handoff`: records the agent thread a task was handed off to.
    pub async fn handoff_task(&self, task_ref: &str, req: &HandoffRequest) -> Result<TaskItem> {
        let path = format!("/v1/tasks/{}/handoff", segment(task_ref));
        self.call::<(), _, _>(Method::POST, &path, None, Some(req))
            .await
    }

    /// `tasks.handoff.request`: asks a machine to hand the task off.
    pub async fn request_handoff(
        &self,
        task_ref: &str,
        req: &HandoffJobRequest,
    ) -> Result<HandoffJob> {
        let path = format!("/v1/tasks/{}/handoff/request", segment(task_ref));
        self.post(&path, req).await
    }

    /// `handoff.machines`: the machines that can start hand-offs.
    pub async fn handoff_machines(&self) -> Result<MachinesResponse> {
        self.get("/v1/handoff/machines").await
    }

    /// `handoff.machines.report`: this machine reports itself.
    pub async fn report_machine(&self, id: &str, r: &MachineReport) -> Result<HandoffMachine> {
        self.post(&format!("/v1/handoff/machines/{}", segment(id)), r)
            .await
    }

    /// `handoff.jobs.pending`: the jobs waiting for a machine.
    pub async fn pending_handoffs(&self, machine: &str) -> Result<HandoffJobs> {
        self.get(&format!("/v1/handoff/machines/{}/jobs", segment(machine)))
            .await
    }

    /// `handoff.jobs.get`.
    pub async fn handoff_job(&self, id: i64) -> Result<HandoffJob> {
        self.get(&format!("/v1/handoff/jobs/{id}")).await
    }

    /// `handoff.jobs.claim`.
    pub async fn claim_handoff(&self, id: i64) -> Result<HandoffJob> {
        self.call::<(), (), _>(
            Method::POST,
            &format!("/v1/handoff/jobs/{id}/claim"),
            None,
            None,
        )
        .await
    }

    /// `handoff.jobs.finish`.
    pub async fn finish_handoff(&self, id: i64, req: &FinishHandoffJob) -> Result<HandoffJob> {
        self.post(&format!("/v1/handoff/jobs/{id}/finish"), req)
            .await
    }

    /// `knowledge.search`; pages of archived projects only with
    /// `include_archived` or their `project`.
    pub async fn search(
        &self,
        q: &str,
        project: Option<&str>,
        include_archived: bool,
        limit: Option<usize>,
    ) -> Result<SearchResponse> {
        #[derive(Serialize)]
        struct Query<'a> {
            q: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            project: Option<&'a str>,
            #[serde(skip_serializing_if = "std::ops::Not::not")]
            include_archived: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            limit: Option<usize>,
        }
        let query = Query {
            q,
            project,
            include_archived,
            limit,
        };
        self.call::<_, (), _>(Method::GET, "/v1/search", Some(&query), None)
            .await
    }

    /// `knowledge.search` with filters (ADR 0040).
    pub async fn search_knowledge(&self, q: &KnowledgeSearchQuery) -> Result<SearchResponse> {
        let mut pairs = vec![("q", q.q.clone())];
        filter_pairs(&q.filter, &mut pairs);
        if let Some(l) = q.limit {
            pairs.push(("limit", l.to_string()));
        }
        self.call::<_, (), _>(Method::GET, "/v1/search", Some(&pairs), None)
            .await
    }

    /// `knowledge.list`
    pub async fn list_knowledge(&self, q: &KnowledgeListQuery) -> Result<KnowledgeDocumentList> {
        let mut pairs = Vec::new();
        filter_pairs(&q.filter, &mut pairs);
        if let Some(o) = q.offset {
            pairs.push(("offset", o.to_string()));
        }
        if let Some(l) = q.limit {
            pairs.push(("limit", l.to_string()));
        }
        self.call::<_, (), _>(Method::GET, "/v1/knowledge/documents", Some(&pairs), None)
            .await
    }

    /// `knowledge.get`: by document id, Notion URL or page id.
    pub async fn get_knowledge(
        &self,
        document: &str,
        section: Option<&str>,
    ) -> Result<KnowledgeDocument> {
        let pairs: Vec<(&str, &str)> = section.map(|s| ("section", s)).into_iter().collect();
        self.call::<_, (), _>(
            Method::GET,
            &format!("/v1/knowledge/documents/{}", segment(document)),
            Some(&pairs),
            None,
        )
        .await
    }

    /// `knowledge.sources`
    pub async fn knowledge_sources(&self) -> Result<KnowledgeSourceList> {
        self.get("/v1/knowledge/sources").await
    }

    /// `knowledge.refresh`
    pub async fn refresh_knowledge(
        &self,
        req: &RefreshKnowledgeRequest,
    ) -> Result<KnowledgeRefreshReport> {
        self.post("/v1/knowledge/refresh", req).await
    }

    // ---- Knowledge writes (safe: create, append; risky: update, move;
    // destructive: delete) ----

    fn knowledge_path(document: &str, rest: &str) -> String {
        format!("/v1/knowledge/documents/{}{rest}", segment(document.trim()))
    }

    /// `knowledge.body`: a document's body for editing, with its version.
    pub async fn knowledge_body(&self, document: &str) -> Result<KnowledgeBody> {
        self.get(&Self::knowledge_path(document, "/body")).await
    }

    /// `knowledge.create`
    pub async fn create_knowledge(
        &self,
        req: &CreateKnowledgeRequest,
    ) -> Result<KnowledgeWriteResult> {
        self.post("/v1/knowledge/documents", req).await
    }

    /// `knowledge.append`
    pub async fn append_knowledge(
        &self,
        document: &str,
        req: &AppendKnowledgeRequest,
    ) -> Result<KnowledgeWriteResult> {
        self.post(&Self::knowledge_path(document, "/append"), req)
            .await
    }

    /// `knowledge.update`
    pub async fn update_knowledge(
        &self,
        document: &str,
        req: &UpdateKnowledgeRequest,
    ) -> Result<KnowledgeWriteResult> {
        let path = Self::knowledge_path(document, "");
        self.call::<(), _, _>(Method::PATCH, &path, None, Some(req))
            .await
    }

    /// `knowledge.move`
    pub async fn move_knowledge(
        &self,
        document: &str,
        req: &MoveKnowledgeRequest,
    ) -> Result<KnowledgeWriteResult> {
        self.post(&Self::knowledge_path(document, "/move"), req)
            .await
    }

    /// `knowledge.delete`: one document to Notion's trash.
    pub async fn delete_knowledge(
        &self,
        document: &str,
        q: &DeleteKnowledgeQuery,
    ) -> Result<KnowledgeWriteResult> {
        let path = Self::knowledge_path(document, "");
        self.call::<_, (), _>(Method::DELETE, &path, Some(q), None)
            .await
    }

    // ---- Meetings (calendar entries) ----

    /// `meetings.list`
    pub async fn list_meetings(&self, q: &MeetingListQuery) -> Result<MeetingList> {
        self.call::<_, (), _>(Method::GET, "/v1/meetings", Some(q), None)
            .await
    }

    /// `meetings.get`
    pub async fn get_meeting(&self, meeting_ref: &str) -> Result<MeetingItem> {
        self.get(&format!("/v1/meetings/{}", segment(meeting_ref)))
            .await
    }

    /// `meetings.create`
    pub async fn create_meeting(&self, req: &CreateMeetingRequest) -> Result<MeetingWriteResult> {
        self.post("/v1/meetings", req).await
    }

    /// `meetings.update`
    pub async fn update_meeting(
        &self,
        meeting_ref: &str,
        req: &UpdateMeetingRequest,
    ) -> Result<MeetingWriteResult> {
        let path = format!("/v1/meetings/{}", segment(meeting_ref));
        self.call::<(), _, _>(Method::PATCH, &path, None, Some(req))
            .await
    }

    /// `meetings.delete`
    pub async fn delete_meeting(
        &self,
        meeting_ref: &str,
        idempotency_key: Option<&str>,
    ) -> Result<MeetingWriteResult> {
        let path = format!("/v1/meetings/{}", segment(meeting_ref));
        let q = DeleteMeetingQuery {
            idempotency_key: idempotency_key.map(str::to_owned),
        };
        self.call::<_, (), _>(Method::DELETE, &path, Some(&q), None)
            .await
    }

    /// `calendar.status`
    pub async fn calendar_status(&self) -> Result<CalendarStatus> {
        self.get("/v1/calendar-status").await
    }

    /// `sync.status` (diagnostics; its shape belongs to the hub).
    pub async fn sync_status(&self) -> Result<Value> {
        self.get("/v1/sync-status").await
    }

    // ---- The Inbox (ADR 0030) ----

    /// `inbox.list`
    pub async fn inbox(&self, q: &InboxListQuery) -> Result<Vec<InboxItem>> {
        self.call::<_, (), _>(Method::GET, "/v1/inbox", Some(q), None)
            .await
    }

    /// `inbox.get`
    pub async fn inbox_item(&self, id: Uuid) -> Result<InboxItem> {
        self.get(&format!("/v1/inbox/{id}")).await
    }

    /// `inbox.add`
    pub async fn add_inbox_item(&self, req: &AddInboxItemRequest) -> Result<InboxItem> {
        self.post("/v1/inbox", req).await
    }

    /// `inbox.accept`
    pub async fn accept_item(&self, id: Uuid, req: &AcceptItemRequest) -> Result<InboxDecision> {
        self.post(&format!("/v1/inbox/{id}/accept"), req).await
    }

    /// `inbox.complete`
    pub async fn complete_item(
        &self,
        id: Uuid,
        req: &CompleteItemRequest,
    ) -> Result<InboxDecision> {
        self.post(&format!("/v1/inbox/{id}/complete"), req).await
    }

    /// `inbox.dismiss`
    pub async fn dismiss_item(&self, id: Uuid) -> Result<InboxItem> {
        self.call::<(), (), _>(Method::POST, &format!("/v1/inbox/{id}/dismiss"), None, None)
            .await
    }

    /// `messages.get`: one email with its body while it is kept.
    pub async fn message(&self, message_ref: &str) -> Result<atrium_core::api::MessageItem> {
        self.get(&format!("/v1/messages/{}", segment(message_ref)))
            .await
    }

    /// `inbox.feedback`
    pub async fn feedback_item(&self, id: Uuid, req: &FeedbackRequest) -> Result<InboxItem> {
        self.post(&format!("/v1/inbox/{id}/feedback"), req).await
    }

    /// `inbox.snooze`
    pub async fn snooze_item(&self, id: Uuid, req: &SnoozeRequest) -> Result<InboxItem> {
        self.post(&format!("/v1/inbox/{id}/snooze"), req).await
    }

    /// `inbox.handoff`
    pub async fn handoff_item(&self, id: Uuid, req: &InboxHandoffRequest) -> Result<InboxItem> {
        self.post(&format!("/v1/inbox/{id}/handoff"), req).await
    }

    /// `inbox.handoff.request`: another machine starts the thread.
    pub async fn request_item_handoff(
        &self,
        id: Uuid,
        req: &HandoffJobRequest,
    ) -> Result<HandoffJob> {
        self.post(&format!("/v1/inbox/{id}/handoff/request"), req)
            .await
    }

    /// `inbox.return`
    pub async fn return_item(&self, id: Uuid, req: &ReturnItemRequest) -> Result<InboxItem> {
        self.post(&format!("/v1/inbox/{id}/return"), req).await
    }

    /// `inbox.push_note`
    pub async fn push_note(&self, id: Uuid, req: &PushNoteRequest) -> Result<InboxItem> {
        self.post(&format!("/v1/inbox/{id}/push"), req).await
    }

    /// `inbox.process_note`: records the thread an agent processes it in.
    pub async fn process_note(&self, id: Uuid, req: &InboxHandoffRequest) -> Result<InboxItem> {
        self.post(&format!("/v1/inbox/{id}/process"), req).await
    }

    /// `inbox.skipped`
    pub async fn skipped(&self, q: &SkippedQuery) -> Result<Vec<SkippedEmail>> {
        self.call::<_, (), _>(Method::GET, "/v1/inbox/skipped", Some(q), None)
            .await
    }

    /// `inbox.skip`
    pub async fn skip_email(&self, req: &SkipEmailRequest) -> Result<SkippedEmail> {
        self.post("/v1/inbox/skipped", req).await
    }

    /// `inbox.promote`
    pub async fn promote_skipped(&self, id: i64) -> Result<InboxItem> {
        self.call::<(), (), _>(
            Method::POST,
            &format!("/v1/inbox/skipped/{id}/promote"),
            None,
            None,
        )
        .await
    }

    // ---- Suggestions and capture ----

    /// `suggestions.create`
    pub async fn create_suggestion(&self, req: &CreateSuggestionRequest) -> Result<Suggestion> {
        self.post("/v1/suggestions", req).await
    }

    /// `suggestions.list`
    pub async fn suggestions(
        &self,
        status: SuggestionStatus,
        limit: Option<usize>,
    ) -> Result<Vec<Suggestion>> {
        #[derive(Serialize)]
        struct Query {
            status: SuggestionStatus,
            #[serde(skip_serializing_if = "Option::is_none")]
            limit: Option<usize>,
        }
        let query = Query { status, limit };
        self.call::<_, (), _>(Method::GET, "/v1/suggestions", Some(&query), None)
            .await
    }

    /// Pending suggestions (`suggestions.list`).
    pub async fn pending(&self) -> Result<Vec<Suggestion>> {
        self.suggestions(SuggestionStatus::Pending, None).await
    }

    /// `suggestions.get`
    pub async fn get_suggestion(&self, id: Uuid) -> Result<Suggestion> {
        self.get(&format!("/v1/suggestions/{id}")).await
    }

    /// `suggestions.accept`
    pub async fn accept(&self, suggestion: Uuid, draft: &TaskDraft) -> Result<AcceptResponse> {
        let body = AcceptRequest {
            draft: draft.clone(),
        };
        self.post(&format!("/v1/suggestions/{suggestion}/accept"), &body)
            .await
    }

    /// `suggestions.dismiss`
    pub async fn dismiss(&self, suggestion: Uuid) -> Result<Suggestion> {
        self.call::<(), (), _>(
            Method::POST,
            &format!("/v1/suggestions/{suggestion}/dismiss"),
            None,
            None,
        )
        .await
    }

    /// `form_options.get`
    pub async fn form_options(&self) -> Result<FormOptions> {
        self.get("/v1/form-options").await
    }

    /// `captures.create`
    pub async fn capture(
        &self,
        client_id: Uuid,
        capture: &CapturePayload,
    ) -> Result<CaptureResponse> {
        let body = CaptureRequest {
            client_id,
            capture: capture.clone(),
        };
        self.post("/v1/captures", &body).await
    }

    /// `debug.llm_input`: what the model would get for `capture` (no
    /// suggestion is made).
    pub async fn llm_input(&self, capture: &CapturePayload) -> Result<LlmInput> {
        let body = LlmInputRequest {
            capture: capture.clone(),
        };
        self.post("/v1/debug/llm-input", &body).await
    }

    // ---- Events ----

    /// `events.stream`: live events until the hub closes the stream.
    pub async fn events(&self) -> Result<Events> {
        let req = self
            .stream_http
            .get(format!("{}/v1/events", self.base))
            .header("accept", "text/event-stream");
        Ok(Events {
            res: self.send(req).await?,
            buf: String::new(),
        })
    }
}

/// Whether `text` is a well-formed event whose `type` this build does not
/// know.
fn is_unknown_event(text: &str) -> bool {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    let Some(t) = v.get("type").and_then(Value::as_str) else {
        return false;
    };
    let probe = serde_json::json!({ "type": t });
    // Known types fail here only for missing fields, with a different message.
    serde_json::from_value::<HubEvent>(probe)
        .err()
        .is_some_and(|e| e.to_string().contains("unknown variant"))
}

/// The open event stream of [`HubClient::events`].
pub struct Events {
    res: reqwest::Response,
    buf: String,
}

impl Events {
    /// The next event; None once the stream has ended.
    pub async fn next(&mut self) -> Option<Result<HubEvent>> {
        loop {
            // One SSE message ends with a blank line.
            if let Some(end) = self.buf.find("\n\n") {
                let message: String = self.buf.drain(..end + 2).collect();
                let data: Vec<&str> = message
                    .lines()
                    .filter_map(|l| l.strip_prefix("data:"))
                    .map(str::trim_start)
                    .collect();
                if data.is_empty() {
                    continue; // a keep-alive comment
                }
                let text = data.join("\n");
                match serde_json::from_str(&text) {
                    Ok(e) => return Some(Ok(e)),
                    // A newer hub may send event types this build does not
                    // know: skip them rather than drop the stream.
                    Err(_) if is_unknown_event(&text) => continue,
                    Err(e) => {
                        return Some(Err(ClientError::Unreachable(format!("bad event: {e}"))));
                    }
                }
            }
            match self.res.chunk().await {
                Ok(Some(bytes)) => self
                    .buf
                    .push_str(&String::from_utf8_lossy(&bytes).replace("\r\n", "\n")),
                Ok(None) => return None,
                Err(e) => return Some(Err(ClientError::Unreachable(e.to_string()))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn refs_are_encoded_as_one_segment() {
        assert_eq!(segment("notion:work:d5-1:c0-2"), "notion:work:d5-1:c0-2");
        assert_eq!(segment("a/b?c#d e"), "a%2Fb%3Fc%23d%20e");
    }

    #[tokio::test]
    async fn sends_the_token_and_the_query() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/tasks"))
            .and(header("authorization", "Bearer t0k"))
            .and(query_param("project", "pixengine"))
            .and(query_param("include_done", "true"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "tasks": [], "truncated": false })),
            )
            .mount(&server)
            .await;
        let client = HubClient::new(&server.uri(), "t0k", Duration::from_secs(5));
        let q = TaskListQuery {
            project: Some("pixengine".into()),
            include_done: true,
            ..TaskListQuery::default()
        };
        let list = client.list_tasks(&q).await.unwrap();
        assert!(list.tasks.is_empty() && !list.truncated);
    }

    #[tokio::test]
    async fn knowledge_filters_repeat_where_and_source() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/knowledge/documents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "documents": [], "total": 0, "next_offset": null, "truncated": false
            })))
            .mount(&server)
            .await;
        let client = HubClient::new(&server.uri(), "t", Duration::from_secs(5));
        let q = KnowledgeListQuery {
            filter: KnowledgeFilter {
                source: vec!["Decisions".into()],
                where_: vec!["Status=Accepted".into(), "Tags=hosting & cost".into()],
                kind: Some(KnowledgeKind::Row),
                ..KnowledgeFilter::default()
            },
            limit: Some(10),
            ..KnowledgeListQuery::default()
        };
        let list = client.list_knowledge(&q).await.unwrap();
        assert_eq!(list.total, 0);
        let reqs = server.received_requests().await.unwrap();
        let pairs: Vec<(String, String)> = reqs[0]
            .url
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        let want = [
            ("source", "Decisions"),
            ("where", "Status=Accepted"),
            ("where", "Tags=hosting & cost"),
            ("kind", "row"),
            ("limit", "10"),
        ];
        assert_eq!(
            pairs,
            want.map(|(k, v)| (k.to_owned(), v.to_owned())).to_vec()
        );
    }

    #[tokio::test]
    async fn errors_carry_the_hubs_message() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .respond_with(
                ResponseTemplate::new(409)
                    .set_body_json(serde_json::json!({ "error": "account is read-only" })),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let client = HubClient::new(&server.uri(), "t", Duration::from_secs(5));
        let err = client
            .update_task("notion:work:x:y", &UpdateTaskRequest::default())
            .await
            .unwrap_err();
        assert!(err.is_rejected());
        assert!(err.to_string().contains("read-only"), "{err}");
        assert!(client.today().await.unwrap_err().is_unreachable());
    }

    #[tokio::test]
    async fn reads_events_and_skips_keep_alives() {
        let server = MockServer::start().await;
        let body = ": keep-alive\n\n\
                    event: task.changed\ndata: {\"type\":\"task.changed\",\"account\":\"work\",\"database\":\"notion:work:x\",\"task\":null}\n\n\
                    event: later.thing\ndata: {\"type\":\"later.thing\",\"account\":\"work\"}\n\n\
                    event: resync\ndata: {\"type\":\"resync\"}\n\n";
        Mock::given(method("GET"))
            .and(path("/v1/events"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
            .mount(&server)
            .await;
        let client = HubClient::new(&server.uri(), "t", Duration::from_secs(5));
        let mut events = client.events().await.unwrap();
        let first = events.next().await.unwrap().unwrap();
        assert_eq!(first.name(), "task.changed");
        // An event type from a newer hub is skipped.
        assert_eq!(events.next().await.unwrap().unwrap(), HubEvent::Resync);
        assert!(events.next().await.is_none());
    }
}
