//! The MCP server at `/mcp` (Streamable HTTP, stateless, JSON responses),
//! built on the official Rust SDK `rmcp`. Its tools are thin wrappers over
//! [`crate::service`], like the REST routes.
//!
//! `/mcp` sits behind the same bearer-token middleware as `/v1`
//! ([`crate::api::auth`]), which puts the request's [`Principal`] in the
//! HTTP request extensions. rmcp hands each handler the request's
//! [`Parts`] in [`RequestContext::extensions`], so every tool call runs as
//! the token that sent it. Stateless mode builds a fresh server per request
//! and keeps no sessions, so nothing is shared between tokens.
//!
//! Each tool wraps one operation of the catalog ([`crate::ops`], ADR 0012),
//! listed in [`TOOL_OPS`]; the tool takes the same arguments with
//! descriptions written for a model. Agents with a shell can reach every
//! operation, not only these, through the `atrium` CLI.
//!
//! Tools run the synchronous service functions (which read SQLite) through
//! [`db::blocking`], off the async runtime.
//!
//! Refusals (a missing scope, a read-only account, bad input) come back as
//! tool errors with a message for the model, not as protocol errors.
//!
//! Requests carrying an `Origin` header outside `hub.mcp_allowed_origins`
//! (empty by default) are refused with 403, as the Streamable HTTP spec
//! asks, so a web page can never drive the tools from a browser. Native
//! clients (Claude Code, Codex, Hermes) send no `Origin` and are unaffected.

use std::sync::Arc;

use atrium_core::api::{
    CreateMeetingRequest, CreateSuggestionRequest, CreateTaskRequest, DeleteMeetingQuery,
    DeleteTaskQuery, MeetingListQuery, ProjectsQuery, TaskListQuery, TaskReviewQuery,
    UpdateMeetingRequest, UpdateProjectRequest, UpdateTaskRequest,
};
use atrium_core::inbox::{
    AddInboxItemRequest, CompleteItemRequest, InboxListQuery, ItemKind, MeetingNote,
    ReturnItemRequest,
};
use atrium_core::model::{EventKind, PersonId, Priority, ProjectId, TaskSize, TaskStatus};
use atrium_core::suggestion::{Action, FieldGuess, Origin};
use axum::http::request::Parts;
use chrono::{DateTime, FixedOffset, NaiveDate};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, MetaObject, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    ToolAnnotations,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::api::Api;
use crate::db;
use crate::service;
use crate::tokens::Principal;

/// Largest accepted MCP request body.
const MAX_BODY: usize = 256 * 1024;

const INSTRUCTIONS: &str = "Atrium is the user's personal hub: their tasks and projects live \
in Notion, and Atrium caches them, writes to Notion through an audited outbox, and searches \
project pages. Call `today` for the user's tasks due today or overdue; it also gives today's \
date and the user's time zone, so resolve relative dates (\"Friday\") against it. Dates are \
YYYY-MM-DD. Calendar entries (meetings) come from `list_meetings`; create one with \
`create_meeting` in a calendar from `list_calendars`. Use `create_task`, `update_task` and \
`create_meeting` only for what the user asked for in this conversation. Anything they did not \
ask for goes to their Inbox with `inbox_add`: one action per item (create a task, change a task, \
create a calendar entry); three things to do make three items with the same `source_key`. When \
an item is handed off to you, read it with `inbox_get`, apply it with the changes in its \
`handoff.comment` through `inbox_complete`, or give it back with `inbox_return`. Some accounts are read-only in the hub's config: writes to them are \
refused, and `list_projects` shows which task databases are writable. Each task has a short \
`key` (e.g. VOP-42) and a long `ref`; pass either to `get_task` and `update_task` unchanged. \
Every task has a status: give one whenever you create or propose a task (todo for something not \
started; in_progress, blocked, done or cancelled, or one of the database's `statuses` from \
`list_projects`), and ask the user when you are not sure which. A task found without one gets \
one with its next change. \
When you write to the user about a task, name it by its title, linked to its `url` (its Notion \
page), not by its key. \
Projects the user archived are left out of lists, searches and calendars unless you pass \
`include_archived` or name the project.";

/// The `/mcp` endpoint.
pub fn service(api: Arc<Api>) -> StreamableHttpService<Server, NeverSessionManager> {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None)
        .with_max_request_body_bytes(MAX_BODY)
        // No Host check: clients reach the hub as `hermes-live:7410` or by
        // its tailnet IP, never as the loopback names rmcp allows by
        // default, and the hub only listens on the tailnet. A DNS-rebinding
        // page cannot send the bearer token every request needs, and the
        // Origin check below refuses browsers anyway.
        .disable_allowed_hosts()
        // Enforced even when the list is empty: then any request carrying
        // an `Origin` is refused, and only Origin-less (native) clients
        // get through.
        .with_allowed_origins(api.mcp_allowed_origins.clone())
        .enforce_origin_validation();
    StreamableHttpService::new(
        move || Ok(Server { api: api.clone() }),
        Arc::new(NeverSessionManager::default()),
        config,
    )
}

#[derive(Clone)]
pub struct Server {
    api: Arc<Api>,
}

// ---- Tool arguments: what the model sees as each tool's input schema ----

