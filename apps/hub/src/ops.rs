//! The operation catalog: every `/v1` operation the hub offers, with its
//! id, route, scope, effect and request/response types (ADR 0012).
//!
//! It is the API's contract. [`crate::api::routes`] mounts exactly these
//! operations, `GET /v1/openapi.json` ([`document`]) is generated from
//! them, the `atrium` CLI discovers and calls operations by id from that
//! document, and each MCP tool names the operation it wraps. A new
//! operation goes here first; everything else follows from it.
//!
//! Ids are `<resource>.<verb>` (`tasks.list`, `suggestions.accept`). The
//! verbs are the same for every resource where they apply: `list`, `get`,
//! `create`, `update`, plus named actions (`accept`, `dismiss`) and views
//! (`tasks.today`).

use std::sync::OnceLock;

use atrium_core::api::{
    AcceptRequest, AcceptResponse, ApiError, CalendarStatus, CaptureRequest, CaptureResponse,
    CreateMeetingRequest, CreateSuggestionRequest, CreateTaskRequest, DatabaseInfo,
    DeleteMeetingQuery, DeleteTaskQuery, FinishHandoffJob, FormOptions, HandoffJob,
    HandoffJobRequest, HandoffJobs, HandoffMachine, HandoffRequest, HubEvent, LlmInput,
    LlmInputRequest, LocalJobsStatus, MachineReport, MachinesResponse, MeetingItem, MeetingList,
    MeetingListQuery, MeetingWriteResult, MessageItem, MessageList, MessageListQuery, ProjectInfo,
    ProjectsQuery, ProjectsResponse, SearchResponse, TaskBody, TaskItem, TaskList, TaskListQuery,
    TaskReview, TaskReviewQuery, TodayResponse, UpdateMeetingRequest, UpdateProjectRequest,
    UpdateTaskRequest, WriteResult,
};
use atrium_core::inbox::{
    AcceptItemRequest, AddInboxItemRequest, CompleteItemRequest, FeedbackRequest, InboxDecision,
    InboxHandoffRequest, InboxItem, InboxListQuery, PushNoteRequest, ReturnItemRequest,
    SkipEmailRequest, SkippedEmail, SkippedQuery, SnoozeRequest,
};
use atrium_core::knowledge::{
    AppendKnowledgeRequest, CreateKnowledgeRequest, DeleteKnowledgeQuery, KnowledgeBody,
    KnowledgeDocument, KnowledgeDocumentList, KnowledgeGetQuery, KnowledgeListQuery,
    KnowledgeRefreshReport, KnowledgeSearchQuery, KnowledgeSourceList, KnowledgeWriteResult,
    MoveKnowledgeRequest, RefreshKnowledgeRequest, UpdateKnowledgeRequest,
};
use atrium_core::suggestion::Suggestion;
use axum::routing::MethodFilter;
use schemars::generate::{SchemaGenerator, SchemaSettings};
use schemars::{JsonSchema, Schema};
use serde_json::{Map, Value, json};

use crate::api::SuggestionListQuery;
use crate::tasks::SyncStatus;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    Get,
    Post,
    Patch,
    Delete,
}

impl Method {
    pub fn filter(self) -> MethodFilter {
        match self {
            Self::Get => MethodFilter::GET,
            Self::Post => MethodFilter::POST,
            Self::Patch => MethodFilter::PATCH,
            Self::Delete => MethodFilter::DELETE,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Get => "get",
            Self::Post => "post",
            Self::Patch => "patch",
            Self::Delete => "delete",
        }
    }
}

/// What an operation changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Changes nothing.
    Read,
    /// Changes only the hub's own state (inbox items, archived projects).
    Local,
    /// Writes to an external system, through the outbox and the audit log.
    External,
}

impl Effect {
    fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Local => "local",
            Self::External => "external",
        }
    }
}

type SchemaFn = fn(&mut SchemaGenerator) -> Schema;

/// What a successful call answers.
#[derive(Clone, Copy)]
pub enum Answer {
    Json(SchemaFn),
    /// Server-Sent Events, each `data:` one of these as JSON.
    Events(SchemaFn),
}

#[derive(Clone, Copy)]
pub struct Op {
    pub id: &'static str,
    pub method: Method,
    pub path: &'static str,
    pub summary: &'static str,
    /// The scope it needs, as `atrium-hub token create --scope` takes it.
    pub scope: &'static str,
    pub effect: Effect,
    /// Query parameters, as one struct (its inline schema).
    pub query: Option<SchemaFn>,
    /// The JSON request body.
    pub body: Option<SchemaFn>,
    pub answer: Answer,
}

