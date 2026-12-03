//! Request and response bodies of the hub's HTTP API (`/v1/...`), shared by
//! the hub and its clients (the edge app, later the dashboard).
//!
//! Every `/v1` route needs `Authorization: Bearer <token>`. The complete,
//! generated description of every route, with scopes and JSON Schemas, is
//! the hub's `GET /v1/openapi.json` (from its operation catalog, ADR 0012;
//! a copy is `docs/api/openapi.json`). With the `schema` feature these
//! types derive `schemars::JsonSchema` for it.
//!
//! | Route | Body | Answer |
//! |---|---|---|
//! | `GET /v1/form-options` | | [`FormOptions`] |
//! | `POST /v1/captures` | [`CaptureRequest`] | [`CaptureResponse`] |
//! | `GET /v1/suggestions?status=pending` | | `Vec<Suggestion>` |
//! | `GET /v1/suggestions/{id}` | | [`Suggestion`] |
//! | `POST /v1/suggestions/{id}/accept` | [`AcceptRequest`] | [`AcceptResponse`] |
//! | `POST /v1/suggestions/{id}/dismiss` | | [`Suggestion`] |
//! | `POST /v1/debug/llm-input` | [`LlmInputRequest`] | [`LlmInput`] |
//! | `GET /v1/today` | | [`TodayResponse`] |
//! | `GET /v1/tasks?account=&project=&assignee=&due_on_or_before=&due_on_or_after=&include_done=&text=&size=&parent=&top_level=&blocked=&limit=` | | [`TaskList`] |
//! | `GET /v1/tasks/review?project=&stale_days=&idle_days=&done_days=` | | [`TaskReview`] |
//! | `GET /v1/tasks/{ref}` | | [`TaskItem`] |
//! | `GET /v1/tasks/{ref}/body` | | [`TaskBody`] |
//! | `POST /v1/tasks` | [`CreateTaskRequest`] | [`WriteResult`] |
//! | `PATCH /v1/tasks/{ref}` | [`UpdateTaskRequest`] | [`WriteResult`] |
//! | `GET /v1/projects` | | [`ProjectsResponse`] |
//! | `GET /v1/databases/{ref}` | | [`DatabaseInfo`] with `properties` |
//! | `POST /v1/suggestions` | [`CreateSuggestionRequest`] | [`Suggestion`] |
//! | `GET /v1/search?q=&project=&limit=` | | [`SearchResponse`] |
//! | `GET /v1/sync-status` | | sync state per task database (diagnostics) |
//! | `GET /v1/local-jobs` | | [`LocalJobsStatus`] |
//! | `GET /v1/messages?account=&text=&before=&limit=` | | [`MessageList`] |
//! | `GET /v1/messages/{ref}` | | [`MessageItem`] with `body` |
//! | `GET /v1/meetings?from=&to=&account=&project=&kind=&calendar=&text=&limit=` | | [`MeetingList`] |
//! | `GET /v1/meetings/{ref}` | | [`MeetingItem`] |
//! | `GET /v1/meetings/{ref}/body` | | [`MeetingBody`] |
//! | `POST /v1/meetings` | [`CreateMeetingRequest`] | [`MeetingWriteResult`] |
//! | `PATCH /v1/meetings/{ref}` | [`UpdateMeetingRequest`] | [`MeetingWriteResult`] |
//! | `DELETE /v1/meetings/{ref}?idempotency_key=` | | [`MeetingWriteResult`] |
//! | `GET /v1/calendar-status` | | [`CalendarStatus`] |
//! | `GET /v1/events` | | Server-Sent Events, one [`HubEvent`] per message |
//! | `POST /mcp` | MCP (Streamable HTTP, stateless) | |
//!
//! Scopes: `capture` for form options, captures and the debug input;
//! `suggestions:review` for listing, accepting and dismissing suggestions;
//! `tasks:read[:<account>]` for today, tasks, projects and sync status
//! (results only cover readable accounts); `tasks:write:<account>` for task
//! writes; `suggestions:write` for `POST /v1/suggestions`; `search` for
//! search; `events` for the event stream; `meetings:read[:<account>]` and
//! `meetings:write:<account>` for calendar entries (ADR 0016).
//!
//! Tasks are named by a ref string, `<connector>:<account>:<database>:<id>`
//! (see [`task_ref`]), and task databases by `<connector>:<account>:<database>`
//! (see [`database_ref`]). Pass them back unchanged.
//!
//! Errors come back as a non-2xx status with an [`ApiError`] body: 400 bad
//! input, 401 bad token, 403 missing scope, 404 unknown, 409 a read-only
//! account or a database the hub cannot write to.