#[derive(Deserialize, JsonSchema, Default)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListTasksArgs {
    /// Only this account, e.g. `personal`.
    account: Option<String>,
    /// A project id from list_projects.
    project: Option<ProjectId>,
    /// A person id from list_projects, or "me".
    assignee: Option<String>,
    /// Due on or before this date (YYYY-MM-DD).
    due_on_or_before: Option<NaiveDate>,
    /// Due on or after this date (YYYY-MM-DD).
    due_on_or_after: Option<NaiveDate>,
    /// Include done and cancelled tasks (default false).
    #[serde(default)]
    include_done: bool,
    /// Include tasks of archived projects (default false; naming the
    /// project includes them too).
    #[serde(default)]
    include_archived: bool,
    /// Case-insensitive part of the title.
    text: Option<String>,
    /// Only tasks of this size.
    size: Option<TaskSize>,
    /// Only the subtasks of this task (a key or ref), in their order.
    parent: Option<String>,
    /// Only tasks that are not a subtask of another (default false).
    #[serde(default)]
    top_level: bool,
    /// true: only tasks a still open task blocks; false: only tasks
    /// nothing open blocks (ready to start).
    blocked: Option<bool>,
    /// How many tasks to return (default 50, at most 200).
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(deny_unknown_fields)]
struct ListProjectsArgs {
    /// Include archived projects (default false: hidden).
    #[serde(default)]
    include_archived: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdateProjectArgs {
    /// A project id from list_projects.
    project: ProjectId,
    /// true archives the project, false restores it.
    archived: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GetTaskArgs {
    /// The task's key (e.g. VOP-42) or ref, from today or list_tasks; a
    /// Notion page URL or page id also works.
    #[serde(rename = "ref")]
    task_ref: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GetDatabaseArgs {
    /// A database ref from list_projects.
    #[serde(rename = "ref")]
    db_ref: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateTaskArgs {
    /// Short and imperative, e.g. "Profile the shader cache".
    title: String,
    /// A database ref from list_projects (writable ones only). Give this or `project`.
    database: Option<String>,
    /// A project id from list_projects: the task goes to its default database.
    project: Option<ProjectId>,
    /// Required (or `status_option`): every task has a status. Pick the one
    /// that fits (todo for something not started); ask the user if unsure.
    status: Option<TaskStatus>,
    /// One of the database's `statuses` by name (from list_projects),
    /// instead of `status`.
    status_option: Option<String>,
    priority: Option<Priority>,
    /// A real deadline (YYYY-MM-DD). Leave out when there is none.
    due: Option<NaiveDate>,
    /// Person ids from list_projects that this database accepts.
    #[serde(default)]
    assignees: Vec<PersonId>,
    /// The task's own effort: quick (under 30 min), session (one 1–3 h
    /// block) or feature (several sessions). Only where the database has
    /// `size_field`.
    size: Option<TaskSize>,
    /// Make it a subtask of this task (a key or ref), at the end of its
    /// subtasks; it goes in the parent's database and project. Only where
    /// the database has `subtask_field`.
    parent: Option<String>,
    /// Keys or refs of tasks in the same database that have to be finished
    /// first. Only where the database has `dependency_field`.
    #[serde(default)]
    blocked_by: Vec<String>,
    /// Keys or refs of tasks in the same database that wait for this one:
    /// creates it as their blocker. Only where the database has
    /// `dependency_field`.
    #[serde(default)]
    blocking: Vec<String>,
    /// Other properties by name (see get_database for which are writable
    /// and their options), e.g. {"Sprint": "Sprint 7", "Estimate": 3}.
    #[serde(default)]
    properties: serde_json::Map<String, serde_json::Value>,
    /// The page body: notes, a checklist, details, in Notion-flavored
    /// Markdown (headings, lists, `- [ ]` to-dos, `<toggle>`,
    /// `<callout icon="💡">`, tables, `$$` equations, `<u>`,
    /// `<span color="red">`; see get_task_body).
    body: Option<String>,
    /// Where the task came from: a PR, an issue, a document URL.
    source_link: Option<String>,
    /// Reuse the same key when retrying, so the task is not created twice.
    idempotency_key: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdateTaskArgs {
    /// The task's key (e.g. VOP-42) or ref, from today, list_tasks or
    /// get_task; a Notion page URL or page id also works.
    #[serde(rename = "ref")]
    task_ref: String,
    title: Option<String>,
    /// Required (or `status_option`) when the task has no status yet.
    status: Option<TaskStatus>,
    /// One of the database's `statuses` by name (from list_projects),
    /// instead of `status`, e.g. "In review".
    status_option: Option<String>,
    priority: Option<Priority>,
    /// New due date (YYYY-MM-DD).
    due: Option<NaiveDate>,
    /// Remove the due date.
    #[serde(default)]
    clear_due: bool,
    /// Replace the assignees with these person ids (from list_projects);
    /// an empty list removes them all.
    assignees: Option<Vec<String>>,
    /// Move the task to this project (an id from list_projects). Only for
    /// tasks whose database has `project_field`; the task stays in its
    /// database.
    project: Option<String>,
    /// The task's own effort: quick, session or feature.
    size: Option<TaskSize>,
    /// Remove the size.
    #[serde(default)]
    clear_size: bool,
    /// Make it a subtask of this task (a key or ref in the same database).
    parent: Option<String>,
    /// Take it out of its parent task.
    #[serde(default)]
    clear_parent: bool,
    /// Replace its subtasks with these keys or refs, in this order: to
    /// reorder them, or add and remove some. Give every subtask that should
    /// stay.
    subtasks: Option<Vec<String>>,
    /// Replace the tasks blocking it with these keys or refs (same
    /// database); [] removes them all. Give every blocker that should stay.
    blocked_by: Option<Vec<String>>,
    /// Other properties by name, as get_task shows them; null clears one.
    /// See get_database for which are writable and their options.
    #[serde(default)]
    properties: serde_json::Map<String, serde_json::Value>,
    /// The whole new page body in Markdown, edited from get_task_body's
    /// `markdown` (only when it is `editable`). Unchanged blocks are kept.
    body: Option<String>,
    /// The `version` from get_task_body, so the change is refused if
    /// someone edited the body in the meantime. Pass it with `body`.
    body_version: Option<String>,
    /// Markdown to add at the end of the page body (a note, a checklist);
    /// works on any body, no need to read it first.
    append_body: Option<String>,
    /// Reuse the same key when retrying.
    idempotency_key: Option<String>,
    /// Part of the task's current title: the change is refused unless the
    /// title contains it (case-insensitive). Pass it when updating tasks
    /// picked from a list, so a key from the wrong row changes nothing.
    expect_title: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateSuggestionArgs {
    /// Short and imperative.
    title: String,
    /// A database ref from list_projects, if you know it.
    database: Option<String>,
    /// A project id from list_projects, if you know it.
    project: Option<ProjectId>,
    /// Required (or `status_option`) when database or project is given:
    /// the status the task should start with, usually todo.
    status: Option<TaskStatus>,
    /// One of the database's `statuses` by name, instead of `status`.
    status_option: Option<String>,
    priority: Option<Priority>,
    /// A real deadline (YYYY-MM-DD), if there is one.
    due: Option<NaiveDate>,
    #[serde(default)]
    assignees: Vec<PersonId>,
    /// Details and why you suggest it, in Markdown.
    body: Option<String>,
    /// Where it came from: a PR, an issue, a document URL.
    source_link: Option<String>,
    /// The same key never makes a second suggestion.
    idempotency_key: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct InboxListArgs {
    /// ready (the default), processing, done or dismissed; several
    /// comma-separated.
    state: Option<String>,
    /// suggestion or meeting_note.
    kind: Option<ItemKind>,
    /// Only items from this source.
    source_key: Option<String>,
    /// Default 100, at most 500.
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct InboxItemArgs {
    /// The item's id.
    id: uuid::Uuid,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct InboxAddArgs {
    /// Exactly one action: `{"action": "create_task", "title", "project", "status", "due", ...}`
    /// (fields as in create_task, `status` included, with `target` a database's container
    /// instead of `database`),
    /// `{"action": "update_task", "task": "<key or ref>", "change": {...update_task fields}}`,
    /// or `{"action": "create_event", "title", "calendar", "start", ...}` (fields as in
    /// create_meeting).
    action: Option<Action>,
    /// A meeting note instead of an action (the note watcher).
    note: Option<MeetingNote>,
    /// What the item is called in the Inbox; default the action's title.
    title: Option<String>,
    /// Where it came from; default you. For an email: `{"kind": "email", "message_id",
    /// "account", "from", "subject", "excerpt"}`; for a meeting note you process:
    /// `{"kind": "meeting", "note_id", "excerpt"}`, the excerpt the passage of its summary.
    source: Option<Origin>,
    /// Groups items from one source (an email, a conversation); default worked out from
    /// `source`.
    source_key: Option<String>,
    /// Your guesses for fields, with how sure you are.
    #[serde(default)]
    guesses: Vec<FieldGuess>,
    /// The same key never adds a second item.
    idempotency_key: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct InboxCompleteArgs {
    id: uuid::Uuid,
    /// The item's action with the changes the user asked for, of the same kind; omit to
    /// apply it as it is.
    action: Option<Action>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct InboxReturnArgs {
    id: uuid::Uuid,
    /// Why you cannot apply it; the user sees this with the item.
    reason: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReviewTasksArgs {
    /// A project id from list_projects.
    project: ProjectId,
    /// Days without an edit before an open task is stale (default 30).
    stale_days: Option<u32>,
    /// Days without an edit before a high-priority or in-progress task is
    /// idle (default 14).
    idle_days: Option<u32>,
    /// How far back to list done and cancelled tasks (default 14 days).
    done_days: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    /// What to look for, in words.
    query: String,
    /// Only this project (an id from list_projects).
    project: Option<ProjectId>,
    /// Include archived projects (default false: hidden).
    #[serde(default)]
    include_archived: bool,
    /// How many sections to return (default 5, at most 20).
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListMeetingsArgs {
    /// First day (YYYY-MM-DD, the user's time zone); default today.
    from: Option<NaiveDate>,
    /// Last day, inclusive; default from + 7 days.
    to: Option<NaiveDate>,
    /// Only this account, e.g. `work`.
    account: Option<String>,
    /// A project id from list_projects.
    project: Option<ProjectId>,
    kind: Option<EventKind>,
    /// A calendar ref from list_calendars.
    calendar: Option<String>,
    /// Case-insensitive part of the title.
    text: Option<String>,
    /// Include archived projects (default false: hidden).
    #[serde(default)]
    include_archived: bool,
    /// How many entries (default 100, at most 500).
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateMeetingArgs {
    /// Short, e.g. "Design review".
    title: String,
    /// A writable calendar ref from list_calendars.
    calendar: String,
    /// Start of a timed entry: RFC 3339 with the user's offset, e.g.
    /// 2026-11-12T14:00:00+01:00. Give this or `date`.
    start: Option<DateTime<FixedOffset>>,
    /// End of a timed entry; default an hour after start.
    end: Option<DateTime<FixedOffset>>,
    /// First day of an all-day entry (YYYY-MM-DD).
    date: Option<NaiveDate>,
    /// Last day of an all-day entry, inclusive.
    end_date: Option<NaiveDate>,
    /// The user's IANA time zone, e.g. Europe/Amsterdam (Google calendars keep it).
    timezone: Option<String>,
    /// Only for calendars whose `fields` include kind.
    kind: Option<EventKind>,
    /// A project id; only for calendars whose `fields` include project.
    project: Option<ProjectId>,
    /// Person ids; only for calendars whose `fields` include attendees. Nobody is invited.
    #[serde(default)]
    attendees: Vec<PersonId>,
    /// Only for calendars whose `fields` include location.
    location: Option<String>,
    /// Notes, in Markdown.
    body: Option<String>,
    /// Reuse the same key when retrying, so the entry is not created twice.
    idempotency_key: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdateMeetingArgs {
    /// The entry's ref, from list_meetings.
    #[serde(rename = "ref")]
    meeting_ref: String,
    title: Option<String>,
    /// New start (RFC 3339 with offset); the length stays unless `end` is given.
    start: Option<DateTime<FixedOffset>>,
    end: Option<DateTime<FixedOffset>>,
    /// Make it an all-day entry from this day (YYYY-MM-DD).
    date: Option<NaiveDate>,
    end_date: Option<NaiveDate>,
    timezone: Option<String>,
    kind: Option<EventKind>,
    project: Option<ProjectId>,
    /// Remove the project.
    #[serde(default)]
    clear_project: bool,
    /// Replace the attendees with these person ids; an empty list removes them.
    attendees: Option<Vec<PersonId>>,
    location: Option<String>,
    /// Remove the location.
    #[serde(default)]
    clear_location: bool,
    /// The whole new page body in Markdown, edited from
    /// get_meeting_body's `markdown` (only when it is `editable`).
    /// Unchanged blocks are kept.
    body: Option<String>,
    /// The `version` from get_meeting_body, so the change is refused if
    /// someone edited the body in the meantime. Pass it with `body`.
    body_version: Option<String>,
    /// Markdown to add to the page body (an agenda point, a note); works
    /// on any body, no need to read it first.
    append_body: Option<String>,
    /// With append_body: add it at the end of the section under this
    /// heading, e.g. "Agenda" (made at the end of the page if missing).
    append_under: Option<String>,
    /// Reuse the same key when retrying.
    idempotency_key: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GetMeetingArgs {
    /// The entry's ref, from list_meetings.
    #[serde(rename = "ref")]
    meeting_ref: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DeleteTaskArgs {
    /// The task's key (e.g. VOP-42) or ref, from today, list_tasks or
    /// get_task.
    #[serde(rename = "ref")]
    task_ref: String,
    /// Part of the task's current title: nothing is deleted unless the
    /// title contains it (case-insensitive).
    expect_title: Option<String>,
    /// Reuse the same key when retrying.
    idempotency_key: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DeleteMeetingArgs {
    /// The entry's ref, from list_meetings.
    #[serde(rename = "ref")]
    meeting_ref: String,
    /// Reuse the same key when retrying.
    idempotency_key: Option<String>,
}

/// The catalog operation behind each tool.
pub const TOOL_OPS: &[(&str, &str)] = &[
    ("today", "tasks.today"),
    ("list_tasks", "tasks.list"),
    ("review_tasks", "tasks.review"),
    ("get_task", "tasks.get"),
    ("get_task_body", "tasks.body"),
    ("get_database", "databases.get"),
    ("list_projects", "projects.list"),
    ("update_project", "projects.update"),
    ("list_people", "people.list"),
    ("create_task", "tasks.create"),
    ("update_task", "tasks.update"),
    ("delete_task", "tasks.delete"),
    ("create_suggestion", "suggestions.create"),
    ("inbox_list", "inbox.list"),
    ("inbox_get", "inbox.get"),
    ("inbox_add", "inbox.add"),
    ("inbox_complete", "inbox.complete"),
    ("inbox_return", "inbox.return"),
    ("search_context", "knowledge.search"),
    ("list_meetings", "meetings.list"),
    ("get_meeting_body", "meetings.body"),
    ("list_calendars", "calendar.status"),
    ("create_meeting", "meetings.create"),
    ("update_meeting", "meetings.update"),
    ("delete_meeting", "meetings.delete"),
];

/// A tool, with the id of its operation in `_meta` (`atrium/operation`),
/// so a client can match it to `atrium call <id>` and the OpenAPI document.
fn tool<T: JsonSchema + 'static>(name: &'static str, description: &'static str) -> Tool {
    let mut meta = serde_json::Map::new();
    if let Some((_, op)) = TOOL_OPS.iter().find(|(n, _)| *n == name) {
        meta.insert("atrium/operation".into(), (*op).into());
    }
    Tool::new(name, description, Arc::new(Default::default()))
        .with_input_schema::<T>()
        .with_meta(MetaObject(meta))
}

fn read_only() -> ToolAnnotations {
    ToolAnnotations::new().read_only(true).open_world(false)
}

fn writes() -> ToolAnnotations {
    ToolAnnotations::new()
        .read_only(false)
        .destructive(false)
        .open_world(true)
}

fn tools() -> Vec<Tool> {
    vec![
        tool::<NoArgs>(
            "today",
            "The user's open tasks that are due today or overdue, across every account this \
             token may read, overdue first. Also returns today's date and the user's time zone: \
             use them to resolve relative dates such as \"Friday\". Call this for \"what's on \
             today?\" and before setting a due date relative to today.",
        )
        .with_annotations(read_only()),
        tool::<ListTasksArgs>(
            "list_tasks",
            "Find the user's tasks (open ones unless include_done). Filters: account, project \
             (an id from list_projects), assignee (a person id or \"me\"), due_on_or_before and \
             due_on_or_after (YYYY-MM-DD, inclusive), text (part of the title). Soonest due \
             first; `truncated` means more matched than `limit`. Each task's `key` (or `ref`) can be \
             passed to get_task and update_task unchanged.",
        )
        .with_annotations(read_only()),
        tool::<ReviewTasksArgs>(
            "review_tasks",
            "What in one project's task list needs attention, from the tasks' own fields: open \
             tasks flagged overdue, stale (no edit for stale_days), unassigned, idle_priority \
             (urgent or high, no edit for idle_days), idle_in_progress, blocked (by its status, \
             or by a task it waits for that is still open), unblocked (status blocked, but \
             everything it waited for is finished) or no_status (no status at all: offer to set \
             one, asking the user which if it is not clear); counts by \
             status and of tasks without a due date; each person's open tasks; and tasks done \
             or cancelled within done_days. Call it when reviewing a project or checking its \
             tasks against notes; matching the notes to tasks is up to you.",
        )
        .with_annotations(read_only()),
        tool::<GetTaskArgs>(
            "get_task",
            "One task by its key or ref (from today or list_tasks), with `status_option` (the \
             database's own name for its status) and `properties`: every other property of its \
             database by name, such as tags, estimates, sprints or links.",
        )
        .with_annotations(read_only()),
        tool::<GetTaskArgs>(
            "get_task_body",
            "A task's page body (its notes, checklists, details) as Markdown, read from Notion \
             now, in Notion-flavored Markdown: toggles are `<toggle>` (title, blank line, \
             blocks, `</toggle>`), callouts `<callout icon=\"💡\">`, tables are pipe tables, \
             equations `$$` lines, mentions `<mention url=...>` and `<date start=... />`; keep \
             these as they are when editing. `editable` says whether update_task can replace \
             it with `body`; pass the `version` along as `body_version`. A body with uploaded \
             files, sub-pages, databases or columns is read-only here (`reason` says why), but \
             append_body still works.",
        )
        .with_annotations(read_only()),
        tool::<GetDatabaseArgs>(
            "get_database",
            "One task database with all its properties: each one's `type`, the task field it \
             fills (`field`; set those through that field), whether `properties` in \
             create_task and update_task can set it (`writable`), and its options. Call it \
             before setting a property you have not seen the options of.",
        )
        .with_annotations(read_only()),
        tool::<ListProjectsArgs>(
            "list_projects",
            "The user's projects, their task databases and who can be assigned tasks there. \
             Each database has a `ref` to pass to create_task as `database`, and `writable`: \
             some accounts are read-only in the hub's config, so tasks cannot be created or \
             changed in their databases. Each database also lists its `statuses`: the status \
             options it uses, with what each means. Call this before create_task when you don't \
             know which database a task belongs in. Archived projects (and their databases) \
             are left out unless include_archived; they come with `archived: true`.",
        )
        .with_annotations(read_only()),
        tool::<NoArgs>(
            "list_people",
            "Who's who: everyone in the user's Notion workspaces, guests on tasks and meetings \
             included, with their person id, name and the accounts they are in, and `me` (the \
             user's own id). Meeting attendees and task assignees are these ids; use it to turn \
             an id into a name, or a name someone mentions into the id to assign or invite.",
        )
        .with_annotations(read_only()),
        tool::<UpdateProjectArgs>(
            "update_project",
            "Archive (archived: true) or restore (false) a project the user asked you to. An \
             archived project, its tasks, calendar entries and pages are hidden from the user's \
             devices and from every list, search and calendar until restored. Notion is not \
             changed. Returns the project as list_projects shows it.",
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(false)
                .idempotent(true)
                .open_world(false),
        ),
        tool::<CreateTaskArgs>(
            "create_task",
            "Create a task in Notion that the user asked for in this conversation: their \
             request is the confirmation. For a task they did not ask for, use \
             create_suggestion instead. Give `database` (a writable ref from list_projects) or \
             `project` (its default database), and a `status` (or `status_option`): every task \
             has one, so pick the one that fits, or ask the user if you are not sure. Dates are \
             YYYY-MM-DD; set `due` only for a real deadline. Returns status `sent` with the task and its ref, `queued` (the hub keeps \
             retrying: tell the user it is queued, not failed), or `failed` with an error. \
             Writes to read-only accounts are refused. Reuse idempotency_key when retrying.",
        )
        .with_annotations(writes()),
        tool::<UpdateTaskArgs>(
            "update_task",
            "Change a task the user asked you to change: title, status (or status_option, one of \
             its database's statuses by name), priority, due date (YYYY-MM-DD), assignees, \
             project (only where the task's database has `project_field` in list_projects), size \
             (quick, session or feature), its parent task or the order of its subtasks (where the \
             database has `subtask_field`), the tasks it is blocked by (`blocked_by`, where the \
             database has `dependency_field`), other `properties` by name, the page body (`body` to replace it, `append_body` to add to \
             it), or clear_due to remove the due date. A task without a status takes one with \
             any change: give `status` too (ask the user if unsure). `ref` is the task's key \
             or ref from today, list_tasks or get_task. Pass expect_title (part of the task's \
             title) when the task came from a list: a mismatch changes nothing. Returns `sent`, \
             `queued` or `failed` like create_task. Tasks in read-only accounts cannot be changed.",
        )
        .with_annotations(writes().idempotent(true)),
        tool::<DeleteTaskArgs>(
            "delete_task",
            "Delete a task the user asked you to delete. It goes to Notion's trash, where it can \
             be restored. Pass expect_title (part of the task's title) so a key from the wrong \
             row deletes nothing, and confirm with the user first if there is any doubt about \
             which task. To close a task that is finished or no longer wanted, prefer \
             update_task with status done or cancelled. Returns `sent`, `queued` or `failed`.",
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .open_world(true),
        ),
        tool::<CreateSuggestionArgs>(
            "create_suggestion",
            "Propose a task the user did NOT ask for: a follow-up you noticed, a TODO in the \
             code, an action item in a document. It waits in the Atrium app until the user \
             accepts or dismisses it; nothing is written to Notion. Fields as in create_task, \
             with database and project optional. Reuse idempotency_key to avoid proposing the \
             same thing twice. inbox_add does the same and can also propose a change to a task \
             or a calendar entry.",
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(false)
                .open_world(false),
        ),
        tool::<InboxListArgs>(
            "inbox_list",
            "What waits in the user's Inbox: one thing to decide per item, newest first, each \
             with its `action` (or `note`), `source` and `source_key`. Snoozed items come with \
             `snoozed_until`. Call it before inbox_add to avoid proposing something already \
             there.",
        )
        .with_annotations(read_only()),
        tool::<InboxItemArgs>(
            "inbox_get",
            "One inbox item by id, with its action, source and, once handed off to you, \
             `handoff.comment`: what the user wants changed before it is applied.",
        )
        .with_annotations(read_only()),
        tool::<InboxAddArgs>(
            "inbox_add",
            "Propose ONE thing the user did not ask for: a task to create, a change to one task, \
             or a calendar entry. It waits in the Atrium app until the user accepts, hands off \
             or dismisses it; nothing is written before. An email or a document that calls for \
             three things makes three items, each with the same `source` or `source_key`. Reuse \
             idempotency_key to avoid proposing the same thing twice.",
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(false)
                .open_world(false),
        ),
        tool::<InboxCompleteArgs>(
            "inbox_complete",
            "Apply an inbox item the user handed off to you, with the changes in its \
             `handoff.comment` (inbox_get shows it) and nothing else: pass its action, changed, \
             of the same kind. Writes through the outbox like create_task; returns the item, \
             now done, and the write's status. Only items handed off can be completed. A \
             meeting note you were asked to process is completed without an action, once you \
             have added one item per action with its `source_key`.",
        )
        .with_annotations(writes()),
        tool::<InboxReturnArgs>(
            "inbox_return",
            "Give an inbox item handed off to you back to the user's Inbox when you cannot apply \
             it as asked, saying why.",
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(false)
                .open_world(false),
        ),
        tool::<ListMeetingsArgs>(
            "list_meetings",
            "The user's calendar entries (meetings, time off, deadlines) from their Notion \
             calendars and shown Google calendars, in a date window (default: the next 7 days). \
             Times are RFC 3339; all-day entries have `all_day` and are read by `start_date` and \
             `end_date`. Each entry's `ref` can be passed to update_meeting and delete_meeting \
             when it is `writable`.",
        )
        .with_annotations(read_only()),
        tool::<GetMeetingArgs>(
            "get_meeting_body",
            "A Notion calendar entry's page body (agenda, notes, the meeting summary) as \
             Markdown, read from Notion now, in the same Notion-flavored Markdown as \
             get_task_body. `editable` says whether update_meeting can replace it with `body`; \
             pass the `version` along as `body_version`. To add a point to a meeting's agenda, \
             use update_meeting with append_body and append_under \"Agenda\" instead: it keeps \
             what is there. Google calendar entries have no page body.",
        )
        .with_annotations(read_only()),
        tool::<NoArgs>(
            "list_calendars",
            "The user's calendars: each `ref` (pass it to create_meeting as `calendar`), name, \
             account, time zone, whether entries can be created there (`writable`), and which \
             optional `fields` it has (kind, project, attendees, location). Call this before \
             create_meeting.",
        )
        .with_annotations(read_only()),
        tool::<CreateMeetingArgs>(
            "create_meeting",
            "Create a calendar entry the user asked for in this conversation. Pick a writable \
             calendar from list_calendars: project meetings go to the project's Notion calendar, \
             personal appointments to the Google calendar. Give `start` (and `end`) as RFC 3339 \
             with the user's offset (`today` gives their time zone), or `date` (and `end_date`) \
             for an all-day entry. Nobody is invited. Returns `sent` with the entry, `queued` \
             (the hub keeps retrying) or `failed`. Reuse idempotency_key when retrying.",
        )
        .with_annotations(writes()),
        tool::<UpdateMeetingArgs>(
            "update_meeting",
            "Change a calendar entry the user asked you to change: title, time (start/end or \
             date/end_date), kind, project, attendees, location or the page body of a Notion \
             entry (append_body adds, at the end or under append_under, e.g. \"Agenda\"; body \
             replaces it, with body_version from get_meeting_body). Only entries with \
             `writable` can be changed (not other people's invitations); for one with \
             `repeats`, only that occurrence changes. Returns `sent`, `queued` or `failed` like \
             create_meeting.",
        )
        .with_annotations(writes().idempotent(true)),
        tool::<DeleteMeetingArgs>(
            "delete_meeting",
            "Delete a calendar entry the user asked you to delete. Notion entries go to Notion's \
             trash (they can be restored there); Google events are deleted. Only `writable` \
             entries. Confirm with the user first if there is any doubt about which entry.",
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .open_world(true),
        ),
        tool::<SearchArgs>(
            "search_context",
            "Search the user's knowledge base (Notion project pages: goals, decisions, links, \
             who is involved) for background on a project or topic. Returns the best-matching \
             sections with their page title, URL and project.",
        )
        .with_annotations(read_only()),
    ]
}

fn args<T: DeserializeOwned>(req: &CallToolRequestParams) -> Result<T, String> {
    let value = serde_json::Value::Object(req.arguments.clone().unwrap_or_default());
    serde_json::from_value(value).map_err(|e| format!("bad arguments for {}: {e}", req.name))
}

fn json_result<T: serde::Serialize>(r: service::Result<T>) -> CallToolResult {
    match r {
        Ok(v) => match serde_json::to_string(&v) {
            Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
            Err(e) => CallToolResult::error(vec![ContentBlock::text(e.to_string())]),
        },
        Err(e) => {
            if let service::Error::Internal(e) = &e {
                tracing::error!(error = %e, "mcp tool error");
            }
            CallToolResult::error(vec![ContentBlock::text(e.to_string())])
        }
    }
}

impl Server {
    /// Runs a synchronous service function off the async runtime.
    async fn blocking<T, F>(&self, p: &Principal, f: F) -> T
    where
        F: FnOnce(&Api, &Principal) -> T + Send + 'static,
        T: Send + 'static,
    {
        let (api, p) = (self.api.clone(), p.clone());
        db::blocking(move || f(&api, &p)).await
    }

    async fn call(
        &self,
        p: &Principal,
        req: &CallToolRequestParams,
    ) -> Result<CallToolResult, String> {
        let api = &self.api;
        Ok(match req.name.as_ref() {
            "today" => {
                args::<NoArgs>(req)?;
                json_result(self.blocking(p, service::today).await)
            }
            "list_tasks" => {
                let a: ListTasksArgs = args(req)?;
                let q = TaskListQuery {
                    account: a.account,
                    project: a.project,
                    assignee: a.assignee,
                    due_on_or_before: a.due_on_or_before,
                    due_on_or_after: a.due_on_or_after,
                    include_done: a.include_done,
                    include_archived: a.include_archived,
                    text: a.text,
                    size: a.size,
                    parent: a.parent,
                    top_level: a.top_level,
                    blocked: a.blocked,
                    limit: a.limit,
                };
                json_result(
                    self.blocking(p, move |api, p| service::list_tasks(api, p, q))
                        .await,
                )
            }
            "review_tasks" => {
                let a: ReviewTasksArgs = args(req)?;
                let q = TaskReviewQuery {
                    project: a.project,
                    stale_days: a.stale_days,
                    idle_days: a.idle_days,
                    done_days: a.done_days,
                };
                json_result(
                    self.blocking(p, move |api, p| service::review_tasks(api, p, q))
                        .await,
                )
            }
            "get_task" => {
                let a: GetTaskArgs = args(req)?;
                json_result(
                    self.blocking(p, move |api, p| service::get_task(api, p, &a.task_ref))
                        .await,
                )
            }
            "get_task_body" => {
                let a: GetTaskArgs = args(req)?;
                json_result(service::get_task_body(api, p, &a.task_ref).await)
            }
            "get_database" => {
                let a: GetDatabaseArgs = args(req)?;
                json_result(
                    self.blocking(p, move |api, p| service::get_database(api, p, &a.db_ref))
                        .await,
                )
            }
            "list_projects" => {
                let a: ListProjectsArgs = args(req)?;
                let q = ProjectsQuery {
                    include_archived: a.include_archived,
                };
                json_result(
                    self.blocking(p, move |api, p| service::list_projects(api, p, q))
                        .await,
                )
            }
            "list_people" => {
                args::<NoArgs>(req)?;
                json_result(self.blocking(p, service::list_people).await)
            }
            "update_project" => {
                let a: UpdateProjectArgs = args(req)?;
                let r = UpdateProjectRequest {
                    archived: Some(a.archived),
                    ..UpdateProjectRequest::default()
                };
                json_result(
                    self.blocking(p, move |api, p| {
                        service::update_project(api, p, &a.project, r)
                    })
                    .await,
                )
            }
            "create_task" => {
                let a: CreateTaskArgs = args(req)?;
                let r = CreateTaskRequest {
                    title: a.title,
                    database: a.database,
                    project: a.project,
                    status: a.status,
                    status_option: a.status_option,
                    priority: a.priority,
                    due: a.due,
                    assignees: a.assignees,
                    size: a.size,
                    parent: a.parent,
                    blocked_by: a.blocked_by,
                    blocking: a.blocking,
                    body: a.body,
                    source_link: a.source_link,
                    properties: a.properties,
                    idempotency_key: a.idempotency_key,
                };
                json_result(service::create_task(api, p, r).await)
            }
            "update_task" => {
                let a: UpdateTaskArgs = args(req)?;
                if (a.size.is_some() && a.clear_size) || (a.parent.is_some() && a.clear_parent) {
                    return Err(
                        "give size or clear_size, and parent or clear_parent, not both".into(),
                    );
                }
                let r = UpdateTaskRequest {
                    size: if a.clear_size {
                        Some(None)
                    } else {
                        a.size.map(Some)
                    },
                    parent: if a.clear_parent {
                        Some(None)
                    } else {
                        a.parent.map(Some)
                    },
                    subtasks: a.subtasks,
                    blocked_by: a.blocked_by,
                    title: a.title,
                    status: a.status,
                    priority: a.priority,
                    due: a.due,
                    clear_due: a.clear_due,
                    assignees: a.assignees,
                    project: a.project,
                    status_option: a.status_option,
                    properties: a.properties,
                    body: a.body,
                    body_version: a.body_version,
                    append_body: a.append_body,
                    idempotency_key: a.idempotency_key,
                    expect_title: a.expect_title,
                };
                json_result(service::update_task(api, p, &a.task_ref, r).await)
            }
            "delete_task" => {
                let a: DeleteTaskArgs = args(req)?;
                let q = DeleteTaskQuery {
                    idempotency_key: a.idempotency_key,
                    expect_title: a.expect_title,
                };
                json_result(service::delete_task(api, p, &a.task_ref, q).await)
            }
            "list_meetings" => {
                let a: ListMeetingsArgs = args(req)?;
                let q = MeetingListQuery {
                    from: a.from,
                    to: a.to,
                    account: a.account,
                    project: a.project,
                    kind: a.kind,
                    calendar: a.calendar,
                    text: a.text,
                    include_archived: a.include_archived,
                    limit: a.limit,
                };
                json_result(
                    self.blocking(p, move |api, p| service::meetings::list_meetings(api, p, q))
                        .await,
                )
            }
            "list_calendars" => {
                args::<NoArgs>(req)?;
                json_result(self.blocking(p, service::meetings::calendar_status).await)
            }
            "get_meeting_body" => {
                let a: GetMeetingArgs = args(req)?;
                json_result(service::meetings::get_meeting_body(api, p, &a.meeting_ref).await)
            }
            "create_meeting" => {
                let a: CreateMeetingArgs = args(req)?;
                let r = CreateMeetingRequest {
                    title: a.title,
                    calendar: a.calendar,
                    start: a.start,
                    end: a.end,
                    date: a.date,
                    end_date: a.end_date,
                    timezone: a.timezone,
                    kind: a.kind,
                    project: a.project,
                    attendees: a.attendees,
                    location: a.location,
                    body: a.body,
                    idempotency_key: a.idempotency_key,
                };
                json_result(service::meetings::create_meeting(api, p, r).await)
            }
            "update_meeting" => {
                let a: UpdateMeetingArgs = args(req)?;
                let r = UpdateMeetingRequest {
                    title: a.title,
                    start: a.start,
                    end: a.end,
                    date: a.date,
                    end_date: a.end_date,
                    timezone: a.timezone,
                    kind: a.kind,
                    project: a.project,
                    clear_project: a.clear_project,
                    attendees: a.attendees,
                    location: a.location,
                    clear_location: a.clear_location,
                    body: a.body,
                    body_version: a.body_version,
                    append_body: a.append_body,
                    append_under: a.append_under,
                    idempotency_key: a.idempotency_key,
                };
                json_result(service::meetings::update_meeting(api, p, &a.meeting_ref, r).await)
            }
            "delete_meeting" => {
                let a: DeleteMeetingArgs = args(req)?;
                let q = DeleteMeetingQuery {
                    idempotency_key: a.idempotency_key,
                };
                json_result(service::meetings::delete_meeting(api, p, &a.meeting_ref, q).await)
            }
            "create_suggestion" => {
                let a: CreateSuggestionArgs = args(req)?;
                let r = CreateSuggestionRequest {
                    title: a.title,
                    database: a.database,
                    project: a.project,
                    status: a.status,
                    status_option: a.status_option,
                    priority: a.priority,
                    due: a.due,
                    assignees: a.assignees,
                    body: a.body,
                    source_link: a.source_link,
                    idempotency_key: a.idempotency_key,
                };
                // The model only needs to know it was recorded.
                json_result(
                    self.blocking(p, move |api, p| service::create_suggestion(api, p, r))
                        .await
                        .map(|s| serde_json::json!({ "id": s.id, "status": s.status })),
                )
            }
            "inbox_list" => {
                let a: InboxListArgs = args(req)?;
                let q = InboxListQuery {
                    state: a.state,
                    kind: a.kind,
                    source_key: a.source_key,
                    hide_snoozed: false,
                    limit: a.limit,
                };
                json_result(
                    self.blocking(p, move |api, p| service::inbox::list(api, p, q))
                        .await,
                )
            }
            "inbox_get" => {
                let a: InboxItemArgs = args(req)?;
                json_result(
                    self.blocking(p, move |api, p| service::inbox::get(api, p, a.id))
                        .await,
                )
            }
            "inbox_add" => {
                let a: InboxAddArgs = args(req)?;
                let r = AddInboxItemRequest {
                    title: a.title,
                    action: a.action,
                    note: a.note,
                    source: a.source,
                    source_key: a.source_key,
                    guesses: a.guesses,
                    idempotency_key: a.idempotency_key,
                };
                json_result(
                    self.blocking(p, move |api, p| service::inbox::add(api, p, r))
                        .await,
                )
            }
            "inbox_complete" => {
                let a: InboxCompleteArgs = args(req)?;
                let r = CompleteItemRequest { action: a.action };
                json_result(service::inbox::complete(api, p, a.id, r).await)
            }
            "inbox_return" => {
                let a: InboxReturnArgs = args(req)?;
                let r = ReturnItemRequest { reason: a.reason };
                json_result(
                    self.blocking(p, move |api, p| service::inbox::give_back(api, p, a.id, r))
                        .await,
                )
            }
            "search_context" => {
                let a: SearchArgs = args(req)?;
                json_result(
                    service::search(api, p, &a.query, a.project, a.include_archived, a.limit).await,
                )
            }
            other => return Err(format!("unknown tool {other:?}")),
        })
    }
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        let mut config = ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_instructions(INSTRUCTIONS);
        config.server_info = Implementation::new("atrium", env!("CARGO_PKG_VERSION"));
        config
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(tools()))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        tools().into_iter().find(|t| t.name == name)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let principal = context
            .extensions
            .get::<Parts>()
            .and_then(|parts| parts.extensions.get::<Principal>());
        // `auth` runs before every `/mcp` request, so this only fails if
        // the route is ever mounted without it: refuse rather than guess.
        let Some(principal) = principal else {
            return Err(ErrorData::invalid_request("no authenticated caller", None));
        };
        let result = match self.call(principal, &request).await {
            Ok(r) => r,
            Err(msg) => CallToolResult::error(vec![ContentBlock::text(msg)]),
        };
        Ok(result.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{Effect, OPS};

    #[test]
    fn every_tool_wraps_a_catalog_operation_with_the_same_effect() {
        let tools = tools();
        assert_eq!(tools.len(), TOOL_OPS.len());
        for t in &tools {
            let id = t
                .meta
                .as_ref()
                .and_then(|m| m.0.get("atrium/operation"))
                .and_then(|v| v.as_str())
                .unwrap_or_else(|| panic!("{} is not in TOOL_OPS", t.name));
            let op = OPS
                .iter()
                .find(|o| o.id == id)
                .unwrap_or_else(|| panic!("{id} is not in the catalog"));
            let read_only = t.annotations.as_ref().and_then(|a| a.read_only_hint);
            assert_eq!(read_only, Some(op.effect == Effect::Read), "{}", t.name);
        }
    }
}