impl Op {
    pub fn resource(&self) -> &'static str {
        self.id.split_once('.').map_or(self.id, |(r, _)| r)
    }
}

fn s<T: JsonSchema>(g: &mut SchemaGenerator) -> Schema {
    g.subschema_for::<T>()
}

/// The schema itself rather than a reference: for query structs, which
/// become parameters and need no entry in `components`.
fn inline<T: JsonSchema>(g: &mut SchemaGenerator) -> Schema {
    T::json_schema(g)
}

/// Any JSON value.
fn any(_: &mut SchemaGenerator) -> Schema {
    Schema::default()
}

const fn op(
    id: &'static str,
    method: Method,
    path: &'static str,
    scope: &'static str,
    effect: Effect,
    answer: Answer,
    summary: &'static str,
) -> Op {
    Op {
        id,
        method,
        path,
        summary,
        scope,
        effect,
        query: None,
        body: None,
        answer,
    }
}

const fn query(mut o: Op, q: SchemaFn) -> Op {
    o.query = Some(q);
    o
}

const fn body(mut o: Op, b: SchemaFn) -> Op {
    o.body = Some(b);
    o
}

use Answer::{Events, Json};
use Effect::{External, Local, Read};
use Method::{Delete, Get, Patch, Post};

/// Every operation, grouped by resource.
pub const OPS: &[Op] = &[
    op(
        "tasks.today",
        Get,
        "/v1/today",
        "tasks:read",
        Read,
        Json(s::<TodayResponse>),
        "The user's open tasks due today or overdue, with today's date and time zone",
    ),
    query(
        op(
            "tasks.list",
            Get,
            "/v1/tasks",
            "tasks:read",
            Read,
            Json(s::<TaskList>),
            "Find tasks in the cache (open ones unless include_done), each with its size, parent task, subtasks and their progress, and the tasks it is blocked by and blocking",
        ),
        inline::<TaskListQuery>,
    ),
    query(
        op(
            "tasks.review",
            Get,
            "/v1/tasks/review",
            "tasks:read",
            Read,
            Json(s::<TaskReview>),
            "What in a project's tasks needs attention: overdue, stale, unassigned, idle, blocked or unblocked open tasks and those without a status, counts, and recently done ones",
        ),
        inline::<TaskReviewQuery>,
    ),
    op(
        "tasks.get",
        Get,
        "/v1/tasks/{ref}",
        "tasks:read",
        Read,
        Json(s::<TaskItem>),
        "One task by its ref, with the database's other properties",
    ),
    op(
        "tasks.body",
        Get,
        "/v1/tasks/{ref}/body",
        "tasks:read",
        Read,
        Json(s::<TaskBody>),
        "A task's page body as Markdown, read from Notion now, and whether it can be replaced",
    ),
    body(
        op(
            "tasks.create",
            Post,
            "/v1/tasks",
            "tasks:write:<account>",
            External,
            Json(s::<WriteResult>),
            "Create a task the user asked for, or a subtask of another, with its status (through the outbox)",
        ),
        s::<CreateTaskRequest>,
    ),
    body(
        op(
            "tasks.update",
            Patch,
            "/v1/tasks/{ref}",
            "tasks:write:<account>",
            External,
            Json(s::<WriteResult>),
            "Change a task's title, status, priority, due date, assignees, project, size, parent task, subtasks and their order, the tasks it is blocked by, other properties or page body (through the outbox)",
        ),
        s::<UpdateTaskRequest>,
    ),
    body(
        op(
            "tasks.handoff",
            Post,
            "/v1/tasks/{ref}/handoff",
            "tasks:write:<account>",
            Local,
            Json(s::<TaskItem>),
            "Record that a task was handed off to an agent thread (a T3 thread started from the Atrium app); it becomes the task's `thread` on every device (Notion is not changed)",
        ),
        s::<HandoffRequest>,
    ),
    body(
        op(
            "tasks.handoff.request",
            Post,
            "/v1/tasks/{ref}/handoff/request",
            "tasks:write:<account>",
            Local,
            Json(s::<HandoffJob>),
            "Ask a machine (an Atrium app with T3, from `handoff.machines`) to hand the task off: it starts the T3 thread and records it; follow the job with `handoff.jobs.get` or the `handoff.changed` event",
        ),
        s::<HandoffJobRequest>,
    ),
    op(
        "handoff.machines",
        Get,
        "/v1/handoff/machines",
        "tasks:read",
        Read,
        Json(s::<MachinesResponse>),
        "The machines that can start hand-offs: their models, the repositories they have, whether they are online and when they were last used",
    ),
    body(
        op(
            "handoff.machines.report",
            Post,
            "/v1/handoff/machines/{machine}",
            "tasks:write",
            Local,
            Json(s::<HandoffMachine>),
            "A machine reports itself (the Atrium app does this every minute): its models, repositories and when it was last used",
        ),
        s::<MachineReport>,
    ),
    op(
        "handoff.jobs.pending",
        Get,
        "/v1/handoff/machines/{machine}/jobs",
        "tasks:write",
        Read,
        Json(s::<HandoffJobs>),
        "A machine's hand-off jobs waiting to start",
    ),
    op(
        "handoff.jobs.get",
        Get,
        "/v1/handoff/jobs/{job}",
        "tasks:read:<account>",
        Read,
        Json(s::<HandoffJob>),
        "One hand-off job: pending, claimed, started (with its thread) or failed (with the error)",
    ),
    op(
        "handoff.jobs.claim",
        Post,
        "/v1/handoff/jobs/{job}/claim",
        "tasks:write:<account>",
        Local,
        Json(s::<HandoffJob>),
        "The machine takes a pending job before it starts the thread; a second claim is refused (409)",
    ),
    body(
        op(
            "handoff.jobs.finish",
            Post,
            "/v1/handoff/jobs/{job}/finish",
            "tasks:write:<account>",
            Local,
            Json(s::<HandoffJob>),
            "The machine says how a job went: the thread it started (recorded as the task's thread) or why it could not",
        ),
        s::<FinishHandoffJob>,
    ),
    query(
        op(
            "tasks.delete",
            Delete,
            "/v1/tasks/{ref}",
            "tasks:write:<account>",
            External,
            Json(s::<WriteResult>),
            "Delete a task the user asked to delete (Notion: to the trash, where it can be restored) through the outbox",
        ),
        inline::<DeleteTaskQuery>,
    ),
    query(
        op(
            "projects.list",
            Get,
            "/v1/projects",
            "tasks:read",
            Read,
            Json(s::<ProjectsResponse>),
            "Projects, their task databases (with refs, writability and status options) and people; archived projects only with include_archived",
        ),
        inline::<ProjectsQuery>,
    ),
    body(
        op(
            "projects.update",
            Patch,
            "/v1/projects/{project}",
            "tasks:write:<account>",
            Local,
            Json(s::<ProjectInfo>),
            "Archive or restore a project the user asked to: an archived project, its tasks, calendar entries and pages are hidden from every list unless asked for (Notion is not changed)",
        ),
        s::<UpdateProjectRequest>,
    ),
    op(
        "databases.get",
        Get,
        "/v1/databases/{ref}",
        "tasks:read",
        Read,
        Json(s::<DatabaseInfo>),
        "One task database with every property: type, which field it fills, writability and options",
    ),
    query(
        op(
            "suggestions.list",
            Get,
            "/v1/suggestions",
            "suggestions:review",
            Read,
            Json(s::<Vec<Suggestion>>),
            "Suggestions by status, newest first. An alias of inbox.list for items that create a task, until every client uses inbox.*",
        ),
        inline::<SuggestionListQuery>,
    ),
    op(
        "suggestions.get",
        Get,
        "/v1/suggestions/{id}",
        "suggestions:review",
        Read,
        Json(s::<Suggestion>),
        "One suggestion",
    ),
    body(
        op(
            "suggestions.create",
            Post,
            "/v1/suggestions",
            "suggestions:write",
            Local,
            Json(s::<Suggestion>),
            "Propose a task the user did not ask for; it waits for review. An alias of inbox.add",
        ),
        s::<CreateSuggestionRequest>,
    ),
    body(
        op(
            "suggestions.accept",
            Post,
            "/v1/suggestions/{id}/accept",
            "suggestions:review",
            External,
            Json(s::<AcceptResponse>),
            "Accept a suggestion as the user submitted it: writes the task. An alias of inbox.accept",
        ),
        s::<AcceptRequest>,
    ),
    op(
        "suggestions.dismiss",
        Post,
        "/v1/suggestions/{id}/dismiss",
        "suggestions:review",
        Local,
        Json(s::<Suggestion>),
        "Dismiss a suggestion. An alias of inbox.dismiss",
    ),
    query(
        op(
            "inbox.list",
            Get,
            "/v1/inbox",
            "inbox:read",
            Read,
            Json(s::<Vec<InboxItem>>),
            "Inbox items, newest first: ready ones unless `state` says otherwise, snoozed ones with `snoozed_until` set",
        ),
        inline::<InboxListQuery>,
    ),
    op(
        "inbox.get",
        Get,
        "/v1/inbox/{id}",
        "inbox:read",
        Read,
        Json(s::<InboxItem>),
        "One inbox item",
    ),
    body(
        op(
            "inbox.add",
            Post,
            "/v1/inbox",
            "inbox:add",
            Local,
            Json(s::<InboxItem>),
            "Add one thing for the user to decide: a suggestion with one action (create a task, change a task, create a calendar event), or a meeting note. Agents propose here instead of writing",
        ),
        s::<AddInboxItemRequest>,
    ),
    body(
        op(
            "inbox.accept",
            Post,
            "/v1/inbox/{id}/accept",
            "inbox:review",
            External,
            Json(s::<InboxDecision>),
            "Accept a suggestion: writes exactly what it shows, with the user's edits",
        ),
        s::<AcceptItemRequest>,
    ),
    body(
        op(
            "inbox.complete",
            Post,
            "/v1/inbox/{id}/complete",
            "inbox:add",
            External,
            Json(s::<InboxDecision>),
            "Apply an item handed off to you, with the changes the user asked for in their comment; nothing else. A meeting note you processed is completed without an action, once its items are added",
        ),
        s::<CompleteItemRequest>,
    ),
    op(
        "inbox.dismiss",
        Post,
        "/v1/inbox/{id}/dismiss",
        "inbox:review",
        Local,
        Json(s::<InboxItem>),
        "Dismiss an item",
    ),
    body(
        op(
            "inbox.snooze",
            Post,
            "/v1/inbox/{id}/snooze",
            "inbox:review",
            Local,
            Json(s::<InboxItem>),
            "Hide a ready item until a time, or bring it back",
        ),
        s::<SnoozeRequest>,
    ),
    body(
        op(
            "inbox.feedback",
            Post,
            "/v1/inbox/{id}/feedback",
            "inbox:review",
            Local,
            Json(s::<InboxItem>),
            "Say why an item is wrong, usually right after dismissing it: a reason (`not_for_me`, `already_done`, `wrong_details`, `automated`), a comment, or neither to clear it. Email classification learns from it (ADR 0034)",
        ),
        s::<FeedbackRequest>,
    ),
    body(
        op(
            "inbox.handoff",
            Post,
            "/v1/inbox/{id}/handoff",
            "inbox:review",
            Local,
            Json(s::<InboxItem>),
            "Record the agent thread a suggestion was handed off to, with the user's comment: it leaves the Inbox until the agent completes or returns it. On a meeting note, the same as `inbox.process_note`",
        ),
        s::<InboxHandoffRequest>,
    ),
    body(
        op(
            "inbox.handoff.request",
            Post,
            "/v1/inbox/{id}/handoff/request",
            "inbox:review",
            Local,
            Json(s::<HandoffJob>),
            "Ask a machine (from `handoff.machines`) to hand a suggestion off with the user's comment (`note`): it starts the T3 thread, and the item leaves the Inbox once it has; follow the job with `handoff.jobs.get` or the `handoff.changed` event",
        ),
        s::<HandoffJobRequest>,
    ),
    body(
        op(
            "inbox.return",
            Post,
            "/v1/inbox/{id}/return",
            "inbox:add",
            Local,
            Json(s::<InboxItem>),
            "Give an item handed off to you back to the Inbox, saying why",
        ),
        s::<ReturnItemRequest>,
    ),
    body(
        op(
            "inbox.push_note",
            Post,
            "/v1/inbox/{id}/push",
            "inbox:review",
            External,
            Json(s::<InboxItem>),
            "Push a meeting note's summary to Notion, under AI Summary: on the entry it matched, another one, or a new entry for a meeting Notion doesn't have (through the outbox)",
        ),
        s::<PushNoteRequest>,
    ),
    body(
        op(
            "inbox.process_note",
            Post,
            "/v1/inbox/{id}/process",
            "inbox:review",
            Local,
            Json(s::<InboxItem>),
            "Record the agent thread processing a meeting note: the agent adds one item per action under the note, then completes it with `inbox.complete` (or returns it). A note processed before, done or not, is processed again; a done one is ready again until the agent is finished",
        ),
        s::<InboxHandoffRequest>,
    ),
    query(
        op(
            "inbox.skipped",
            Get,
            "/v1/inbox/skipped",
            "inbox:read",
            Read,
            Json(s::<Vec<SkippedEmail>>),
            "The Skipped log: email the classifier found nothing to do in, newest first",
        ),
        inline::<SkippedQuery>,
    ),
    body(
        op(
            "inbox.skip",
            Post,
            "/v1/inbox/skipped",
            "inbox:add",
            Local,
            Json(s::<SkippedEmail>),
            "Log an email with nothing to do in it, and why",
        ),
        s::<SkipEmailRequest>,
    ),
    op(
        "inbox.promote",
        Post,
        "/v1/inbox/skipped/{skipped}/promote",
        "inbox:review",
        Local,
        Json(s::<InboxItem>),
        "Make an inbox item from a skipped email the classifier missed",
    ),
    body(
        op(
            "captures.create",
            Post,
            "/v1/captures",
            "capture",
            Local,
            Json(s::<CaptureResponse>),
            "Turn captured text into a suggestion, with guessed fields",
        ),
        s::<CaptureRequest>,
    ),
    op(
        "form_options.get",
        Get,
        "/v1/form-options",
        "capture",
        Read,
        Json(s::<FormOptions>),
        "What the capture form can offer: writable targets, projects, people",
    ),
    body(
        op(
            "debug.llm_input",
            Post,
            "/v1/debug/llm-input",
            "capture",
            Read,
            Json(s::<LlmInput>),
            "The model input a capture would produce, without calling the model",
        ),
        s::<LlmInputRequest>,
    ),
    query(
        op(
            "knowledge.search",
            Get,
            "/v1/search",
            "search",
            Read,
            Json(s::<SearchResponse>),
            "Search the knowledge base (Notion pages and databases of every knowledge source: decisions, plans, notes) for background; the best section of each document, with its id, path, source and properties. Filter by project, source, path or document (`under`), property (`where=Name=Value`, repeatable), parent, kind or database",
        ),
        inline::<KnowledgeSearchQuery>,
    ),
    query(
        op(
            "knowledge.list",
            Get,
            "/v1/knowledge/documents",
            "search",
            Read,
            Json(s::<KnowledgeDocumentList>),
            "Browse knowledge documents in path order, paged, with the search filters: everything under a source, path or document, the children of one, or a database's rows with a property value",
        ),
        inline::<KnowledgeListQuery>,
    ),
    query(
        op(
            "knowledge.get",
            Get,
            "/v1/knowledge/documents/{document}",
            "search",
            Read,
            Json(s::<KnowledgeDocument>),
            "One knowledge document by id, Notion URL or page id: its Markdown (or one heading's section), properties, path, source, parent, children and headings. For reading; before editing a body, read it with knowledge.body",
        ),
        inline::<KnowledgeGetQuery>,
    ),
    op(
        "knowledge.sources",
        Get,
        "/v1/knowledge/sources",
        "search",
        Read,
        Json(s::<KnowledgeSourceList>),
        "The knowledge sources: what each holds and what to write there (purpose), its state, document count and last crawl",
    ),
    body(
        op(
            "knowledge.refresh",
            Post,
            "/v1/knowledge/refresh",
            "search",
            Local,
            Json(s::<KnowledgeRefreshReport>),
            "Read a document, a source, or everything the token may read from Notion again now, instead of waiting for the next crawl (changes only the hub's index; waits up to about 40 s)",
        ),
        s::<RefreshKnowledgeRequest>,
    ),
    // ---- Knowledge writes (ADR 0040): safe, risky (ask first), destructive (always ask) ----
    op(
        "knowledge.body",
        Get,
        "/v1/knowledge/documents/{document}/body",
        "search",
        Read,
        Json(s::<KnowledgeBody>),
        "A knowledge document's page body as Markdown, read from Notion now, for editing: whether it can be replaced, and the version to pass back",
    ),
    body(
        op(
            "knowledge.create",
            Post,
            "/v1/knowledge/documents",
            "knowledge:write:<account>",
            External,
            Json(s::<KnowledgeWriteResult>),
            "Safe: create a knowledge page under a source or a document, or a row in a database of the knowledge base, with a Markdown body and, for rows, properties by name (through the outbox; indexed at once)",
        ),
        s::<CreateKnowledgeRequest>,
    ),
    body(
        op(
            "knowledge.append",
            Post,
            "/v1/knowledge/documents/{document}/append",
            "knowledge:write:<account>",
            External,
            Json(s::<KnowledgeWriteResult>),
            "Safe: add Markdown at the end of a knowledge document's body; nothing is lost (through the outbox)",
        ),
        s::<AppendKnowledgeRequest>,
    ),
    body(
        op(
            "knowledge.update",
            Patch,
            "/v1/knowledge/documents/{document}",
            "knowledge:write:<account>",
            External,
            Json(s::<KnowledgeWriteResult>),
            "Risky, only after the user said yes: replace a knowledge document's body (with the version knowledge.body gave), change its title or a row's properties; needs expect_title (through the outbox)",
        ),
        s::<UpdateKnowledgeRequest>,
    ),
    body(
        op(
            "knowledge.move",
            Post,
            "/v1/knowledge/documents/{document}/move",
            "knowledge:write:<account>",
            External,
            Json(s::<KnowledgeWriteResult>),
            "Risky, only after the user said yes: move a knowledge page under another page of the knowledge base; needs expect_title (through the outbox)",
        ),
        s::<MoveKnowledgeRequest>,
    ),
    query(
        op(
            "knowledge.delete",
            Delete,
            "/v1/knowledge/documents/{document}",
            "knowledge:write:<account>",
            External,
            Json(s::<KnowledgeWriteResult>),
            "Destructive, ask the user every time: move one knowledge document to Notion's trash (restorable); needs expect_title, refused for a source's root and, without with_children, for a document with sub-pages (through the outbox)",
        ),
        inline::<DeleteKnowledgeQuery>,
    ),
    op(
        "sync.status",
        Get,
        "/v1/sync-status",
        "tasks:read",
        Read,
        Json(s::<Vec<SyncStatus>>),
        "Sync state per task database (diagnostics)",
    ),
    op(
        "local_jobs.status",
        Get,
        "/v1/local-jobs",
        "inbox:read",
        Read,
        Json(s::<LocalJobsStatus>),
        "How many local-only AI jobs (email classification) wait on the hub for the Mac's model, per kind, and since when the model has been unreachable",
    ),
    query(
        op(
            "meetings.list",
            Get,
            "/v1/meetings",
            "meetings:read",
            Read,
            Json(s::<MeetingList>),
            "Calendar entries (Notion calendars, shown Google calendars) in a date window",
        ),
        inline::<MeetingListQuery>,
    ),
    op(
        "meetings.get",
        Get,
        "/v1/meetings/{ref}",
        "meetings:read",
        Read,
        Json(s::<MeetingItem>),
        "One calendar entry by its ref",
    ),
    query(
        op(
            "messages.list",
            Get,
            "/v1/messages",
            "messages:read",
            Read,
            Json(s::<MessageList>),
            "Email the hub read (personal Gmail), newest first, without bodies",
        ),
        inline::<MessageListQuery>,
    ),
    body(
        op(
            "email.classify",
            Post,
            "/v1/email/classify",
            "inbox:add",
            Read,
            Json(s::<atrium_ai::email::Decision>),
            "Classify one email on the Mac's local models (ADR 0033): skipped with a label and reason, or the items it asks for; nothing is stored. 503 while the Mac is away",
        ),
        s::<atrium_ai::email::Email>,
    ),
    op(
        "messages.get",
        Get,
        "/v1/messages/{ref}",
        "messages:read",
        Read,
        Json(s::<MessageItem>),
        "One email by its ref, with its plain-text body while it is kept (about 90 days)",
    ),
    body(
        op(
            "meetings.create",
            Post,
            "/v1/meetings",
            "meetings:write:<account>",
            External,
            Json(s::<MeetingWriteResult>),
            "Create a calendar entry the user asked for (through the outbox)",
        ),
        s::<CreateMeetingRequest>,
    ),
    body(
        op(
            "meetings.update",
            Patch,
            "/v1/meetings/{ref}",
            "meetings:write:<account>",
            External,
            Json(s::<MeetingWriteResult>),
            "Change a calendar entry's title, time, kind, project, attendees or location (through the outbox)",
        ),
        s::<UpdateMeetingRequest>,
    ),
    query(
        op(
            "meetings.delete",
            Delete,
            "/v1/meetings/{ref}",
            "meetings:write:<account>",
            External,
            Json(s::<MeetingWriteResult>),
            "Delete a calendar entry (Notion: to the trash) through the outbox",
        ),
        inline::<DeleteMeetingQuery>,
    ),
    op(
        "calendar.status",
        Get,
        "/v1/calendar-status",
        "meetings:read",
        Read,
        Json(s::<CalendarStatus>),
        "Calendars (refs, names, time zones, writability, sync state) and the Google projection",
    ),
    op(
        "events.stream",
        Get,
        "/v1/events",
        "events",
        Read,
        Events(s::<HubEvent>),
        "Live events as Server-Sent Events: ids of what changed, not content",
    ),
    op(
        "openapi.get",
        Get,
        "/v1/openapi.json",
        "any token",
        Read,
        Json(any),
        "This document: every operation, its scope and its types",
    ),
];