use chrono::{DateTime, FixedOffset, NaiveDate, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::capture::CapturePayload;
use crate::model::{
    AccountId, ContainerRef, Event, EventKind, PersonId, Priority, ProjectId, SourceRef, Task,
    TaskDraft, TaskSize, TaskStatus,
};
use crate::suggestion::{Suggestion, SuggestionStatus};

/// What the capture form can offer: only targets the hub can write to
/// (a mapped data source in a writable account).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FormOptions {
    pub projects: Vec<ProjectOption>,
    /// Every writable task database, including ones outside a project.
    pub targets: Vec<TargetOption>,
    pub people: Vec<PersonOption>,
    /// The user's own person id, if configured and found.
    pub me: Option<PersonId>,
    /// When the project and people lists were last read from the sources.
    pub refreshed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProjectOption {
    pub id: ProjectId,
    pub name: String,
    /// The project's task databases, the default first. Each one is also
    /// listed in [`FormOptions::targets`].
    pub targets: Vec<ContainerRef>,
    /// Who can be assigned a task in this project: people every one of its
    /// task databases accepts as assignee. Empty when no database has an
    /// assignee field.
    #[serde(default)]
    pub people: Vec<PersonId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TargetOption {
    pub target: ContainerRef,
    /// Database name, e.g. `Tasks`.
    pub name: String,
    /// Project name for project databases, for labels like `PixEngine · Tasks`.
    pub project: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PersonOption {
    pub id: PersonId,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CaptureRequest {
    /// Chosen by the client. Sending the same id again returns the
    /// suggestion already made for it, so queued captures can be retried.
    pub client_id: Uuid,
    pub capture: CapturePayload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CaptureResponse {
    pub suggestion: Suggestion,
    /// Set when guessing failed (no AI provider reachable, bad answer). The
    /// suggestion is still made, with the selection as its title.
    pub guess_error: Option<String>,
}

/// Debugging: what the model would get for a capture, without calling it or
/// making a suggestion.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LlmInputRequest {
    pub capture: CapturePayload,
}

/// The task-guessing request exactly as the hub sends it to the model:
/// rendered from the capture and the current project registry.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LlmInput {
    /// Prompt template id, e.g. `guess_task_properties/v2`.
    pub template: String,
    pub system: String,
    pub user: String,
    /// The JSON schema the answer must follow.
    pub schema: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AcceptRequest {
    /// The task as the user submitted it. `target` is required.
    pub draft: TaskDraft,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WriteStatus {
    /// Written to the target system.
    Sent,
    /// Queued in the outbox; the hub keeps retrying.
    Queued,
    /// Refused or out of attempts; nothing was written.
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AcceptResponse {
    pub status: WriteStatus,
    /// Link to the created task, once sent.
    pub url: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ApiError {
    pub error: String,
}

// ---- Tasks, projects, suggestions and search (M4) ----

/// A ref part: non-empty, no `:`, `/`, whitespace or control characters.
fn ref_part(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s
            .chars()
            .any(|c| c == ':' || c == '/' || c.is_whitespace() || c.is_control())
}

/// A task's ref: `<connector>:<account>:<database>:<id>`, e.g.
/// `notion:personal:d5000000-...:c0000000-...`.
pub fn task_ref(s: &SourceRef) -> String {
    format!("{}:{}", database_ref(&s.container), s.external_id)
}

/// Parses a [`task_ref`]. None if it is not one.
pub fn parse_task_ref(r: &str) -> Option<SourceRef> {
    let (db, id) = r.trim().rsplit_once(':')?;
    let container = parse_database_ref(db)?;
    ref_part(id).then(|| SourceRef {
        container,
        external_id: id.to_owned(),
    })
}

/// A task database's ref: `<connector>:<account>:<database>`.
pub fn database_ref(c: &ContainerRef) -> String {
    format!("{}:{}:{}", c.connector, c.account, c.container_id)
}

/// Parses a [`database_ref`]. None if it is not one.
pub fn parse_database_ref(r: &str) -> Option<ContainerRef> {
    let mut parts = r.trim().split(':');
    let (connector, account, id) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || ![connector, account, id].into_iter().all(ref_part) {
        return None;
    }
    Some(ContainerRef {
        connector: connector.to_owned(),
        account: account.to_owned(),
        container_id: id.to_owned(),
    })
}

/// A task as the task routes and MCP tools return it: the fields that
/// matter, without the source's passthrough properties.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TaskItem {
    /// See [`task_ref`]. Pass it to `GET`/`PATCH /v1/tasks/{ref}`.
    #[serde(rename = "ref")]
    pub task_ref: String,
    /// The hub's short key for the task, `<prefix>-<n>` (e.g. `VOP-42`),
    /// accepted wherever a ref is. Absent until the hub has numbered the
    /// task's database, and from hubs that predate keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<TaskStatus>,
    /// The database's own name for the status (e.g. `In review`), one of
    /// its [`DatabaseInfo::statuses`]; `status` is what it means.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_option: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due: Option<NaiveDate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assignees: Vec<PersonId>,
    /// The task's own effort (ADR 0022), whether or not it has subtasks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<TaskSize>,
    /// The task this one is a subtask of (Notion's `Parent item`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<TaskLink>,
    /// Its subtasks in their order (Notion's `Sub-items`), done ones
    /// included. A task with subtasks is a parent task.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtasks: Vec<TaskLink>,
    /// A parent task's progress over its subtasks at every depth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<TaskProgress>,
    /// A parent task's subtask to do next: an open subtask in progress
    /// without subtasks of its own, else the first open one in order;
    /// a subtask with subtasks gives its own next one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<TaskLink>,
    /// The tasks that have to be finished before this one (ADR 0028),
    /// done ones included.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<TaskLink>,
    /// The tasks this one holds up, done ones included.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocking: Vec<TaskLink>,
    /// Whether a task it is blocked by is still open. Its status says
    /// nothing about this: `blocked` is the status someone set by hand.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub blocked: bool,
    pub account: AccountId,
    /// Whether the hub may write to the task's account.
    pub writable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub updated_at: DateTime<Utc>,
    /// The database's other properties by name, as simple JSON values
    /// (text, number, bool, option name or names, a date or
    /// `{start, end}`, person and page ids). Only `tasks.get` and write
    /// results carry them; lists leave them out.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub properties: Map<String, Value>,
    /// The latest agent thread the task was handed off to (ADR 0023).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<TaskThread>,
}

/// Another task a task names: its parent, a subtask, its next subtask, a
/// task it is blocked by or blocking.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TaskLink {
    #[serde(rename = "ref")]
    pub task_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Empty while the hub has not read the task yet.
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TaskStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<TaskSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<NaiveDate>,
    /// When it has subtasks of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<TaskProgress>,
}

/// How far a parent task is: of the tasks at the ends of its subtask tree
/// (a subtask without subtasks counts once; one with subtasks counts as
/// its own), how many are done or cancelled. A closed subtask counts all
/// of its own as done.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TaskProgress {
    pub done: usize,
    pub total: usize,
}

/// An agent thread a task was handed off to: a T3 thread started from the
/// Atrium app, recorded with `tasks.handoff`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TaskThread {
    /// The thread's id in T3.
    pub thread_id: String,
    /// Opens the thread in T3 on any device (`https://app.t3.codes/threads/…`).
    pub link: String,
    /// The model's label in the app (`Opus`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The branch the agent works on, when it has a worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The machine it runs on (its label, `DESKTOP-2TMRBUG`), when known
    /// (ADR 0025).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    pub started_at: DateTime<Utc>,
    /// The token that recorded it.
    pub started_by: String,
}

/// Records that a task was handed off to an agent thread.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HandoffRequest {
    pub thread_id: String,
    /// An `https://` link that opens the thread.
    pub link: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The machine's label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
}

/// What a hand-off asks the agent to do (ADR 0023).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum HandoffMode {
    /// Post a plan and questions, then wait.
    #[default]
    Plan,
    /// Work through to a pull request.
    Do,
    /// Find things out; write them into the task body; no code.
    Research,
}

/// A machine that runs hand-offs: an Atrium app on a desktop with T3
/// (ADR 0025). It reports itself every minute.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HandoffMachine {
    /// Made up by the app once and kept in its settings.
    pub id: String,
    /// The machine's name (`DESKTOP-2TMRBUG`).
    pub label: String,
    /// `macos`, `windows`, `linux`.
    pub os: String,
    /// The agents it can start (its `chat.models`).
    #[serde(default)]
    pub models: Vec<HandoffModel>,
    /// The repositories it has as T3 projects.
    #[serde(default)]
    pub places: Vec<HandoffPlace>,
    /// When it last reported; it is online when that was in the last
    /// three minutes.
    pub seen_at: DateTime<Utc>,
    /// When someone last used it (keyboard or mouse), as of its last
    /// report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_at: Option<DateTime<Utc>>,
    pub online: bool,
}

/// One agent a machine offers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HandoffModel {
    /// Its label in the app (`Opus`).
    pub label: String,
    /// It can run without T3's tools (`piLite`).
    #[serde(default)]
    pub lite: bool,
}

/// A repository on a machine, as T3 knows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HandoffPlace {
    /// The repository's key, lower case without scheme or `.git`
    /// (`github.com/gavriktonio/atrium`); a folder with several remotes
    /// is listed once per remote.
    pub repo: String,
    /// The folder on that machine.
    pub path: String,
}

/// `PUT /v1/handoff/machines/{id}`: a machine reports itself.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MachineReport {
    pub label: String,
    pub os: String,
    #[serde(default)]
    pub models: Vec<HandoffModel>,
    #[serde(default)]
    pub places: Vec<HandoffPlace>,
    /// When someone last used the machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MachinesResponse {
    /// Online machines first, then by when they were last used.
    pub machines: Vec<HandoffMachine>,
}

/// `POST /v1/tasks/{ref}/handoff/request`: asks a machine to hand the
/// task off (ADR 0025).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HandoffJobRequest {
    /// A machine's id from `handoff.machines`.
    pub machine: String,
    /// A model label that machine offers.
    pub model: String,
    #[serde(default)]
    pub mode: HandoffMode,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// Run in this repository (one of the machine's places); none runs in
    /// T3's No project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Keep T3's tools for a model that can run without them.
    #[serde(default = "yes")]
    pub t3_tools: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum HandoffJobState {
    /// Waiting for the machine.
    Pending,
    /// The machine is starting the thread.
    Claimed,
    Started,
    Failed,
}

/// A hand-off asked of a machine, and how it went.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HandoffJob {
    pub id: i64,
    /// The task's ref; for an inbox item, `inbox:<id>`.
    #[serde(rename = "task")]
    pub task_ref: String,
    /// The inbox item handed off, instead of a task (ADR 0030); `note` is
    /// what the user wants changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<Uuid>,
    pub machine: String,
    pub machine_label: String,
    pub model: String,
    pub mode: HandoffMode,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    pub t3_tools: bool,
    pub state: HandoffJobState,
    /// Why it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Set once it has started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<TaskThread>,
    /// Started, but something after it went wrong.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    pub requested_at: DateTime<Utc>,
    pub requested_by: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HandoffJobs {
    pub jobs: Vec<HandoffJob>,
}

/// `POST /v1/handoff/jobs/{id}/finish`: the machine says how it went:
/// the thread it started, or why it could not.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FinishHandoffJob {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<HandoffRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

impl TaskItem {
    pub fn new(t: &Task, writable: bool) -> Self {
        Self {
            task_ref: task_ref(&t.source),
            key: None,
            title: t.title.clone(),
            status: t.status.clone(),
            status_option: t.status_option.clone(),
            priority: t.priority,
            due: t.due,
            project: t.project.clone(),
            assignees: t.assignees.clone(),
            size: t.size,
            parent: None,
            subtasks: Vec::new(),
            progress: None,
            next: None,
            blocked_by: Vec::new(),
            blocking: Vec::new(),
            blocked: false,
            account: t.source.container.account.clone(),
            writable,
            url: t.url.clone(),
            updated_at: t.updated_at,
            properties: t.properties.clone(),
            thread: None,
        }
    }

    /// Without its other properties, as lists show it.
    pub fn brief(mut self) -> Self {
        self.properties.clear();
        self
    }
}

/// A task's page body (`GET /v1/tasks/{ref}/body`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TaskBody {
    #[serde(rename = "ref")]
    pub task_ref: String,
    /// The body as Markdown: paragraphs, `#` headings, `-`/`1.` lists,
    /// `- [ ]` to-dos, `>` quotes, fenced code, `---`, and `**bold**`,
    /// `*italic*`, `~~struck~~`, `` `code` `` and `[links](url)`.
    pub markdown: String,
    /// Whether `body` in `tasks.update` can replace it. A body with blocks
    /// Markdown cannot hold (images, tables, toggles, sub-pages, ...) is
    /// read-only here; `append_body` still works.
    pub editable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Pass as `body_version` with `body` to refuse the change if the body
    /// changed in the meantime.
    pub version: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// A calendar entry's page body (`GET /v1/meetings/{ref}/body`): the
/// Notion page's body, in the same Markdown as [`TaskBody`]. Google
/// entries have none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MeetingBody {
    #[serde(rename = "ref")]
    pub meeting_ref: String,
    /// The body as Markdown (Notion-flavored, as `tasks.body` returns it).
    pub markdown: String,
    /// Whether `body` in `meetings.update` can replace it. `append_body`
    /// works whatever this says, as long as the entry is `writable`.
    pub editable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Pass as `body_version` with `body` to refuse the change if the body
    /// changed in the meantime.
    pub version: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// One option of a task database's status property.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StatusOption {
    /// What `status_option` takes, e.g. `In review`.
    pub name: String,
    /// What it means canonically, if anything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TaskStatus>,
    /// Notion's group for it: `To-do`, `In progress` or `Complete`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

/// One property of a task database (`databases.get`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PropertyInfo {
    pub name: String,
    /// The source's type: `rich_text`, `number`, `select`, `multi_select`,
    /// `status`, `date`, `checkbox`, `url`, `email`, `phone_number`,
    /// `people`, `relation`, `formula`, `rollup`, ...
    #[serde(rename = "type")]
    pub kind: String,
    /// The canonical field it fills (`title`, `status`, `priority`, `due`,
    /// `project`, `assignee`); then set it through that field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// Whether `properties` in a task write can set it.
    pub writable: bool,
    /// Options of a select, multi-select or status property.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<StatusOption>,
    /// Shown on every task, even when empty (the mapping's `pinned`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TodayResponse {
    /// Today in the hub's time zone.
    pub date: NaiveDate,
    /// IANA name, e.g. `Europe/Berlin`.
    pub timezone: String,
    /// The user's person id; None when `hub.me` is not set or not found,
    /// and then the tasks are everyone's.
    pub me: Option<PersonId>,
    /// Open tasks due today or earlier, overdue first.
    pub tasks: Vec<TaskItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Filters for `GET /v1/tasks`. Every field narrows the result; dates are