/// What a path parameter is.
fn path_param(name: &str) -> Value {
    match name {
        "ref" => json!({
            "name": "ref", "in": "path", "required": true,
            "description": "A ref, `<connector>:<account>:<container>:<id>`: a task's from tasks.list or tasks.today, a meeting's from meetings.list. Tasks also take their key (`VOP-42`), a Notion page URL or a page id. Pass it unchanged.",
            "schema": { "type": "string" }
        }),
        "id" => json!({
            "name": "id", "in": "path", "required": true,
            "description": "A suggestion's or an inbox item's id.",
            "schema": { "type": "string", "format": "uuid" }
        }),
        "skipped" => json!({
            "name": "skipped", "in": "path", "required": true,
            "description": "A skipped email's id from inbox.skipped.",
            "schema": { "type": "integer", "format": "int64" }
        }),
        "project" => json!({
            "name": "project", "in": "path", "required": true,
            "description": "A project id from projects.list.",
            "schema": { "type": "string" }
        }),
        "machine" => json!({
            "name": "machine", "in": "path", "required": true,
            "description": "A machine id from handoff.machines.",
            "schema": { "type": "string" }
        }),
        "document" => json!({
            "name": "document", "in": "path", "required": true,
            "description": "A knowledge document: its id (`notion:<account>:<page id>`) from knowledge.search or knowledge.list, a Notion page URL or a page id.",
            "schema": { "type": "string" }
        }),
        "job" => json!({
            "name": "job", "in": "path", "required": true,
            "description": "A hand-off job id.",
            "schema": { "type": "integer", "format": "int64" }
        }),
        other => panic!("path parameter {{{other}}} is not described in ops::path_param"),
    }
}