/// inclusive.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct TaskListQuery {
    pub account: Option<AccountId>,
    pub project: Option<ProjectId>,
    /// A person id, or `me`.
    pub assignee: Option<String>,
    pub due_on_or_before: Option<NaiveDate>,
    pub due_on_or_after: Option<NaiveDate>,
    /// Done and cancelled tasks are left out unless set.
    pub include_done: bool,
    /// Tasks of archived projects are left out unless set, or unless
    /// `project` names one.
    pub include_archived: bool,
    /// Case-insensitive part of the title.
    pub text: Option<String>,
    /// Only tasks of this size.
    pub size: Option<TaskSize>,
    /// Only the subtasks of this task (a key or ref), in their order.
    pub parent: Option<String>,
    /// Only tasks that are not a subtask of another.
    pub top_level: bool,
    /// `true`: only tasks a still open task blocks (ADR 0028); `false`:
    /// only tasks nothing open blocks.
    pub blocked: Option<bool>,
    /// Default 50, at most 200.
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TaskList {
    /// By due date (undated last), then most recently edited.
    pub tasks: Vec<TaskItem>,
    /// More tasks matched than `limit`.
    pub truncated: bool,
}

/// Parameters of `GET /v1/tasks/review`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TaskReviewQuery {
    /// A project id from `GET /v1/projects`.
    pub project: ProjectId,
    /// An open task is `stale` after this many days without an edit
    /// (default 30).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_days: Option<u32>,
    /// A high-priority or in-progress open task is idle after this many
    /// days without an edit (default 14).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_days: Option<u32>,
    /// Done and cancelled tasks edited within this many days are listed as
    /// recently done (default 14).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_days: Option<u32>,
}

/// Why [`TaskReview`] flags an open task. Each one is a plain fact about
/// the task's fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TaskWarning {
    /// Due before today.
    Overdue,
    /// No edit for `stale_days` or more.
    Stale,
    /// Nobody assigned, in a database that has an assignee field.
    Unassigned,
    /// Urgent or high priority, and no edit for `idle_days` or more.
    IdlePriority,
    /// In progress, and no edit for `idle_days` or more.
    IdleInProgress,
    /// Status `blocked`, or a task it is blocked by is still open.
    Blocked,
    /// Status `blocked`, and every task it is blocked by is finished: it
    /// can probably start (ADR 0028).
    Unblocked,
    /// No status at all: every task should have one (set it with
    /// tasks.update, or ask the user which).
    NoStatus,
}

/// An open task with the warnings that apply to it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReviewedTask {
    #[serde(flatten)]
    pub task: TaskItem,
    pub warnings: Vec<TaskWarning>,
}

/// Open tasks in a [`TaskReview`] by status and by what they lack.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReviewCounts {
    pub open: usize,
    pub todo: usize,
    pub in_progress: usize,
    pub blocked: usize,
    /// Open tasks without a status.
    pub no_status: usize,
    pub no_due: usize,
    /// Open tasks flagged `unassigned`.
    pub unassigned: usize,
}

/// One person's open tasks in a [`TaskReview`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PersonLoad {
    pub person: PersonId,
    pub open: usize,
    pub in_progress: usize,
}

/// `GET /v1/tasks/review`: what in a project's task list needs attention,
/// computed from the cached fields alone.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TaskReview {
    pub project: ProjectId,
    /// Today in the hub's time zone; the day counts are relative to it.
    pub date: NaiveDate,
    pub stale_days: u32,
    pub idle_days: u32,
    pub done_days: u32,
    pub counts: ReviewCounts,
    /// Open tasks per assignee, most first.
    pub people: Vec<PersonLoad>,
    /// Open tasks with at least one warning, by due date (undated last),
    /// then most recently edited.
    pub flagged: Vec<ReviewedTask>,
    /// Done and cancelled tasks last edited within `done_days`, most recent
    /// first. The hub keeps no history, so this is the last edit, not the
    /// day the task was finished.
    pub recently_done: Vec<TaskItem>,
    /// More recently done tasks than the 50 listed.
    pub recently_done_truncated: bool,
}

/// A task database in [`ProjectsResponse`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DatabaseInfo {
    /// See [`database_ref`]. Pass it as `database` when creating a task.
    #[serde(rename = "ref")]
    pub db_ref: String,
    pub name: String,
    pub account: AccountId,
    pub project: Option<ProjectId>,
    /// Whether tasks can be created here (mapped, in a writable account).
    pub writable: bool,
    /// Whether a task here can move to another project (`tasks.update`
    /// with `project`): the database is writable and has a project
    /// property. Without one, its tasks belong to the database's project.
    #[serde(default)]
    pub project_field: bool,
    /// Whether a task here can be given a size (`tasks.update` with
    /// `size`): the database is writable and maps one (ADR 0022).
    #[serde(default)]
    pub size_field: bool,
    /// Whether tasks here can be given a parent and subtasks (`parent`,
    /// `subtasks`): the database is writable and maps both sides of its
    /// sub-item relation. Subtasks stay in their parent's database.
    #[serde(default)]
    pub subtask_field: bool,
    /// Whether tasks here can be blocked by others (`blocked_by`): the
    /// database is writable and maps both sides of its dependency
    /// relation. A task's blockers are in its own database (ADR 0028).
    #[serde(default)]
    pub dependency_field: bool,
    /// Who can be assigned a task here (writable databases only).
    #[serde(default)]
    pub people: Vec<PersonId>,
    /// The prefix of its tasks' keys (`VOP` in `VOP-42`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_prefix: Option<String>,
    /// The options its status field can take, in the order Notion shows
    /// them; empty until the hub has read the database.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub statuses: Vec<StatusOption>,
    /// Every property, from `databases.get` only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub properties: Vec<PropertyInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProjectInfo {
    pub id: ProjectId,
    pub name: String,
    pub account: Option<AccountId>,
    /// Refs of the project's task databases, the default first.
    pub databases: Vec<String>,
    /// Who can be assigned a task in every writable database of the project.
    #[serde(default)]
    pub people: Vec<PersonId>,
    /// Archived on the hub: left out of lists, searches and calendars
    /// unless asked for (`include_archived`). Notion is not changed.
    #[serde(default)]
    pub archived: bool,
    /// The repository its tasks are handed off into (ADR 0025).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<ProjectRepo>,
}

/// The repository a project's hand-offs run in, on whichever machine has
/// it, in a new worktree from `base`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProjectRepo {
    /// A repository key, as machines report it
    /// (`github.com/gavriktonio/atrium`).
    pub repo: String,
    /// The branch, tag or commit new worktrees start from.
    pub base: String,
}

/// Query for `GET /v1/projects`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct ProjectsQuery {
    /// Archived projects, and their task databases, are left out unless set.
    pub include_archived: bool,
}

/// A change to how the hub treats a project. Nothing here changes Notion.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct UpdateProjectRequest {
    /// Archive (`true`) or restore (`false`) the project. An archived
    /// project and its tasks, calendar entries and pages are hidden from
    /// every device and agent unless asked for.
    pub archived: Option<bool>,
    /// Set the repository hand-offs run in (`""` clears it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Its base branch (`main` when not given).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProjectsResponse {
    pub projects: Vec<ProjectInfo>,
    /// Every task database the caller may read, including ones outside a
    /// project.
    pub databases: Vec<DatabaseInfo>,
    pub people: Vec<PersonOption>,
    pub me: Option<PersonId>,
}

/// `GET /v1/people` (`people.list`): who's who, from the people in every
/// Notion workspace the caller may read, guests on tasks and meetings
/// included. Attendees and assignees are these ids.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PeopleResponse {
    pub people: Vec<PersonInfo>,
    /// The user's own person id, when the hub's config names them.
    pub me: Option<PersonId>,
}

/// One person, as [`PeopleResponse`] lists them.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PersonInfo {
    pub id: PersonId,
    /// Their name in Notion.
    pub name: String,
    /// The accounts (workspaces) they are in, as a member or a guest.
    pub accounts: Vec<AccountId>,
}

/// A new task, written through the outbox.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct CreateTaskRequest {
    pub title: String,
    /// A database ref from [`ProjectsResponse`]. Either this or `project`.
    pub database: Option<String>,
    /// A project id: the task goes to its default database.
    pub project: Option<ProjectId>,
    /// Every task needs a status: give this or `status_option` (where the
    /// database has a status, which is nearly always).
    pub status: Option<TaskStatus>,
    /// A status option by name (from the database's `statuses`), instead
    /// of `status`.
    pub status_option: Option<String>,
    pub priority: Option<Priority>,
    pub due: Option<NaiveDate>,
    pub assignees: Vec<PersonId>,
    pub size: Option<TaskSize>,
    /// Creates it as a subtask of this task (a key or ref), at the end of
    /// its subtasks. Subtasks live in their parent's database: without
    /// `database` and `project`, it goes there, in the parent's project.
    pub parent: Option<String>,
    /// The tasks (keys or refs in its database) that have to be finished
    /// first. Only where the database has `dependency_field`.
    pub blocked_by: Vec<String>,
    /// The tasks (keys or refs in its database) that wait for this one:
    /// creates it as their blocker. Only where the database has
    /// `dependency_field`.
    pub blocking: Vec<String>,
    /// Page body (Markdown).
    pub body: Option<String>,
    /// Where the task came from (a PR, an issue, a document).
    pub source_link: Option<String>,
    /// Other properties by name, as `tasks.get` shows them; see
    /// `databases.get` for which are writable and their options.
    pub properties: Map<String, Value>,
    /// Retrying with the same key never creates a second task. Generated
    /// when absent.
    pub idempotency_key: Option<String>,
}

/// Changes to a task. Absent fields stay as they are.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct UpdateTaskRequest {
    pub title: Option<String>,
    /// Required, or `status_option`, when the task has no status yet:
    /// no change leaves a task without one.
    pub status: Option<TaskStatus>,
    /// A status option by name (from the database's `statuses`), instead
    /// of `status`.
    pub status_option: Option<String>,
    pub priority: Option<Priority>,
    pub due: Option<NaiveDate>,
    /// Removes the due date (`due` must then be absent).
    pub clear_due: bool,
    /// Replaces the assignees (person ids); an empty list removes them all.
    pub assignees: Option<Vec<PersonId>>,
    /// Moves the task to another project (a project id from
    /// `projects.list`). Only in a database whose `project_field` is true:
    /// the task stays in its database, which has to be able to name that
    /// project.
    pub project: Option<ProjectId>,
    /// The task's size; `null` clears it.
    #[serde(deserialize_with = "nullable", skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<TaskSize>"))]
    pub size: Option<Option<TaskSize>>,
    /// Makes the task a subtask of this one (a key or ref in the same
    /// database), at the end of its subtasks; `null` takes it out of its
    /// parent.
    #[serde(deserialize_with = "nullable", skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub parent: Option<Option<String>>,
    /// Replaces the subtasks with these, in this order (keys or refs in the
    /// same database): reorders them, or adds and removes some. A task
    /// added here leaves its old parent.
    pub subtasks: Option<Vec<String>>,
    /// Replaces the tasks blocking it with these (keys or refs in the same
    /// database); an empty list removes them all. A task cannot block
    /// itself, and blockers cannot loop.
    pub blocked_by: Option<Vec<String>>,
    /// Other properties by name, as `tasks.get` shows them; `null` clears
    /// one. See `databases.get` for which are writable.
    pub properties: Map<String, Value>,
    /// Replaces the page body (Markdown, as `tasks.body` returns it).
    /// Blocks that did not change are kept as they are.
    pub body: Option<String>,
    /// The `version` from `tasks.body`: with `body`, the change is refused
    /// if the body changed since.
    pub body_version: Option<String>,
    /// Markdown added at the end of the page body.
    pub append_body: Option<String>,
    pub idempotency_key: Option<String>,
    /// Refuse the change unless the task's current title contains this
    /// (case-insensitive, spaces collapsed): a guard against a key or ref
    /// copied from the wrong row.
    pub expect_title: Option<String>,
}

/// A field that tells `null` (`Some(None)`) from absent (`None`).
fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

/// The outcome of a task write.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WriteResult {
    pub status: WriteStatus,
    /// The task as written, once sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskItem>,
    /// The outbox entry; while queued, the hub keeps retrying it.
    pub outbox_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A task proposed for the user to accept later. Fields as in