fn path_params(path: &str) -> Vec<Value> {
    path.split('{')
        .skip(1)
        .filter_map(|s| s.split_once('}'))
        .map(|(name, _)| path_param(name))
        .collect()
}

/// A query struct's fields as OpenAPI query parameters.
fn query_params(g: &mut SchemaGenerator, q: SchemaFn) -> Vec<Value> {
    let schema = q(g).to_value();
    let required: Vec<&str> = schema["required"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let Some(props) = schema["properties"].as_object() else {
        return Vec::new();
    };
    props
        .iter()
        .map(|(name, prop)| {
            let mut prop = prop.clone();
            let obj = prop.as_object_mut();
            let description = obj
                .and_then(|p| {
                    if p.get("default").is_some_and(Value::is_null) {
                        p.remove("default");
                    }
                    p.remove("description")
                })
                .unwrap_or(Value::Null);
            // `Option<T>` is `[T, "null"]`; a query parameter is just absent.
            if let Some(types) = prop.get("type").and_then(Value::as_array) {
                let types: Vec<Value> = types.iter().filter(|t| *t != "null").cloned().collect();
                prop["type"] = match types.as_slice() {
                    [one] => one.clone(),
                    _ => Value::Array(types),
                };
            }
            let mut p = json!({
                "name": name,
                "in": "query",
                "required": required.contains(&name.as_str()),
                "schema": prop,
            });
            if !description.is_null() {
                p["description"] = description;
            }
            p
        })
        .collect()
}

fn operation(g: &mut SchemaGenerator, o: &Op) -> Value {
    let mut parameters = path_params(o.path);
    if let Some(q) = o.query {
        parameters.extend(query_params(g, q));
    }
    let (content_type, schema, what) = match o.answer {
        Json(f) => ("application/json", f(g), "OK"),
        Events(f) => (
            "text/event-stream",
            f(g),
            "A stream of Server-Sent Events: `event:` the type, `data:` this as JSON",
        ),
    };
    let mut v = json!({
        "operationId": o.id,
        "summary": o.summary,
        "description": format!("Scope: `{}`. Effect: {}.", o.scope, o.effect.name()),
        "tags": [o.resource()],
        "x-atrium-scope": o.scope,
        "x-atrium-effect": o.effect.name(),
        "responses": {
            "200": {
                "description": what,
                "content": { content_type: { "schema": schema } }
            },
            "default": {
                "description": "An error: 400 bad input, 401 bad token, 403 missing scope, 404 unknown, 409 read-only account or unwritable database, 503 unavailable",
                "content": { "application/json": { "schema": s::<ApiError>(g) } }
            }
        }
    });
    if !parameters.is_empty() {
        v["parameters"] = Value::Array(parameters);
    }
    if let Some(b) = o.body {
        v["requestBody"] = json!({
            "required": true,
            "content": { "application/json": { "schema": b(g) } }
        });
    }
    v
}

fn build() -> Value {
    let mut g = SchemaSettings::draft2020_12()
        .with(|s| {
            s.definitions_path = "/components/schemas".into();
            s.meta_schema = None;
        })
        .into_generator();
    let mut paths = Map::new();
    for o in OPS {
        let item = paths
            .entry(o.path)
            .or_insert_with(|| Value::Object(Map::new()));
        item[o.method.key()] = operation(&mut g, o);
    }
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "Atrium hub API",
            "version": env!("CARGO_PKG_VERSION"),
            "description": "Every operation of the Atrium hub. Each one needs `Authorization: Bearer <token>` and the scope named in its description; results only cover the accounts the token may read. Generated from the hub's operation catalog (apps/hub/src/ops.rs, ADR 0012)."
        },
        "security": [{ "bearer": [] }],
        "paths": paths,
        "components": {
            "securitySchemes": { "bearer": { "type": "http", "scheme": "bearer" } },
            "schemas": g.take_definitions(true),
        }
    })
}