/// [`CreateTaskRequest`]; `database` and `project` are optional here.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct CreateSuggestionRequest {
    pub title: String,
    pub database: Option<String>,
    pub project: Option<ProjectId>,
    /// As in [`CreateTaskRequest`]: required when the database is known.
    pub status: Option<TaskStatus>,
    pub status_option: Option<String>,
    pub priority: Option<Priority>,
    pub due: Option<NaiveDate>,
    pub assignees: Vec<PersonId>,
    pub body: Option<String>,
    pub source_link: Option<String>,
    /// Sending the same key again returns the suggestion already made.
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SearchHit {
    pub title: String,
    pub url: Option<String>,
    pub project: Option<ProjectId>,
    pub account: Option<AccountId>,
    /// Heading path of the matching section, e.g. `Plan > Risks`.
    pub heading: String,
    pub snippet: String,
    /// The whole matching section.
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SearchResponse {
    /// Best first.
    pub hits: Vec<SearchHit>,
}

// ---- Meetings: calendar entries (ADR 0016) ----

/// A calendar entry's ref: `<connector>:<account>:<calendar>:<id>`, the
/// same form as a [`task_ref`].
pub fn meeting_ref(s: &SourceRef) -> String {
    task_ref(s)
}

/// Parses a [`meeting_ref`]. None if it is not one.
pub fn parse_meeting_ref(r: &str) -> Option<SourceRef> {
    parse_task_ref(r)
}

/// A calendar entry as the meeting routes and MCP tools return it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MeetingItem {
    /// See [`meeting_ref`]. Pass it to `GET`/`PATCH`/`DELETE /v1/meetings/{ref}`.
    #[serde(rename = "ref")]
    pub meeting_ref: String,
    pub title: String,
    pub start: DateTime<Utc>,
    /// Exclusive.
    pub end: DateTime<Utc>,
    /// Then `start`/`end` are midnight UTC; read the dates below instead.
    pub all_day: bool,
    /// The first day the entry covers (in the hub's time zone for timed ones).
    pub start_date: NaiveDate,
    /// The last day it covers (inclusive).
    pub end_date: NaiveDate,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<EventKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attendees: Vec<PersonId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    pub account: AccountId,
    /// The calendar's ref (a [`database_ref`]).
    pub calendar: String,
    /// The calendar's name, e.g. `TRL Calendar` or `Personal`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calendar_name: Option<String>,
    /// Whether this entry can be changed and deleted through the hub.
    pub writable: bool,
    /// One occurrence of a repeating entry: a change or delete applies to
    /// this occurrence only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub repeats: bool,
    /// The recurring series (a row of a Recurring events database) this
    /// entry is an occurrence of. Changing the entry changes this
    /// occurrence only; the series is edited in Notion (ADR 0039).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub updated_at: DateTime<Utc>,
}

impl MeetingItem {
    pub fn new<Tz: chrono::TimeZone>(
        e: &Event,
        calendar_name: Option<String>,
        writable: bool,
        tz: &Tz,
    ) -> Self {
        let (start_date, end_date) = e.days(tz);
        Self {
            meeting_ref: meeting_ref(&e.source),
            title: e.title.clone(),
            start: e.start,
            end: e.end,
            all_day: e.all_day,
            start_date,
            end_date,
            kind: e.kind,
            project: e.project.clone(),
            attendees: e.attendees.clone(),
            location: e.location.clone(),
            account: e.source.container.account.clone(),
            calendar: database_ref(&e.source.container),
            calendar_name,
            writable,
            repeats: e.extra.get("recurring").and_then(Value::as_bool) == Some(true)
                || e.series.is_some(),
            series: e.series.clone(),
            url: e.url.clone(),
            updated_at: e.updated_at,
        }
    }
}

/// Filters for `GET /v1/meetings`. Entries overlapping `from`..=`to` (dates
/// in the hub's time zone) are returned; every other field narrows it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct MeetingListQuery {
    /// Default today.
    pub from: Option<NaiveDate>,
    /// Default `from` + 7 days; at most 366 days after `from`.
    pub to: Option<NaiveDate>,
    pub account: Option<AccountId>,
    pub project: Option<ProjectId>,
    pub kind: Option<EventKind>,
    /// A calendar ref from `calendar.status`.
    pub calendar: Option<String>,
    /// Case-insensitive part of the title.
    pub text: Option<String>,
    /// Entries of archived projects are left out unless set, or unless
    /// `project` names one.
    pub include_archived: bool,
    /// Default 100, at most 500.
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MeetingList {
    /// Earliest start first; all-day entries before timed ones on a day.
    pub meetings: Vec<MeetingItem>,
    /// More entries matched than `limit`.
    pub truncated: bool,
    pub from: NaiveDate,
    pub to: NaiveDate,
    /// The hub's IANA time zone, which `from` and `to` are in.
    pub timezone: String,
}

/// A new calendar entry, written through the outbox. Give `start` (and
/// optionally `end`) for a timed entry, or `date` (and optionally
/// `end_date`) for an all-day one.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct CreateMeetingRequest {
    pub title: String,
    /// A writable calendar ref from `calendar.status`.
    pub calendar: String,
    /// RFC 3339 with an offset, e.g. `2026-11-12T10:00:00+01:00`.
    pub start: Option<DateTime<FixedOffset>>,
    /// Default: an hour after `start`.
    pub end: Option<DateTime<FixedOffset>>,
    /// First day of an all-day entry.
    pub date: Option<NaiveDate>,
    /// Last day of an all-day entry (inclusive); default `date`.
    pub end_date: Option<NaiveDate>,
    /// IANA time zone the entry belongs to (Google calendars keep it);
    /// default the calendar's.
    pub timezone: Option<String>,
    pub kind: Option<EventKind>,
    pub project: Option<ProjectId>,
    /// Person ids (Notion calendars with an attendees field). Nobody is
    /// invited.
    pub attendees: Vec<PersonId>,
    pub location: Option<String>,
    /// Notes, in Markdown.
    pub body: Option<String>,
    /// Retrying with the same key never creates a second entry. Generated
    /// when absent.
    pub idempotency_key: Option<String>,
}

/// Changes to a calendar entry. Absent fields stay as they are. Moving it
/// takes `start` (and `end`), or `date` (and `end_date`) to make it all-day;
/// an absent end keeps the entry's length.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct UpdateMeetingRequest {
    pub title: Option<String>,
    pub start: Option<DateTime<FixedOffset>>,
    pub end: Option<DateTime<FixedOffset>>,
    pub date: Option<NaiveDate>,
    pub end_date: Option<NaiveDate>,
    pub timezone: Option<String>,
    pub kind: Option<EventKind>,
    pub project: Option<ProjectId>,
    /// Removes the project (`project` must then be absent).
    pub clear_project: bool,
    /// Replaces the attendees; an empty list removes them all.
    pub attendees: Option<Vec<PersonId>>,
    pub location: Option<String>,
    /// Removes the location (`location` must then be absent).
    pub clear_location: bool,
    /// Replaces the page body (Markdown, as `meetings.body` returns it;
    /// Notion entries only). Blocks that did not change are kept.
    pub body: Option<String>,
    /// The `version` from `meetings.body`: with `body`, the change is
    /// refused if the body changed since.
    pub body_version: Option<String>,
    /// Markdown added to the page body: at the end, or under the heading
    /// `append_under` names.
    pub append_body: Option<String>,
    /// With `append_body`: add it at the end of the section under this
    /// heading (e.g. `Agenda`, any level, ignoring case), making the
    /// heading at the end of the page when there is none. A section that
    /// already holds the text's first line is left as it is.
    pub append_under: Option<String>,
    pub idempotency_key: Option<String>,
}

/// Query of `DELETE /v1/tasks/{ref}`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct DeleteTaskQuery {
    pub idempotency_key: Option<String>,
    /// Refuse unless the task's current title contains this
    /// (case-insensitive, spaces collapsed), as in `tasks.update`.
    pub expect_title: Option<String>,
}

/// Query of `DELETE /v1/meetings/{ref}`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct DeleteMeetingQuery {
    pub idempotency_key: Option<String>,
}

/// The outcome of a calendar write.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MeetingWriteResult {
    pub status: WriteStatus,
    /// The entry as written, once sent (absent after a delete).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meeting: Option<MeetingItem>,
    pub outbox_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One calendar in [`CalendarStatus`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CalendarInfo {
    /// See [`database_ref`]. Pass it as `calendar` when creating an entry.
    #[serde(rename = "ref")]
    pub calendar_ref: String,
    pub name: String,
    pub account: AccountId,
    /// `notion` or `google`.
    pub connector: String,
    pub project: Option<ProjectId>,
    /// The IANA time zone its times are kept in.
    pub timezone: String,
    /// Whether entries can be created here.
    pub writable: bool,
    /// Which fields an entry here can have (`kind`, `project`, `attendees`,
    /// `location`), beyond title and time.
    #[serde(default)]
    pub fields: Vec<String>,
    /// Cached entries.
    pub meetings: usize,
    pub last_success_at: Option<DateTime<Utc>>,
    /// The error of the last sync; cleared by the next success.
    pub last_error: Option<String>,
    pub last_error_at: Option<DateTime<Utc>>,
}

/// The projection of Notion entries into Google (ADR 0016).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProjectionInfo {
    /// The target calendar's ref.
    pub target: String,
    pub kinds: Vec<EventKind>,
    /// Notion accounts projected (empty = all).
    pub accounts: Vec<AccountId>,
    /// Entries in this window are kept in Google.
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub sent: usize,
    pub queued: usize,
    pub failed: usize,
    pub last_error: Option<String>,
    /// The last check of the target calendar against the projection.
    pub checked_at: Option<DateTime<Utc>>,
}

/// One outgoing calendar connection in [`CalendarStatus`] (ADR 0039): a
/// row of a Calendar connections database, or the config's projection.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ConnectionInfo {
    /// `config` for the hub config's projection, else the row's ref.
    pub id: String,
    pub name: String,
    /// The Notion account whose calendars it sends.
    pub account: AccountId,
    /// `google` or `link` (a subscribe link).
    pub provider: String,
    /// The target calendar's ref (Google), or the subscribe link.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Edits made in the calendar are written back to Notion.
    pub two_way: bool,
    /// Entries in the calendar now (sent, for Google).
    pub sent: usize,
    pub queued: usize,
    pub failed: usize,
    /// Entries removed from this calendar only, by its owner.
    pub excluded: usize,
    /// What is wrong with the row or the calendar, if anything.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    pub checked_at: Option<DateTime<Utc>>,
}

/// One recurring series in [`CalendarStatus`] (ADR 0039).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SeriesInfo {
    /// The series row's ref.
    #[serde(rename = "ref")]
    pub series_ref: String,
    pub title: String,
    pub account: AccountId,
    /// The calendar its occurrences go to.
    pub calendar: String,
    /// The rule in RFC 5545 form, e.g. `FREQ=WEEKLY;BYDAY=MO`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// Future occurrences in Notion.
    pub upcoming: usize,
    /// Occurrences someone removed (never made again).
    pub removed: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CalendarStatus {
    /// Calendars the caller may read.
    pub calendars: Vec<CalendarInfo>,
    /// Shown to callers that may read every account it projects.
    pub projection: Option<ProjectionInfo>,
    /// Outgoing connections of the accounts the caller may read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connections: Vec<ConnectionInfo>,
    /// Recurring series of the accounts the caller may read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub series: Vec<SeriesInfo>,
    /// The hub's IANA time zone.
    pub timezone: String,
}

/// A name and an address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MessageAddress {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub email: String,
}