/// The OpenAPI 3.1 document for every operation in [`OPS`].
pub fn document() -> &'static Value {
    static DOC: OnceLock<Value> = OnceLock::new();
    DOC.get_or_init(build)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn ids_and_routes_are_unique_and_well_formed() {
        let mut ids = HashSet::new();
        let mut routes = HashSet::new();
        for o in OPS {
            assert!(ids.insert(o.id), "duplicate id {}", o.id);
            assert!(
                routes.insert((o.path, o.method)),
                "duplicate route {}",
                o.path
            );
            let (resource, verb) = o.id.split_once('.').expect("<resource>.<verb>");
            assert!(!resource.is_empty() && !verb.is_empty(), "{}", o.id);
            assert!(o.path.starts_with("/v1/"), "{}", o.path);
            assert_eq!(
                o.body.is_some(),
                o.method != Get
                    && !matches!(
                        o.id,
                        "suggestions.dismiss"
                            | "inbox.dismiss"
                            | "inbox.promote"
                            | "meetings.delete"
                            | "tasks.delete"
                            | "knowledge.delete"
                            | "handoff.jobs.claim"
                    ),
                "{}: writes take a body, reads do not",
                o.id
            );
        }
    }

    #[test]
    fn the_document_resolves_every_reference() {
        let doc = document();
        let schemas = doc["components"]["schemas"].as_object().unwrap();
        let text = doc.to_string();
        for part in text.split("\"$ref\":\"#/components/schemas/").skip(1) {
            let name = part.split('"').next().unwrap();
            assert!(schemas.contains_key(name), "missing schema {name}");
        }
        let list = &doc["paths"]["/v1/tasks"]["get"];
        assert_eq!(list["operationId"], "tasks.list");
        let names: Vec<&str> = list["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"due_on_or_before"), "{names:?}");
        let search = doc["paths"]["/v1/search"]["get"]["parameters"]
            .as_array()
            .unwrap();
        let q = search.iter().find(|p| p["name"] == "q").unwrap();
        assert_eq!(q["required"], true);
        assert_eq!(
            doc["paths"]["/v1/tasks/{ref}"]["patch"]["parameters"][0]["in"],
            "path"
        );
    }

    /// The copy in the wiki (`docs/api/openapi.json`) is the published
    /// contract. Regenerate it with
    /// `ATRIUM_UPDATE_OPENAPI=1 cargo test -p atrium-hub openapi`.
    #[test]
    fn openapi_copy_in_the_docs_is_current() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/api/openapi.json");
        let fresh = format!("{}\n", serde_json::to_string_pretty(document()).unwrap());
        if std::env::var_os("ATRIUM_UPDATE_OPENAPI").is_some() {
            std::fs::write(path, &fresh).unwrap();
            return;
        }
        let saved = std::fs::read_to_string(path).unwrap_or_default();
        assert!(
            saved == fresh,
            "docs/api/openapi.json is out of date: run \
             `ATRIUM_UPDATE_OPENAPI=1 cargo test -p atrium-hub openapi` and commit it"
        );
    }
}