/// An email the hub read (M8). Read-only: nothing in a mailbox is changed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MessageItem {
    /// `gmail:<account>:<message id>`. Pass it to `GET /v1/messages/{ref}`.
    #[serde(rename = "ref")]
    pub message_ref: String,
    pub account: AccountId,
    /// The connector: `gmail`.
    pub source: String,
    pub thread_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<MessageAddress>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub to: Vec<MessageAddress>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cc: Vec<MessageAddress>,
    pub subject: String,
    pub received_at: DateTime<Utc>,
    /// The mailbox's short excerpt.
    pub snippet: String,
    /// The mailbox's labels, e.g. `INBOX`, `UNREAD`, `CATEGORY_UPDATES`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// Names of attached files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
    /// The plain-text body: only from `messages.get`, and only within the
    /// account's retention (about 90 days); afterwards just the rest.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Whether the body was dropped after the retention window.
    #[serde(default)]
    pub body_dropped: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct MessageListQuery {
    pub account: Option<AccountId>,
    /// Case-insensitive part of the subject, the sender or the excerpt.
    pub text: Option<String>,
    /// Only messages received before this time (for paging back).
    pub before: Option<DateTime<Utc>>,
    /// Default 50, at most 500.
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MessageList {
    /// Newest first, without bodies.
    pub messages: Vec<MessageItem>,
    /// More messages matched than `limit`.
    pub truncated: bool,
}

/// Local-only AI jobs waiting on the hub for the Mac's model (`GET
/// /v1/local-jobs`): counts only, never what the jobs are about.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LocalJobsStatus {
    /// Jobs not run yet, every kind.
    pub pending: usize,
    /// Jobs that gave up after their attempts.
    pub failed: usize,
    /// Pending jobs per kind (`email.classify`), oldest first.
    pub kinds: Vec<LocalJobKind>,
    /// Since when the local model has been unreachable with jobs waiting;
    /// None while it answers or nothing waits.
    pub waiting_since: Option<DateTime<Utc>>,
    /// The runner's last look at the queue.
    pub checked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LocalJobKind {
    pub kind: String,
    pub pending: usize,
    /// When the oldest pending job of this kind was queued.
    pub oldest: DateTime<Utc>,
}

/// One message on `GET /v1/events` (the SSE `event:` is [`HubEvent::name`],
/// `data:` this as JSON). Events carry ids, not content: fetch what you need.
/// A token sees an event with an `account` only if it may read that account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type")]
pub enum HubEvent {
    #[serde(rename = "suggestion.created")]
    SuggestionCreated {
        id: Uuid,
        /// The account of the draft's database, if it has one.
        account: Option<AccountId>,
    },
    /// Accepted or dismissed.
    #[serde(rename = "suggestion.updated")]
    SuggestionUpdated {
        id: Uuid,
        status: SuggestionStatus,
        account: Option<AccountId>,
    },
    /// A task was written by the hub, or a sync pass changed tasks in a
    /// database (then `task` is None).
    #[serde(rename = "task.changed")]
    TaskChanged {
        account: AccountId,
        database: String,
        task: Option<String>,
    },
    /// An outbox write is done (`sent`) or gave up (`failed`).
    #[serde(rename = "write.finished")]
    WriteFinished {
        outbox_id: i64,
        account: AccountId,
        status: WriteStatus,
        task: Option<String>,
    },
    /// Calendar entries changed: one written by the hub (`meeting` is its
    /// ref), or a sync pass changed a calendar (`meeting` is None). Sent to
    /// tokens that may read meetings of `account`.
    #[serde(rename = "meetings.changed")]
    MeetingsChanged {
        account: AccountId,
        calendar: String,
        meeting: Option<String>,
    },
    /// A project was archived or restored: what is hidden changed.
    #[serde(rename = "project.changed")]
    ProjectChanged {
        project: ProjectId,
        /// The project's account, when it has one.
        account: Option<AccountId>,
    },
    /// A hand-off asked of a machine changed state (ADR 0025).
    #[serde(rename = "handoff.changed")]
    HandoffChanged {
        job: i64,
        machine: String,
        state: HandoffJobState,
        task: String,
        account: AccountId,
    },
    /// An inbox item was added, decided, snoozed, woke up or handed off
    /// (ADR 0030).
    #[serde(rename = "inbox.changed")]
    InboxChanged {
        id: Uuid,
        state: crate::inbox::ItemState,
        /// The account it is about, when the hub can tell.
        account: Option<AccountId>,
    },
    /// A new email reached the hub (M8). Sent to tokens that may read the
    /// account's messages.
    #[serde(rename = "message.received")]
    MessageReceived {
        /// See [`MessageItem::message_ref`].
        message: String,
        account: AccountId,
    },
    /// Events were missed (a slow reader): reload what you show.
    #[serde(rename = "resync")]
    Resync,
}

impl HubEvent {
    pub fn name(&self) -> &'static str {
        match self {
            Self::SuggestionCreated { .. } => "suggestion.created",
            Self::SuggestionUpdated { .. } => "suggestion.updated",
            Self::TaskChanged { .. } => "task.changed",
            Self::WriteFinished { .. } => "write.finished",
            Self::MeetingsChanged { .. } => "meetings.changed",
            Self::ProjectChanged { .. } => "project.changed",
            Self::HandoffChanged { .. } => "handoff.changed",
            Self::InboxChanged { .. } => "inbox.changed",
            Self::MessageReceived { .. } => "message.received",
            Self::Resync => "resync",
        }
    }

    pub fn account(&self) -> Option<&str> {
        match self {
            Self::SuggestionCreated { account, .. }
            | Self::SuggestionUpdated { account, .. }
            | Self::InboxChanged { account, .. }
            | Self::ProjectChanged { account, .. } => account.as_deref(),
            Self::TaskChanged { account, .. }
            | Self::WriteFinished { account, .. }
            | Self::MeetingsChanged { account, .. }
            | Self::HandoffChanged { account, .. }
            | Self::MessageReceived { account, .. } => Some(account),
            Self::Resync => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs_round_trip_and_reject_junk() {
        let s = SourceRef {
            container: ContainerRef {
                connector: "notion".into(),
                account: "personal".into(),
                container_id: "d5000000-0000-4000-8000-000000000001".into(),
            },
            external_id: "c0000000-0000-4000-8000-000000000001".into(),
        };
        let r = task_ref(&s);
        assert_eq!(
            r,
            "notion:personal:d5000000-0000-4000-8000-000000000001:c0000000-0000-4000-8000-000000000001"
        );
        assert_eq!(parse_task_ref(&r), Some(s.clone()));
        assert_eq!(
            parse_database_ref(&database_ref(&s.container)),
            Some(s.container)
        );
        for bad in ["", "a:b:c", "a:b:c:d:e", "a::c:d", "a:b:c:d/e", "a:b c:c:d"] {
            assert_eq!(parse_task_ref(bad), None, "{bad:?}");
        }
        assert_eq!(parse_database_ref("a:b:c:d"), None);
    }

    #[test]
    fn task_updates_tell_null_from_absent() {
        let r: UpdateTaskRequest =
            serde_json::from_str(r#"{"size": null, "parent": "TAS-3", "subtasks": ["TAS-4"]}"#)
                .unwrap();
        assert_eq!(r.size, Some(None));
        assert_eq!(r.parent, Some(Some("TAS-3".into())));
        assert_eq!(r.subtasks.as_deref(), Some(&["TAS-4".to_owned()][..]));
        let r: UpdateTaskRequest = serde_json::from_str(r#"{"size": "quick"}"#).unwrap();
        assert_eq!(r.size, Some(Some(TaskSize::Quick)));
        assert_eq!(r.parent, None);
        let back = serde_json::to_value(UpdateTaskRequest {
            parent: Some(None),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(back["parent"], Value::Null);
        assert!(back.get("size").is_none());
    }

    #[test]
    fn events_are_tagged_by_name() {
        let e = HubEvent::TaskChanged {
            account: "work".into(),
            database: "notion:work:x".into(),
            task: None,
        };
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["type"], e.name());
        assert_eq!(e.account(), Some("work"));
        assert_eq!(serde_json::from_value::<HubEvent>(v).unwrap(), e);
    }
}
