//! `atrium`: the hub's `/v1` API from a shell (ADR 0012).
//!
//! Agents with a shell (Claude Code, Codex, T3) use it instead of MCP
//! when they want to compose calls: list, filter with `jq`, write back.
//! Scripts and people use it the same way. Every answer is the hub's JSON
//! on stdout, so it pipes.
//!
//! - Shortcuts for the common operations: `today`, `tasks ...`,
//!   `projects`, `inbox ...`, `search`, `meetings ...`, `calendars`,
//!   `events`.
//! - `ops` lists every operation the hub offers, read live from
//!   `/v1/openapi.json`, and `ops <id>` shows one with its types.
//! - `call <id> key=value ...` calls any operation by id, so new hub
//!   operations need no CLI release.
//!
//! `today`, `tasks list` and `tasks review` also print a table (`--format table`): a
//! fifth of the tokens, for agents that read the list rather than pipe
//! it. Its `id` column holds each task's key (`VOP-42`), which the hub
//! accepts wherever it takes a ref.
//!
//! The hub is `$ATRIUM_URL` (default `http://hermes-live:7410`). The token
//! comes from the first of: the env var named by `--token-env` (default
//! `ATRIUM_TOKEN`); on macOS, the keychain item `--keychain-service`
//! (default `atrium-mcp`); the file `--token-file` (default
//! `~/.config/atrium/token`, under `%USERPROFILE%` on Windows). The fallbacks are for agents whose shells
//! drop env vars named like secrets (Codex does). Exit codes: 0 ok, 1 usage or local error, 2 the hub
//! refused the request (4xx), 3 the hub is unreachable.

use std::collections::BTreeSet;
use std::io::{IsTerminal, Read};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, bail};
use atrium_client::{ClientError, HubClient, segment};
use atrium_core::api::{
    CreateMeetingRequest, CreateSuggestionRequest, CreateTaskRequest, DeleteTaskQuery,
    HandoffJobRequest, HandoffJobState, HandoffMode, MeetingListQuery, ProjectsQuery, TaskItem,
    TaskLink, TaskListQuery, TaskReview, TaskReviewQuery, UpdateMeetingRequest,
    UpdateProjectRequest, UpdateTaskRequest,
};
use atrium_core::inbox::{
    AcceptItemRequest, AddInboxItemRequest, CompleteItemRequest, InboxItem, InboxListQuery,
    ItemKind, ReturnItemRequest, SkippedQuery, SnoozeRequest,
};
use atrium_core::model::{EventKind, Priority, TaskDraft, TaskSize, TaskStatus};
use atrium_core::suggestion::{Action, Origin, SuggestionStatus};
use chrono::{DateTime, FixedOffset, NaiveDate, TimeDelta};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::{Map, Value, json};
use uuid::Uuid;

#[derive(Parser)]
#[command(
    name = "atrium",
    version,
    about = "The Atrium hub's API from a shell. Prints the hub's JSON.",
    after_help = "Discover everything the hub can do with `atrium ops`, then \
                  `atrium ops <id>` and `atrium call <id> ...`."
)]
struct Cli {
    /// The hub's base URL.
    #[arg(long, env = "ATRIUM_URL", default_value = "http://hermes-live:7410")]
    url: String,
    /// Name of the env var holding the API token.
    #[arg(long, default_value = "ATRIUM_TOKEN")]
    token_env: String,
    /// macOS keychain item (generic password) to read the token from when
    /// the env var is unset.
    #[arg(long, env = "ATRIUM_KEYCHAIN_SERVICE", default_value = "atrium-mcp")]
    keychain_service: String,
    /// File to read the token from when neither the env var nor the
    /// keychain has it. Default `~/.config/atrium/token`.
    #[arg(long, env = "ATRIUM_TOKEN_FILE")]
    token_file: Option<PathBuf>,
    /// Seconds to wait for one request (writes wait up to 20 s for Notion).
    #[arg(long, default_value_t = 60)]
    timeout: u64,
    /// One line of JSON per answer, even on a terminal.
    #[arg(long)]
    compact: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Your open tasks due today or overdue, with today's date (tasks.today).
    Today {
        #[arg(long, value_enum, default_value_t = Format::Json)]
        format: Format,
    },
    /// Find, read, create and change tasks.
    #[command(subcommand)]
    Tasks(TasksCommand),
    /// Projects, their task databases (refs, writable, statuses) and people
    /// (projects.list); `archive` and `restore` hide a project and show it
    /// again (projects.update).
    Projects {
        /// Include archived projects (hidden by default).
        #[arg(long)]
        include_archived: bool,
        #[command(subcommand)]
        command: Option<ProjectsCommand>,
    },
    /// Who's who: every person's id, name and accounts, guests on tasks
    /// and meetings included, and `me` (people.list).
    People {
        /// Only people whose name or id contains this (any case).
        text: Option<String>,
    },
    /// One task database with every property: type, field, writability
    /// and options (databases.get).
    Database {
        /// A database ref from `atrium projects`.
        db_ref: String,
    },
    /// The Inbox: propose things for the user to decide, one action each,
    /// and apply items handed off to you (inbox.*).
    #[command(subcommand)]
    Inbox(InboxCommand),
    /// Propose a task the user did not ask for (suggestions.create, an
    /// alias of `inbox add task`).
    #[command(hide = true)]
    Suggest(SuggestArgs),
    /// Read suggestions (an alias of `inbox list`).
    #[command(subcommand, hide = true)]
    Suggestions(SuggestionsCommand),
    /// Search the knowledge base for background on a project or topic
    /// (knowledge.search).
    Search {
        /// What to look for, in words.
        #[arg(required = true, num_args = 1..)]
        query: Vec<String>,
        /// Only this project id.
        #[arg(long)]
        project: Option<String>,
        /// Include archived projects (hidden by default).
        #[arg(long)]
        include_archived: bool,
        /// How many sections (default 5, at most 20).
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Hand tasks off to agents in T3 on any machine with the Atrium app.
    #[command(subcommand)]
    Handoff(HandoffCommand),
    /// Calendar entries: list, read, create, change, delete (meetings.*).
    #[command(subcommand)]
    Meetings(MeetingsCommand),
    /// Your calendars: refs, writability, fields, sync state, and the
    /// Google projection (calendar.status).
    Calendars,
    /// Live events, one JSON line each, until interrupted (events.stream).
    Events,
    /// List the hub's operations, or show one with its parameters and types.
    Ops {
        /// An operation id (`tasks.create`) to show, or part of one to filter.
        id: Option<String>,
    },
    /// Call any operation by id: `key=value` fills path and query parameters.
    Call {
        /// The operation id, e.g. `suggestions.dismiss`.
        id: String,
        /// Path and query parameters, e.g. `id=<uuid>` or `limit=5`.
        params: Vec<String>,
        /// The JSON request body.
        #[arg(long, conflicts_with = "body_file")]
        body: Option<String>,
        /// Read the JSON request body from a file (`-` for stdin).
        #[arg(long)]
        body_file: Option<PathBuf>,
    },
    /// Print the hub's whole OpenAPI document.
    Spec,
}

#[derive(Subcommand)]
enum TasksCommand {
    /// Find tasks (open ones unless --include-done), soonest due first.
    List(ListArgs),
    /// What in a project's tasks needs attention: overdue, stale,
    /// unassigned, idle and blocked open tasks, counts, recently done ones.
    Review(ReviewArgs),
    /// One task by its key (`VOP-42`), ref, Notion URL or page id, with
    /// its database's other properties.
    Get { task_ref: String },
    /// A task's page body as Markdown, and whether it can be replaced
    /// (tasks.body).
    Body {
        task_ref: String,
        /// Print only the Markdown, for editing and `--body-file`.
        #[arg(long)]
        markdown: bool,
    },
    /// Create a task the user asked for (written to Notion via the outbox),
    /// with its --status.
    Create(CreateArgs),
    /// Change a task's title, status, priority, due date, people, project,
    /// other properties or page body.
    Update(Box<UpdateArgs>),
    /// Delete a task (Notion: to the trash, where it can be restored).
    Delete {
        /// The task's key (`VOP-42`), ref, Notion URL or page id.
        task_ref: String,
        /// Refuse unless the task's title contains this (case-insensitive).
        #[arg(long)]
        expect_title: Option<String>,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
}

#[derive(Args)]
struct ListArgs {
    /// Only this account, e.g. `personal`.
    #[arg(long)]
    account: Option<String>,
    /// A project id from `atrium projects`.
    #[arg(long)]
    project: Option<String>,
    /// A person id, or `me`.
    #[arg(long)]
    assignee: Option<String>,
    /// Due on or before this date (YYYY-MM-DD).
    #[arg(long)]
    due_before: Option<NaiveDate>,
    /// Due on or after this date (YYYY-MM-DD).
    #[arg(long)]
    due_after: Option<NaiveDate>,
    /// Include done and cancelled tasks.
    #[arg(long)]
    include_done: bool,
    /// Include tasks of archived projects (hidden unless `--project`
    /// names one).
    #[arg(long)]
    include_archived: bool,
    /// Part of the title (case-insensitive).
    #[arg(long)]
    text: Option<String>,
    /// Only tasks of this size: quick, session or feature.
    #[arg(long, value_parser = parse_enum::<TaskSize>)]
    size: Option<TaskSize>,
    /// Only the subtasks of this task (a key or ref), in their order.
    #[arg(long)]
    parent: Option<String>,
    /// Only tasks that are not a subtask of another.
    #[arg(long)]
    top_level: bool,
    /// Only tasks a still open task blocks.
    #[arg(long, conflicts_with = "ready")]
    blocked: bool,
    /// Only tasks nothing open blocks.
    #[arg(long)]
    ready: bool,
    /// How many (default 50, at most 200).
    #[arg(long)]
    limit: Option<usize>,
    #[arg(long, value_enum, default_value_t = Format::Json)]
    format: Format,
}

#[derive(Args)]
struct ReviewArgs {
    /// A project id from `atrium projects`.
    #[arg(long)]
    project: String,
    /// Days without an edit before an open task is stale (default 30).
    #[arg(long)]
    stale_days: Option<u32>,
    /// Days without an edit before a high-priority or in-progress task is
    /// idle (default 14).
    #[arg(long)]
    idle_days: Option<u32>,
    /// How far back to list done and cancelled tasks (default 14 days).
    #[arg(long)]
    done_days: Option<u32>,
    #[arg(long, value_enum, default_value_t = Format::Json)]
    format: Format,
}

/// How `today`, `tasks list` and `tasks review` print their tasks.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Format {
    /// The hub's JSON, for `jq`.
    Json,
    /// One tab-separated line per task, with its key: for reading.
    Table,
}

/// Fields shared by `tasks create` and `suggest`.
#[derive(Args)]
struct DraftArgs {
    /// Short and imperative.
    #[arg(long)]
    title: String,
    /// A database ref from `atrium projects`.
    #[arg(long)]
    database: Option<String>,
    /// A project id: its default database.
    #[arg(long)]
    project: Option<String>,
    /// todo, in_progress, blocked, done or cancelled. Every task needs a
    /// status: this or --status-option (ask the user if unsure which).
    #[arg(long, value_parser = parse_enum::<TaskStatus>, conflicts_with = "status_option")]
    status: Option<TaskStatus>,
    /// One of the database's statuses by name (`atrium projects`), e.g.
    /// "In review".
    #[arg(long)]
    status_option: Option<String>,
    /// urgent, high, medium or low.
    #[arg(long, value_parser = parse_enum::<Priority>)]
    priority: Option<Priority>,
    /// A real deadline (YYYY-MM-DD).
    #[arg(long)]
    due: Option<NaiveDate>,
    /// A person id; repeat for several.
    #[arg(long = "assignee")]
    assignees: Vec<String>,
    /// Details, in Markdown.
    #[arg(long, conflicts_with = "body_file")]
    body: Option<String>,
    /// Read the details from a file (`-` for stdin).
    #[arg(long)]
    body_file: Option<PathBuf>,
    /// Where it came from: a PR, an issue, a document URL.
    #[arg(long)]
    source_link: Option<String>,
    /// Reuse the same key when retrying, so nothing is written twice.
    #[arg(long)]
    idempotency_key: Option<String>,
}

#[derive(Args)]
struct CreateArgs {
    #[command(flatten)]
    draft: DraftArgs,
    /// quick (under 30 min), session (one 1-3 h block) or feature (several
    /// sessions); where the database has `size_field`.
    #[arg(long, value_parser = parse_enum::<TaskSize>)]
    size: Option<TaskSize>,
    /// Create it as a subtask of this task (a key or ref): it goes in the
    /// parent's database and project.
    #[arg(long)]
    parent: Option<String>,
    /// Tasks (keys or refs in the same database, comma-separated) that have
    /// to be finished first; where the database has `dependency_field`.
    #[arg(long, value_delimiter = ',', num_args = 1..)]
    blocked_by: Vec<String>,
    /// Tasks (keys or refs in the same database, comma-separated) that wait
    /// for this one: creates it as their blocker.
    #[arg(long, value_delimiter = ',', num_args = 1..)]
    blocks: Vec<String>,
    #[command(flatten)]
    props: PropArgs,
}

/// Other properties of a task, by name.
#[derive(Args)]
struct PropArgs {
    /// `Name=value`: set a property (`atrium database <ref>` lists them).
    /// The value is read as JSON when it parses (`3`, `true`,
    /// `["UX","API"]`), as text otherwise. Repeat for several.
    #[arg(long = "set", value_name = "NAME=VALUE")]
    set: Vec<String>,
    /// Clear a property; repeat for several.
    #[arg(long = "unset", value_name = "NAME")]
    unset: Vec<String>,
}

impl PropArgs {
    fn properties(&self) -> anyhow::Result<serde_json::Map<String, Value>> {
        let mut out = serde_json::Map::new();
        for s in &self.set {
            let (name, value) = s
                .split_once('=')
                .with_context(|| format!("--set {s:?}: give NAME=VALUE"))?;
            let value = serde_json::from_str(value).unwrap_or_else(|_| Value::from(value));
            out.insert(name.trim().to_owned(), value);
        }
        for name in &self.unset {
            out.insert(name.trim().to_owned(), Value::Null);
        }
        Ok(out)
    }
}

#[derive(Args)]
struct SuggestArgs {
    #[command(flatten)]
    draft: DraftArgs,
}

#[derive(Args)]
struct UpdateArgs {
    /// The task's key (`VOP-42`), ref, Notion URL or page id.
    task_ref: String,
    /// Refuse unless the task's title contains this (case-insensitive), so
    /// a key copied from the wrong row changes nothing.
    #[arg(long)]
    expect_title: Option<String>,
    #[arg(long)]
    title: Option<String>,
    /// todo, in_progress, blocked, done or cancelled. Required (or
    /// --status-option) when the task has no status yet.
    #[arg(long, value_parser = parse_enum::<TaskStatus>, conflicts_with = "status_option")]
    status: Option<TaskStatus>,
    /// One of the database's statuses by name (`atrium projects`), e.g.
    /// "In review".
    #[arg(long)]
    status_option: Option<String>,
    /// urgent, high, medium or low.
    #[arg(long, value_parser = parse_enum::<Priority>)]
    priority: Option<Priority>,
    /// New due date (YYYY-MM-DD).
    #[arg(long, conflicts_with = "clear_due")]
    due: Option<NaiveDate>,
    /// Remove the due date.
    #[arg(long)]
    clear_due: bool,
    /// Replace the assignees (person id; repeat for several).
    #[arg(long = "assignee", conflicts_with = "clear_assignees")]
    assignees: Vec<String>,
    /// Remove every assignee.
    #[arg(long)]
    clear_assignees: bool,
    /// Move the task to this project (an id from `atrium projects`); only
    /// where its database has `project_field`.
    #[arg(long)]
    project: Option<String>,
    /// quick, session or feature.
    #[arg(long, value_parser = parse_enum::<TaskSize>, conflicts_with = "clear_size")]
    size: Option<TaskSize>,
    /// Remove the size.
    #[arg(long)]
    clear_size: bool,
    /// Make it a subtask of this task (a key or ref in the same database).
    #[arg(long, conflicts_with = "no_parent")]
    parent: Option<String>,
    /// Take it out of its parent task.
    #[arg(long)]
    no_parent: bool,
    /// Replace its subtasks with these keys or refs, in this order
    /// (comma-separated): reorders them, or adds and removes some. List
    /// every subtask that should stay.
    #[arg(long, value_delimiter = ',', num_args = 1..)]
    subtasks: Option<Vec<String>>,
    /// Replace the tasks blocking it with these keys or refs
    /// (comma-separated, same database).
    #[arg(long, value_delimiter = ',', num_args = 1.., conflicts_with_all = ["no_blockers", "add_blocker", "remove_blocker"])]
    blocked_by: Option<Vec<String>>,
    /// Add a task it is blocked by (a key or ref; repeatable).
    #[arg(long, conflicts_with = "no_blockers")]
    add_blocker: Vec<String>,
    /// Stop it being blocked by this task (a key or ref; repeatable).
    #[arg(long, conflicts_with = "no_blockers")]
    remove_blocker: Vec<String>,
    /// Remove every task it is blocked by.
    #[arg(long)]
    no_blockers: bool,
    #[command(flatten)]
    props: PropArgs,
    /// Replace the page body with this Markdown (see `atrium tasks body`).
    #[arg(long, conflicts_with_all = ["body_file", "append", "append_file"])]
    body: Option<String>,
    /// Replace the page body with Markdown from a file (`-` for stdin).
    #[arg(long, conflicts_with_all = ["append", "append_file"])]
    body_file: Option<PathBuf>,
    /// With --body or --body-file: refuse if the body changed since
    /// `atrium tasks body` gave this version.
    #[arg(long)]
    body_version: Option<String>,
    /// Add this Markdown at the end of the page body.
    #[arg(long, conflicts_with = "append_file")]
    append: Option<String>,
    /// Add Markdown from a file (`-` for stdin) at the end of the page body.
    #[arg(long)]
    append_file: Option<PathBuf>,
    #[arg(long)]
    idempotency_key: Option<String>,
}

#[derive(Subcommand)]
enum ProjectsCommand {
    /// Hide a project, its tasks, calendar entries and pages on every
    /// device until restored. Notion is not changed.
    Archive {
        /// A project id from `atrium projects`.
        project: String,
    },
    /// Show an archived project again.
    Restore {
        /// A project id from `atrium projects --include-archived`.
        project: String,
    },
    /// Set the repository the project's hand-offs run in, on whichever
    /// machine has it (`atrium handoff machines` lists them).
    Repo {
        /// A project id from `atrium projects`.
        project: String,
        /// A repository key (`github.com/me/garden`); `""` clears it.
        repo: String,
        /// The branch new worktrees start from (default main).
        #[arg(long)]
        base: Option<String>,
    },
}

#[derive(Subcommand)]
enum HandoffCommand {
    /// The machines that can start hand-offs: online or not, last used,
    /// their models and repositories (handoff.machines).
    Machines,
    /// Ask a machine to hand a task off to an agent in T3
    /// (tasks.handoff.request).
    Start {
        /// The task's key, ref, Notion URL or page id.
        task_ref: String,
        /// The machine's label or id (default: the one used last).
        #[arg(long)]
        machine: Option<String>,
        /// A model label the machine offers (default: its first).
        #[arg(long)]
        model: Option<String>,
        /// plan (the default), do or research.
        #[arg(long, value_enum, default_value_t = ModeArg::Plan)]
        mode: ModeArg,
        #[arg(long, default_value = "")]
        note: String,
        /// Run in this repository (default: the project's, when the
        /// machine has it); none with --no-project.
        #[arg(long, conflicts_with = "no_project")]
        repo: Option<String>,
        /// Run in T3's No project.
        #[arg(long)]
        no_project: bool,
        /// Wait up to a minute for the thread to start.
        #[arg(long)]
        wait: bool,
    },
    /// One hand-off job (handoff.jobs.get).
    Job { id: i64 },
}

#[derive(Clone, Copy, ValueEnum)]
enum ModeArg {
    Plan,
    Do,
    Research,
}

#[derive(Subcommand)]
enum MeetingsCommand {
    /// Entries in a date window (default: today and the next 7 days).
    List {
        /// First day (YYYY-MM-DD, the hub's time zone); default today.
        #[arg(long)]
        from: Option<NaiveDate>,
        /// Last day, inclusive.
        #[arg(long, conflicts_with = "days")]
        to: Option<NaiveDate>,
        /// How many days from `--from`, instead of `--to`.
        #[arg(long)]
        days: Option<i64>,
        #[arg(long)]
        account: Option<String>,
        #[arg(long)]
        project: Option<String>,
        /// meeting, time_off, deadline or other.
        #[arg(long, value_parser = parse_enum::<EventKind>)]
        kind: Option<EventKind>,
        /// A calendar ref from `atrium calendars`.
        #[arg(long)]
        calendar: Option<String>,
        #[arg(long)]
        text: Option<String>,
        /// Include entries of archived projects (hidden unless `--project`
        /// names one).
        #[arg(long)]
        include_archived: bool,
        /// How many (default 100, at most 500).
        #[arg(long)]
        limit: Option<usize>,
    },
    /// One entry by its ref.
    Get { meeting_ref: String },
    /// A Notion entry's page body (agenda, notes) as Markdown, and whether
    /// it can be replaced (meetings.body).
    Body {
        meeting_ref: String,
        /// Print only the Markdown, for editing and `--body-file`.
        #[arg(long)]
        markdown: bool,
    },
    /// Create an entry the user asked for (written through the outbox).
    Create(MeetingCreateArgs),
    /// Change an entry's title, time, kind, project, attendees, location or
    /// page body (`--append "- point" --under Agenda` adds to the agenda).
    Update(MeetingUpdateArgs),
    /// Delete an entry (Notion: to the trash).
    Delete {
        meeting_ref: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
}

fn parse_time(s: &str) -> Result<DateTime<FixedOffset>, String> {
    DateTime::parse_from_rfc3339(s)
        .map_err(|e| format!("{e}: give RFC 3339 with an offset, e.g. 2026-11-12T14:00:00+01:00"))
}

#[derive(Args)]
struct MeetingCreateArgs {
    #[arg(long)]
    title: String,
    /// A writable calendar ref from `atrium calendars`.
    #[arg(long)]
    calendar: String,
    /// Start of a timed entry (RFC 3339 with offset).
    #[arg(long, value_parser = parse_time, conflicts_with = "date")]
    start: Option<DateTime<FixedOffset>>,
    /// End of a timed entry; default an hour after the start.
    #[arg(long, value_parser = parse_time)]
    end: Option<DateTime<FixedOffset>>,
    /// First day of an all-day entry.
    #[arg(long)]
    date: Option<NaiveDate>,
    /// Last day of an all-day entry (inclusive).
    #[arg(long)]
    end_date: Option<NaiveDate>,
    /// IANA time zone the entry belongs to (Google calendars keep it).
    #[arg(long)]
    timezone: Option<String>,
    /// meeting, time_off, deadline or other.
    #[arg(long, value_parser = parse_enum::<EventKind>)]
    kind: Option<EventKind>,
    #[arg(long)]
    project: Option<String>,
    /// A person id; repeat for several. Nobody is invited.
    #[arg(long = "attendee")]
    attendees: Vec<String>,
    #[arg(long)]
    location: Option<String>,
    /// Notes, in Markdown.
    #[arg(long, conflicts_with = "body_file")]
    body: Option<String>,
    /// Read the notes from a file (`-` for stdin).
    #[arg(long)]
    body_file: Option<PathBuf>,
    #[arg(long)]
    idempotency_key: Option<String>,
}

#[derive(Args)]
struct MeetingUpdateArgs {
    meeting_ref: String,
    #[arg(long)]
    title: Option<String>,
    /// New start (RFC 3339 with offset); the length stays unless `--end`.
    #[arg(long, value_parser = parse_time, conflicts_with = "date")]
    start: Option<DateTime<FixedOffset>>,
    #[arg(long, value_parser = parse_time)]
    end: Option<DateTime<FixedOffset>>,
    /// Make it all-day from this day.
    #[arg(long)]
    date: Option<NaiveDate>,
    #[arg(long)]
    end_date: Option<NaiveDate>,
    #[arg(long)]
    timezone: Option<String>,
    #[arg(long, value_parser = parse_enum::<EventKind>)]
    kind: Option<EventKind>,
    #[arg(long, conflicts_with = "clear_project")]
    project: Option<String>,
    #[arg(long)]
    clear_project: bool,
    /// Replace the attendees (person id; repeat for several).
    #[arg(long = "attendee", conflicts_with = "clear_attendees")]
    attendees: Vec<String>,
    #[arg(long)]
    clear_attendees: bool,
    #[arg(long, conflicts_with = "clear_location")]
    location: Option<String>,
    #[arg(long)]
    clear_location: bool,
    /// Replace the page body with this Markdown (see `atrium meetings
    /// body`; Notion entries only).
    #[arg(long, conflicts_with_all = ["body_file", "append", "append_file"])]
    body: Option<String>,
    /// Replace the page body with Markdown from a file (`-` for stdin).
    #[arg(long, conflicts_with_all = ["append", "append_file"])]
    body_file: Option<PathBuf>,
    /// With --body or --body-file: refuse if the body changed since
    /// `atrium meetings body` gave this version.
    #[arg(long)]
    body_version: Option<String>,
    /// Add this Markdown to the page body: at the end, or under `--under`.
    #[arg(long, conflicts_with = "append_file")]
    append: Option<String>,
    /// Add Markdown from a file (`-` for stdin), like --append.
    #[arg(long)]
    append_file: Option<PathBuf>,
    /// With --append: at the end of the section under this heading (e.g.
    /// Agenda), made at the end of the page when missing.
    #[arg(long)]
    under: Option<String>,
    #[arg(long)]
    idempotency_key: Option<String>,
}

/// Text from a flag, or from the file another flag names (`-` for stdin).
fn text_or_file(text: &Option<String>, file: &Option<PathBuf>) -> anyhow::Result<Option<String>> {
    Ok(match (text, file) {
        (Some(t), _) => Some(t.clone()),
        (None, Some(f)) => Some(read_file(f)?),
        (None, None) => None,
    })
}

#[derive(Subcommand)]
enum InboxCommand {
    /// Items, newest first: ready ones (snoozed ones too, with
    /// `snoozed_until`) unless `--state` says otherwise.
    List {
        /// ready, processing, done, dismissed, or several comma-separated.
        #[arg(long)]
        state: Option<String>,
        /// suggestion or meeting_note.
        #[arg(long, value_parser = parse_enum::<ItemKind>)]
        kind: Option<ItemKind>,
        /// Only items from this source (a `source_key`).
        #[arg(long)]
        source: Option<String>,
        /// Leave out snoozed items.
        #[arg(long)]
        hide_snoozed: bool,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long, value_enum, default_value_t = Format::Json)]
        format: Format,
    },
    /// One item, with its action, source and hand-off.
    Get { id: Uuid },
    /// Propose one thing the user did not ask for: a task, a change to a
    /// task or a calendar entry. Nothing is written until they accept it.
    #[command(subcommand)]
    Add(Box<InboxAddCommand>),
    /// Accept an item (the user's call): writes exactly what it shows.
    Accept {
        id: Uuid,
        /// The action as edited, as JSON (`-` for stdin); default the
        /// item's own.
        #[arg(long)]
        action_file: Option<PathBuf>,
    },
    /// Apply an item handed off to you, with the changes the user asked
    /// for, and nothing else. `--set due=2026-11-24` changes one field of
    /// its action (of `change` for a task change). A meeting note you
    /// processed is completed as it is, once its items are added.
    Complete {
        id: Uuid,
        /// `field=value`, read as JSON when it parses; repeat for several.
        #[arg(long = "set", value_name = "FIELD=VALUE")]
        set: Vec<String>,
        /// The whole changed action, as JSON (`-` for stdin).
        #[arg(long, conflicts_with = "set")]
        action_file: Option<PathBuf>,
    },
    /// Give an item handed off to you back to the Inbox, saying why.
    Return {
        id: Uuid,
        #[arg(long)]
        reason: String,
    },
    /// Dismiss an item (the user's call).
    Dismiss { id: Uuid },
    /// Hide a ready item until a time (the user's call); without `--until`,
    /// bring it back now.
    Snooze {
        id: Uuid,
        /// RFC 3339 with an offset.
        #[arg(long, value_parser = parse_time)]
        until: Option<DateTime<FixedOffset>>,
    },
    /// The Skipped log: email with nothing to do in it.
    Skipped {
        /// The last this many days (default 1, at most 30).
        #[arg(long)]
        days: Option<i64>,
        #[arg(long)]
        limit: Option<usize>,
    },
}

/// Fields every `inbox add` takes.
#[derive(Args)]
struct AddCommon {
    /// Groups items from one source, e.g. one conversation; default your
    /// client's name.
    #[arg(long)]
    source_key: Option<String>,
    /// What the item is called in the Inbox; default the action's title.
    #[arg(long = "item-title")]
    item_title: Option<String>,
    /// The passage of a meeting note's summary the item comes from, word
    /// for word; with `--source-key note:<id>`.
    #[arg(long)]
    quote: Option<String>,
}

impl AddCommon {
    /// The meeting note `--quote` quotes, from its `note:` source key.
    fn source(&self) -> anyhow::Result<Option<Origin>> {
        let Some(quote) = self
            .quote
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
        else {
            return Ok(None);
        };
        match self
            .source_key
            .as_deref()
            .and_then(|k| k.trim().strip_prefix("note:"))
        {
            Some(n) if !n.trim().is_empty() => Ok(Some(Origin::Meeting {
                note_id: n.trim().to_owned(),
                event_id: None,
                excerpt: Some(quote.to_owned()),
            })),
            _ => bail!("--quote quotes a meeting note: give its --source-key note:<id> too"),
        }
    }
}

#[derive(Subcommand)]
enum InboxAddCommand {
    /// A task to create.
    Task {
        #[command(flatten)]
        draft: DraftArgs,
        #[command(flatten)]
        common: AddCommon,
    },
    /// A change to one existing task.
    Change {
        /// The task's key (`VOP-42`) or ref.
        task_ref: String,
        #[arg(long)]
        title: Option<String>,
        /// todo, in_progress, blocked, done or cancelled.
        #[arg(long, value_parser = parse_enum::<TaskStatus>)]
        status: Option<TaskStatus>,
        /// urgent, high, medium or low.
        #[arg(long, value_parser = parse_enum::<Priority>)]
        priority: Option<Priority>,
        #[arg(long, conflicts_with = "clear_due")]
        due: Option<NaiveDate>,
        #[arg(long)]
        clear_due: bool,
        /// Replace the assignees (person id; repeat for several).
        #[arg(long = "assignee")]
        assignees: Vec<String>,
        /// Markdown added at the end of its notes.
        #[arg(long)]
        append_body: Option<String>,
        #[arg(long)]
        idempotency_key: Option<String>,
        #[command(flatten)]
        common: AddCommon,
    },
    /// A calendar entry to create (nobody is invited).
    Event {
        #[command(flatten)]
        meeting: MeetingCreateArgs,
        #[command(flatten)]
        common: AddCommon,
    },
    /// Any item, as `inbox.add` takes it (JSON, `-` for stdin): for an email
    /// or note source, guesses, or a meeting note.
    Json { file: PathBuf },
}

/// The changed action for `inbox complete`: `action` with each
/// `field=value` set, in `change` for a task change.
fn changed_action(action: &Action, set: &[String]) -> anyhow::Result<Action> {
    let mut v = serde_json::to_value(action)?;
    let target = if matches!(action, Action::UpdateTask { .. }) {
        &mut v["change"]
    } else {
        &mut v
    };
    for s in set {
        let (field, value) = s
            .split_once('=')
            .with_context(|| format!("--set {s:?}: give FIELD=VALUE"))?;
        let value = serde_json::from_str(value).unwrap_or_else(|_| Value::from(value));
        target[field.trim()] = value;
    }
    serde_json::from_value(v).context("the changed action is not valid")
}

/// One tab-separated line per item: id, kind, title, source, state.
fn inbox_table(items: &[InboxItem]) -> String {
    let mut out = vec!["id\tkind\ttitle\tsource\tstate".to_owned()];
    for i in items {
        let kind = match &i.action {
            Some(a) => a.name().to_owned(),
            None => "meeting_note".into(),
        };
        let state = match i.snoozed_until {
            Some(t) if t > chrono::Utc::now() => format!("snoozed until {}", t.to_rfc3339()),
            _ => i.state.as_str().to_owned(),
        };
        out.push(format!(
            "{}\t{kind}\t{}\t{}\t{state}",
            i.id, i.title, i.source_key
        ));
    }
    out.join("\n")
}

fn read_json<T: serde::de::DeserializeOwned>(path: &PathBuf) -> anyhow::Result<T> {
    let text = read_file(path)?;
    serde_json::from_str(&text).with_context(|| format!("{} is not valid JSON", path.display()))
}

#[derive(Subcommand)]
enum SuggestionsCommand {
    /// Suggestions by status, newest first.
    List {
        /// pending, accepted or dismissed.
        #[arg(long, default_value = "pending", value_parser = parse_enum::<SuggestionStatus>)]
        status: SuggestionStatus,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// One suggestion.
    Get { id: Uuid },
}

/// Parses a snake_case enum value the way the API spells it.
fn parse_enum<T: serde::de::DeserializeOwned>(s: &str) -> Result<T, String> {
    serde_json::from_value(Value::String(s.to_owned())).map_err(|e| e.to_string())
}

fn read_file(path: &PathBuf) -> anyhow::Result<String> {
    if path.as_os_str() == "-" {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        return Ok(s);
    }
    std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
}

impl DraftArgs {
    fn body(&self) -> anyhow::Result<Option<String>> {
        match (&self.body, &self.body_file) {
            (Some(b), _) => Ok(Some(b.clone())),
            (None, Some(f)) => read_file(f).map(Some),
            (None, None) => Ok(None),
        }
    }
}

/// Finds an operation in the OpenAPI document: `(method, path, operation)`.
fn find_op<'a>(spec: &'a Value, id: &str) -> Option<(&'a str, &'a str, &'a Value)> {
    spec["paths"].as_object()?.iter().find_map(|(path, item)| {
        item.as_object()?.iter().find_map(|(method, op)| {
            (op["operationId"] == id).then_some((method.as_str(), path.as_str(), op))
        })
    })
}

/// Every operation as `(id, method, path, scope, effect, summary)`, by id.
fn list_ops(spec: &Value) -> Vec<[String; 6]> {
    let mut ops = Vec::new();
    let paths = spec["paths"].as_object().into_iter().flatten();
    for (path, item) in paths {
        for (method, op) in item.as_object().into_iter().flatten() {
            let text = |k: &str| op[k].as_str().unwrap_or_default().to_owned();
            ops.push([
                text("operationId"),
                method.to_uppercase(),
                path.clone(),
                text("x-atrium-scope"),
                text("x-atrium-effect"),
                text("summary"),
            ]);
        }
    }
    ops.sort();
    ops
}

/// The component schemas `v` refers to, followed transitively.
fn referenced_schemas(spec: &Value, v: &Value) -> Map<String, Value> {
    let schemas = &spec["components"]["schemas"];
    let mut found = Map::new();
    let mut todo = vec![v.clone()];
    while let Some(v) = todo.pop() {
        let text = v.to_string();
        for part in text.split("\"$ref\":\"#/components/schemas/").skip(1) {
            let name = part.split('"').next().unwrap_or_default();
            if !found.contains_key(name)
                && let Some(s) = schemas.get(name)
            {
                found.insert(name.to_owned(), s.clone());
                todo.push(s.clone());
            }
        }
    }
    found
}

fn query_value(s: &str) -> String {
    segment(s).replace("%20", "+")
}

/// The path (with query string) for calling `op` with `key=value` params:
/// path parameters are filled in, the rest become the query.
fn build_path(path: &str, op: &Value, params: &[String]) -> anyhow::Result<String> {
    let mut path = path.to_owned();
    let mut query = Vec::new();
    for p in params {
        let Some((k, v)) = p.split_once('=') else {
            bail!("parameter {p:?} is not key=value");
        };
        let placeholder = format!("{{{k}}}");
        if path.contains(&placeholder) {
            path = path.replace(&placeholder, &segment(v));
        } else {
            let known = op["parameters"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|q| q["name"] == k && q["in"] == "query");
            if !known {
                bail!("{} has no parameter {k:?}", op["operationId"]);
            }
            query.push(format!("{}={}", query_value(k), query_value(v)));
        }
    }
    if let Some(start) = path.find('{') {
        let name = path[start + 1..].split('}').next().unwrap_or_default();
        bail!("missing path parameter {name}=...");
    }
    if !query.is_empty() {
        path = format!("{path}?{}", query.join("&"));
    }
    Ok(path)
}

struct Out {
    compact: bool,
}

impl Out {
    fn print(&self, v: &impl serde::Serialize) -> anyhow::Result<()> {
        let text = if self.compact {
            serde_json::to_string(v)?
        } else {
            serde_json::to_string_pretty(v)?
        };
        println!("{text}");
        Ok(())
    }
}

/// The id column: each task's key, or its ref from a hub without keys.
fn table_ids(tasks: &[TaskItem]) -> Vec<String> {
    tasks
        .iter()
        .map(|t| t.key.clone().unwrap_or_else(|| t.task_ref.clone()))
        .collect()
}

/// An API enum value as the API spells it (`in_progress`).
fn api_name(v: &impl serde::Serialize) -> String {
    match serde_json::to_value(v) {
        Ok(Value::String(s)) => s,
        _ => String::new(),
    }
}

/// A table cell: one line without tabs or control characters, `-` when
/// empty.
fn cell(s: &str) -> String {
    let s: String = s
        .chars()
        .filter(|c| !c.is_control() || c.is_whitespace())
        .collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.is_empty() { "-".to_owned() } else { s }
}

/// Tasks as tab-separated lines under a header, then `notes` as `#` lines.
fn task_table(tasks: &[TaskItem], ids: &[String], notes: &[String]) -> String {
    let mut lines = if tasks.is_empty() {
        vec!["# no tasks match".to_owned()]
    } else {
        task_rows(tasks, ids, None)
    };
    lines.extend(table_notes(tasks));
    lines.extend(notes.iter().map(|n| format!("# {n}")));
    lines.join("\n")
}

/// A task's blockers after adding and removing some (keys or refs): the
/// list `blocked_by` replaces them with.
fn edit_blockers(current: &[TaskLink], add: &[String], remove: &[String]) -> Vec<String> {
    let names = |l: &TaskLink, r: &str| {
        let r = r.trim();
        l.task_ref == r || l.key.as_deref().is_some_and(|k| k.eq_ignore_ascii_case(r))
    };
    let mut out: Vec<String> = current
        .iter()
        .filter(|l| !remove.iter().any(|r| names(l, r)))
        .map(|l| l.task_ref.clone())
        .collect();
    for r in add {
        if !current.iter().any(|l| names(l, r)) && !out.iter().any(|o| o == r.trim()) {
            out.push(r.trim().to_owned());
        }
    }
    out
}

/// A header and one tab-separated line per task. A project column appears
/// when the tasks span several projects, `size`, `parent`, `subtasks`
/// (done/all) and `blocked_by` (the open blockers' keys) when any task has
/// one; `extra` adds a named column before
/// the title. The Notion link comes last, so agents can link the tasks
/// they name.
fn task_rows(tasks: &[TaskItem], ids: &[String], extra: Option<(&str, &[String])>) -> Vec<String> {
    let projects: BTreeSet<_> = tasks.iter().map(|t| t.project.as_deref()).collect();
    let with_project = projects.len() > 1;
    let with_size = tasks.iter().any(|t| t.size.is_some());
    let with_parent = tasks.iter().any(|t| t.parent.is_some());
    let with_subtasks = tasks.iter().any(|t| t.progress.is_some());
    let with_blockers = tasks.iter().any(|t| t.blocked);
    let mut head = vec!["id", "status", "priority", "due", "assignees", "updated"];
    if with_project {
        head.push("project");
    }
    if with_size {
        head.push("size");
    }
    if with_parent {
        head.push("parent");
    }
    if with_subtasks {
        head.push("subtasks");
    }
    if with_blockers {
        head.push("blocked_by");
    }
    if let Some((name, _)) = extra {
        head.push(name);
    }
    head.extend(["title", "url"]);
    let mut lines = vec![head.join("\t")];
    for (i, (t, id)) in tasks.iter().zip(ids).enumerate() {
        let mut row = vec![
            id.clone(),
            cell(&t.status.as_ref().map(api_name).unwrap_or_default()),
            cell(&t.priority.as_ref().map(api_name).unwrap_or_default()),
            cell(&t.due.map(|d| d.to_string()).unwrap_or_default()),
            cell(&t.assignees.join(",")),
            t.updated_at.date_naive().to_string(),
        ];
        if with_project {
            row.push(cell(t.project.as_deref().unwrap_or_default()));
        }
        if with_size {
            row.push(cell(&t.size.as_ref().map(api_name).unwrap_or_default()));
        }
        if with_parent {
            let p = t.parent.as_ref();
            row.push(cell(
                p.map_or("", |p| p.key.as_deref().unwrap_or(&p.task_ref)),
            ));
        }
        if with_subtasks {
            row.push(cell(
                &t.progress
                    .map(|p| format!("{}/{}", p.done, p.total))
                    .unwrap_or_default(),
            ));
        }
        if with_blockers {
            let open: Vec<&str> = t
                .blocked_by
                .iter()
                .filter(|l| !matches!(l.status, Some(TaskStatus::Done | TaskStatus::Cancelled)))
                .map(|l| l.key.as_deref().unwrap_or(&l.task_ref))
                .collect();
            row.push(cell(&open.join(",")));
        }
        if let Some((_, values)) = extra {
            row.push(cell(values.get(i).map_or("", String::as_str)));
        }
        row.push(cell(&t.title));
        row.push(cell(t.url.as_deref().unwrap_or_default()));
        lines.push(row.join("\t"));
    }
    lines
}

/// The `#` notes every table ends with: what the ids are, and which
/// databases refuse writes (by key prefix, so rows can be matched).
fn table_notes(tasks: &[TaskItem]) -> Vec<String> {
    let mut lines = Vec::new();
    if tasks.iter().any(|t| t.key.is_some()) {
        lines.push(
            "# id is the task's key: pass it to `atrium tasks get` or `atrium tasks update`".into(),
        );
        lines.push("# to the user, name a task by its title, linked to its url".into());
    }
    let read_only: BTreeSet<String> = tasks
        .iter()
        .filter(|t| !t.writable)
        .map(|t| match t.key.as_deref().and_then(|k| k.split_once('-')) {
            Some((prefix, _)) => format!("{prefix}-…"),
            None => t
                .task_ref
                .rsplit_once(':')
                .map_or("", |(db, _)| db)
                .to_owned(),
        })
        .collect();
    for db in read_only {
        lines.push(format!("# read-only, writes are refused: {db}"));
    }
    lines
}

/// `tasks review` as a table: the counts as `#` lines, the flagged tasks
/// with a `warnings` column, then the recently done ones.
fn review_table(r: &TaskReview) -> String {
    let c = &r.counts;
    let mut lines = vec![format!(
        "# {} on {}: {} open ({} todo, {} in_progress, {} blocked, {} without status), \
         {} without a due date, {} unassigned",
        r.project,
        r.date,
        c.open,
        c.todo,
        c.in_progress,
        c.blocked,
        c.no_status,
        c.no_due,
        c.unassigned
    )];
    if !r.people.is_empty() {
        let people: Vec<String> = r
            .people
            .iter()
            .map(|p| format!("{} {} ({} in progress)", p.person, p.open, p.in_progress))
            .collect();
        lines.push(format!("# open per person: {}", people.join(", ")));
    }
    let flagged: Vec<TaskItem> = r.flagged.iter().map(|f| f.task.clone()).collect();
    let all: Vec<TaskItem> = flagged.iter().chain(&r.recently_done).cloned().collect();
    let ids = table_ids(&all);
    let (flagged_ids, done_ids) = ids.split_at(flagged.len());
    if flagged.is_empty() {
        lines.push("# no open task is flagged".into());
    } else {
        lines.push(format!(
            "# flagged: stale = no edit for {}+ days, idle_* = no edit for {}+ days",
            r.stale_days, r.idle_days
        ));
        let warnings: Vec<String> = r
            .flagged
            .iter()
            .map(|f| {
                let w: Vec<String> = f.warnings.iter().map(api_name).collect();
                w.join(",")
            })
            .collect();
        lines.extend(task_rows(
            &flagged,
            flagged_ids,
            Some(("warnings", &warnings)),
        ));
    }
    if r.recently_done.is_empty() {
        lines.push(format!(
            "# nothing done or cancelled in the last {} days",
            r.done_days
        ));
    } else {
        lines.push(format!(
            "# done or cancelled, last edited in the last {} days:",
            r.done_days
        ));
        lines.extend(task_rows(&r.recently_done, done_ids, None));
        if r.recently_done_truncated {
            lines.push("# more done tasks than these 50: lower --done-days".into());
        }
    }
    lines.extend(table_notes(&all));
    lines.join("\n")
}

/// A non-empty token, trimmed.
fn nonempty(s: String) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_owned())
}

/// The token from the macOS keychain, if the item exists.
fn keychain_token(service: &str) -> Option<String> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let out = std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", service, "-w"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(())?;
    nonempty(String::from_utf8(out.stdout).ok()?)
}

fn token(cli: &Cli) -> anyhow::Result<String> {
    if let Some(t) = std::env::var(&cli.token_env).ok().and_then(nonempty) {
        return Ok(t);
    }
    if let Some(t) = keychain_token(&cli.keychain_service) {
        return Ok(t);
    }
    let file = cli.token_file.clone().or_else(|| {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(|h| PathBuf::from(h).join(".config/atrium/token"))
    });
    if let Some(t) = file
        .as_ref()
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(nonempty)
    {
        return Ok(t);
    }
    bail!(
        "no API token: set {}, or store it in the keychain as {:?} (macOS), or in {} \
         (create one on the hub with `atrium-hub token create`)",
        cli.token_env,
        cli.keychain_service,
        file.map_or("a --token-file".into(), |f| f.display().to_string()),
    )
}

async fn inbox(hub: &HubClient, out: &Out, c: InboxCommand) -> anyhow::Result<()> {
    match c {
        InboxCommand::List {
            state,
            kind,
            source,
            hide_snoozed,
            limit,
            format,
        } => {
            let q = InboxListQuery {
                state,
                kind,
                source_key: source,
                hide_snoozed,
                limit,
            };
            let items = hub.inbox(&q).await?;
            match format {
                Format::Json => out.print(&items)?,
                Format::Table => println!("{}", inbox_table(&items)),
            }
        }
        InboxCommand::Get { id } => out.print(&hub.inbox_item(id).await?)?,
        InboxCommand::Add(a) => {
            let req = match *a {
                InboxAddCommand::Task { draft, common } => {
                    let body = draft.body()?;
                    let source = common.source()?;
                    let target = match &draft.database {
                        Some(d) => Some(
                            atrium_core::api::parse_database_ref(d)
                                .with_context(|| format!("{d:?} is not a database ref"))?,
                        ),
                        None => None,
                    };
                    AddInboxItemRequest {
                        title: common.item_title,
                        action: Some(Action::CreateTask(TaskDraft {
                            title: draft.title,
                            target,
                            status: draft.status,
                            status_option: draft.status_option,
                            priority: draft.priority,
                            due: draft.due,
                            project: draft.project,
                            assignees: draft.assignees,
                            body,
                            source_link: draft.source_link,
                            ..TaskDraft::default()
                        })),
                        source,
                        source_key: common.source_key,
                        idempotency_key: draft.idempotency_key,
                        ..AddInboxItemRequest::default()
                    }
                }
                InboxAddCommand::Change {
                    task_ref,
                    title,
                    status,
                    priority,
                    due,
                    clear_due,
                    assignees,
                    append_body,
                    idempotency_key,
                    common,
                } => AddInboxItemRequest {
                    source: common.source()?,
                    title: common.item_title,
                    action: Some(Action::UpdateTask {
                        task: task_ref,
                        change: UpdateTaskRequest {
                            title,
                            status,
                            priority,
                            due,
                            clear_due,
                            assignees: (!assignees.is_empty()).then_some(assignees),
                            append_body,
                            ..UpdateTaskRequest::default()
                        },
                    }),
                    source_key: common.source_key,
                    idempotency_key,
                    ..AddInboxItemRequest::default()
                },
                InboxAddCommand::Event { meeting, common } => {
                    let key = meeting.idempotency_key.clone();
                    AddInboxItemRequest {
                        source: common.source()?,
                        title: common.item_title,
                        action: Some(Action::CreateEvent(meeting_request(meeting)?)),
                        source_key: common.source_key,
                        idempotency_key: key,
                        ..AddInboxItemRequest::default()
                    }
                }
                InboxAddCommand::Json { file } => read_json(&file)?,
            };
            out.print(&hub.add_inbox_item(&req).await?)?;
        }
        InboxCommand::Accept { id, action_file } => {
            let action = action_file.map(|f| read_json(&f)).transpose()?;
            out.print(&hub.accept_item(id, &AcceptItemRequest { action }).await?)?;
        }
        InboxCommand::Complete {
            id,
            set,
            action_file,
        } => {
            let action = match action_file {
                Some(f) => Some(read_json(&f)?),
                None if set.is_empty() => None,
                None => {
                    let item = hub.inbox_item(id).await?;
                    let own = item
                        .action
                        .context("a meeting note has no action to complete")?;
                    Some(changed_action(&own, &set)?)
                }
            };
            let req = CompleteItemRequest { action };
            out.print(&hub.complete_item(id, &req).await?)?;
        }
        InboxCommand::Return { id, reason } => {
            out.print(&hub.return_item(id, &ReturnItemRequest { reason }).await?)?;
        }
        InboxCommand::Dismiss { id } => out.print(&hub.dismiss_item(id).await?)?,
        InboxCommand::Snooze { id, until } => {
            out.print(&hub.snooze_item(id, &SnoozeRequest { until }).await?)?;
        }
        InboxCommand::Skipped { days, limit } => {
            out.print(&hub.skipped(&SkippedQuery { days, limit }).await?)?;
        }
    }
    Ok(())
}

/// A calendar entry as `meetings.create` takes it.
fn meeting_request(a: MeetingCreateArgs) -> anyhow::Result<CreateMeetingRequest> {
    let body = match (&a.body, &a.body_file) {
        (Some(b), _) => Some(b.clone()),
        (None, Some(f)) => Some(read_file(f)?),
        (None, None) => None,
    };
    Ok(CreateMeetingRequest {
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
        body,
        idempotency_key: a.idempotency_key,
    })
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let token = token(&cli)?;
    let hub = HubClient::with_agent(
        &cli.url,
        token.trim(),
        Duration::from_secs(cli.timeout),
        concat!("atrium-cli/", env!("CARGO_PKG_VERSION")),
    );
    let out = Out {
        compact: cli.compact || !std::io::stdout().is_terminal(),
    };
    match cli.command {
        Command::Today { format } => {
            let today = hub.today().await?;
            if format == Format::Json {
                out.print(&today)?;
            } else {
                let mut head = format!("# today {} ({})", today.date, today.timezone);
                if let Some(me) = &today.me {
                    head += &format!(", me: {me}");
                }
                let notes: Vec<String> = today.note.into_iter().collect();
                let ids = table_ids(&today.tasks);
                println!("{head}\n{}", task_table(&today.tasks, &ids, &notes));
            }
        }
        Command::Tasks(TasksCommand::List(a)) => {
            let q = TaskListQuery {
                account: a.account,
                project: a.project,
                assignee: a.assignee,
                due_on_or_before: a.due_before,
                due_on_or_after: a.due_after,
                include_done: a.include_done,
                include_archived: a.include_archived,
                text: a.text,
                size: a.size,
                parent: a.parent,
                top_level: a.top_level,
                blocked: if a.blocked {
                    Some(true)
                } else if a.ready {
                    Some(false)
                } else {
                    None
                },
                limit: a.limit,
            };
            let list = hub.list_tasks(&q).await?;
            if a.format == Format::Json {
                out.print(&list)?;
            } else {
                let mut notes = Vec::new();
                if list.truncated {
                    notes.push(
                        "more tasks match: raise --limit (at most 200) or narrow the filter".into(),
                    );
                }
                if q.due_on_or_before.is_some() {
                    notes.push("--due-before leaves out tasks without a due date".into());
                }
                let ids = table_ids(&list.tasks);
                println!("{}", task_table(&list.tasks, &ids, &notes));
            }
        }
        Command::Tasks(TasksCommand::Review(a)) => {
            let q = TaskReviewQuery {
                project: a.project,
                stale_days: a.stale_days,
                idle_days: a.idle_days,
                done_days: a.done_days,
            };
            let review = hub.review_tasks(&q).await.map_err(|e| {
                // A hub without tasks.review routes the path to tasks.get.
                let older = matches!(&e, ClientError::Api { status: 400, message }
                    if message.contains("\"review\" is not a task ref"));
                let e = anyhow::Error::from(e);
                if older {
                    e.context("this hub has no tasks.review yet (update the hub); use `atrium tasks list` meanwhile")
                } else {
                    e
                }
            })?;
            if a.format == Format::Json {
                out.print(&review)?;
            } else {
                println!("{}", review_table(&review));
            }
        }
        Command::Tasks(TasksCommand::Get { task_ref }) => {
            out.print(&hub.get_task(&task_ref).await?)?;
        }
        Command::Tasks(TasksCommand::Body { task_ref, markdown }) => {
            let body = hub.task_body(&task_ref).await?;
            if markdown {
                print!("{}", body.markdown);
            } else {
                out.print(&body)?;
            }
        }
        Command::Tasks(TasksCommand::Create(a)) => {
            let body = a.draft.body()?;
            let properties = a.props.properties()?;
            let d = a.draft;
            let req = CreateTaskRequest {
                title: d.title,
                database: d.database,
                project: d.project,
                status: d.status,
                status_option: d.status_option,
                priority: d.priority,
                due: d.due,
                assignees: d.assignees,
                size: a.size,
                parent: a.parent,
                blocked_by: a.blocked_by,
                blocking: a.blocks,
                body,
                source_link: d.source_link,
                properties,
                idempotency_key: d.idempotency_key,
            };
            out.print(&hub.create_task(&req).await?)?;
        }
        Command::Tasks(TasksCommand::Update(a)) => {
            let a = *a;
            let body = text_or_file(&a.body, &a.body_file)?;
            let append_body = text_or_file(&a.append, &a.append_file)?;
            let blocked_by = if a.no_blockers {
                Some(Vec::new())
            } else if a.add_blocker.is_empty() && a.remove_blocker.is_empty() {
                a.blocked_by
            } else {
                let current = hub.get_task(&a.task_ref).await?.blocked_by;
                Some(edit_blockers(&current, &a.add_blocker, &a.remove_blocker))
            };
            let req = UpdateTaskRequest {
                title: a.title,
                status: a.status,
                status_option: a.status_option,
                priority: a.priority,
                due: a.due,
                clear_due: a.clear_due,
                assignees: (a.clear_assignees || !a.assignees.is_empty()).then_some(a.assignees),
                project: a.project,
                size: if a.clear_size {
                    Some(None)
                } else {
                    a.size.map(Some)
                },
                parent: if a.no_parent {
                    Some(None)
                } else {
                    a.parent.map(Some)
                },
                subtasks: a.subtasks,
                blocked_by,
                properties: a.props.properties()?,
                body,
                body_version: a.body_version,
                append_body,
                idempotency_key: a.idempotency_key,
                expect_title: a.expect_title,
            };
            out.print(&hub.update_task(&a.task_ref, &req).await?)?;
        }
        Command::Tasks(TasksCommand::Delete {
            task_ref,
            expect_title,
            idempotency_key,
        }) => {
            let q = DeleteTaskQuery {
                idempotency_key,
                expect_title,
            };
            out.print(&hub.delete_task(&task_ref, &q).await?)?;
        }
        Command::People { text } => {
            let mut people = hub.people().await?;
            if let Some(text) = text.map(|t| t.trim().to_lowercase()) {
                people.people.retain(|p| {
                    p.name.to_lowercase().contains(&text) || p.id.to_lowercase().contains(&text)
                });
            }
            out.print(&people)?;
        }
        Command::Projects {
            include_archived,
            command: None,
        } => out.print(
            &hub.list_projects(&ProjectsQuery { include_archived })
                .await?,
        )?,
        Command::Projects {
            command: Some(c), ..
        } => {
            let (project, req) = match c {
                ProjectsCommand::Archive { project } => (
                    project,
                    UpdateProjectRequest {
                        archived: Some(true),
                        ..UpdateProjectRequest::default()
                    },
                ),
                ProjectsCommand::Restore { project } => (
                    project,
                    UpdateProjectRequest {
                        archived: Some(false),
                        ..UpdateProjectRequest::default()
                    },
                ),
                ProjectsCommand::Repo {
                    project,
                    repo,
                    base,
                } => (
                    project,
                    UpdateProjectRequest {
                        repo: Some(repo),
                        base,
                        ..UpdateProjectRequest::default()
                    },
                ),
            };
            out.print(&hub.update_project(&project, &req).await?)?;
        }
        Command::Handoff(HandoffCommand::Machines) => out.print(&hub.handoff_machines().await?)?,
        Command::Handoff(HandoffCommand::Job { id }) => out.print(&hub.handoff_job(id).await?)?,
        Command::Handoff(HandoffCommand::Start {
            task_ref,
            machine,
            model,
            mode,
            note,
            repo,
            no_project,
            wait,
        }) => {
            let machines = hub.handoff_machines().await?.machines;
            let m = match &machine {
                Some(want) => machines
                    .iter()
                    .find(|m| &m.id == want || m.label.eq_ignore_ascii_case(want)),
                None => machines.iter().find(|m| m.online),
            }
            .ok_or_else(|| {
                anyhow::anyhow!("no such machine online; `atrium handoff machines` lists them")
            })?;
            let repo = if no_project {
                None
            } else if repo.is_some() {
                repo
            } else {
                let task = hub.get_task(&task_ref).await?;
                let projects = hub.projects().await?.projects;
                task.project
                    .and_then(|p| projects.into_iter().find(|x| x.id == p))
                    .and_then(|p| p.repo)
                    .map(|r| r.repo)
                    .filter(|r| m.places.iter().any(|x| &x.repo == r))
            };
            let model = model
                .or_else(|| m.models.first().map(|x| x.label.clone()))
                .ok_or_else(|| anyhow::anyhow!("{} offers no models", m.label))?;
            let req = HandoffJobRequest {
                machine: m.id.clone(),
                model,
                mode: match mode {
                    ModeArg::Plan => HandoffMode::Plan,
                    ModeArg::Do => HandoffMode::Do,
                    ModeArg::Research => HandoffMode::Research,
                },
                note,
                repo,
                t3_tools: true,
            };
            let mut job = hub.request_handoff(&task_ref, &req).await?;
            if wait {
                for _ in 0..60 {
                    if matches!(
                        job.state,
                        HandoffJobState::Started | HandoffJobState::Failed
                    ) {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    job = hub.handoff_job(job.id).await?;
                }
            }
            out.print(&job)?;
        }
        Command::Database { db_ref } => out.print(&hub.database(&db_ref).await?)?,
        Command::Suggest(a) => {
            let body = a.draft.body()?;
            let d = a.draft;
            let req = CreateSuggestionRequest {
                title: d.title,
                database: d.database,
                project: d.project,
                status: d.status,
                status_option: d.status_option,
                priority: d.priority,
                due: d.due,
                assignees: d.assignees,
                body,
                source_link: d.source_link,
                idempotency_key: d.idempotency_key,
            };
            let s = hub.create_suggestion(&req).await?;
            out.print(&json!({ "id": s.id, "status": s.status }))?;
        }
        Command::Suggestions(SuggestionsCommand::List { status, limit }) => {
            out.print(&hub.suggestions(status, limit).await?)?;
        }
        Command::Suggestions(SuggestionsCommand::Get { id }) => {
            out.print(&hub.get_suggestion(id).await?)?;
        }
        Command::Inbox(c) => inbox(&hub, &out, c).await?,
        Command::Search {
            query,
            project,
            include_archived,
            limit,
        } => {
            let q = query.join(" ");
            out.print(
                &hub.search(&q, project.as_deref(), include_archived, limit)
                    .await?,
            )?;
        }
        Command::Meetings(MeetingsCommand::List {
            from,
            to,
            days,
            account,
            project,
            kind,
            calendar,
            text,
            include_archived,
            limit,
        }) => {
            let to = match (to, days) {
                (Some(t), _) => Some(t),
                (None, Some(n)) => {
                    let start = from.unwrap_or_else(|| chrono::Local::now().date_naive());
                    Some(start + TimeDelta::days((n - 1).max(0)))
                }
                (None, None) => None,
            };
            let q = MeetingListQuery {
                from,
                to,
                account,
                project,
                kind,
                calendar,
                text,
                include_archived,
                limit,
            };
            out.print(&hub.list_meetings(&q).await?)?;
        }
        Command::Meetings(MeetingsCommand::Get { meeting_ref }) => {
            out.print(&hub.get_meeting(&meeting_ref).await?)?;
        }
        Command::Meetings(MeetingsCommand::Body {
            meeting_ref,
            markdown,
        }) => {
            let body = hub.meeting_body(&meeting_ref).await?;
            if markdown {
                print!("{}", body.markdown);
            } else {
                out.print(&body)?;
            }
        }
        Command::Meetings(MeetingsCommand::Create(a)) => {
            out.print(&hub.create_meeting(&meeting_request(a)?).await?)?;
        }
        Command::Meetings(MeetingsCommand::Update(a)) => {
            let req = UpdateMeetingRequest {
                title: a.title,
                start: a.start,
                end: a.end,
                date: a.date,
                end_date: a.end_date,
                timezone: a.timezone,
                kind: a.kind,
                project: a.project,
                clear_project: a.clear_project,
                attendees: (a.clear_attendees || !a.attendees.is_empty()).then_some(a.attendees),
                location: a.location,
                clear_location: a.clear_location,
                body: text_or_file(&a.body, &a.body_file)?,
                body_version: a.body_version,
                append_body: text_or_file(&a.append, &a.append_file)?,
                append_under: a.under,
                idempotency_key: a.idempotency_key,
            };
            out.print(&hub.update_meeting(&a.meeting_ref, &req).await?)?;
        }
        Command::Meetings(MeetingsCommand::Delete {
            meeting_ref,
            idempotency_key,
        }) => {
            out.print(
                &hub.delete_meeting(&meeting_ref, idempotency_key.as_deref())
                    .await?,
            )?;
        }
        Command::Calendars => out.print(&hub.calendar_status().await?)?,
        Command::Events => {
            let mut events = hub.events().await?;
            while let Some(e) = events.next().await {
                Out { compact: true }.print(&e?)?;
            }
        }
        Command::Ops { id } => {
            let spec = hub.openapi().await?;
            match id.as_deref().and_then(|id| find_op(&spec, id)) {
                Some((method, path, op)) => {
                    let schemas = referenced_schemas(&spec, op);
                    out.print(&json!({
                        "method": method.to_uppercase(),
                        "path": path,
                        "operation": op,
                        "schemas": schemas,
                    }))?;
                }
                None => {
                    let filter = id.unwrap_or_default();
                    let ops: Vec<_> = list_ops(&spec)
                        .into_iter()
                        .filter(|o| o[0].contains(&filter))
                        .collect();
                    if ops.is_empty() {
                        bail!("no operation matches {filter:?}; `atrium ops` lists them all");
                    }
                    if out.compact {
                        for [id, method, path, scope, effect, summary] in ops {
                            out.print(&json!({
                                "id": id, "method": method, "path": path,
                                "scope": scope, "effect": effect, "summary": summary,
                            }))?;
                        }
                    } else {
                        for [id, method, path, scope, effect, summary] in ops {
                            println!(
                                "{id:<20} {method:<6} {path:<30} {scope:<22} {effect:<9} {summary}"
                            );
                        }
                    }
                }
            }
        }
        Command::Call {
            id,
            params,
            body,
            body_file,
        } => {
            let spec = hub.openapi().await?;
            let Some((method, path, op)) = find_op(&spec, &id) else {
                bail!("the hub has no operation {id:?}; `atrium ops` lists them");
            };
            let path = build_path(path, op, &params)?;
            let body = match (body, body_file) {
                (Some(b), _) => Some(b),
                (None, Some(f)) => Some(read_file(&f)?),
                (None, None) => None,
            };
            let body: Option<Value> = body
                .map(|b| serde_json::from_str(&b).context("the body is not JSON"))
                .transpose()?;
            if op.get("requestBody").is_some() && body.is_none() {
                bail!("{id} takes a JSON body: pass --body or --body-file");
            }
            let method = method.to_uppercase().parse().context("bad method")?;
            out.print(&hub.request(method, &path, body.as_ref()).await?)?;
        }
        Command::Spec => out.print(&hub.openapi().await?)?,
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("atrium: {e:#}");
            match e.downcast_ref::<ClientError>() {
                Some(c) if c.is_unreachable() => ExitCode::from(3),
                Some(_) => ExitCode::from(2),
                None => ExitCode::FAILURE,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn spec() -> Value {
        json!({
            "paths": {
                "/v1/tasks/{ref}": {
                    "get": { "operationId": "tasks.get", "parameters": [{ "name": "ref", "in": "path" }] },
                    "patch": {
                        "operationId": "tasks.update",
                        "requestBody": { "content": { "application/json": { "schema": { "$ref": "#/components/schemas/UpdateTaskRequest" } } } }
                    }
                },
                "/v1/tasks": {
                    "get": {
                        "operationId": "tasks.list", "summary": "Find tasks",
                        "x-atrium-scope": "tasks:read", "x-atrium-effect": "read",
                        "parameters": [{ "name": "text", "in": "query" }, { "name": "limit", "in": "query" }]
                    }
                }
            },
            "components": { "schemas": {
                "UpdateTaskRequest": { "properties": { "status": { "$ref": "#/components/schemas/TaskStatus" } } },
                "TaskStatus": { "enum": ["todo", "done"] },
                "Unused": {}
            } }
        })
    }

    #[test]
    fn the_cli_is_well_formed() {
        Cli::command().debug_assert();
    }

    #[test]
    fn call_fills_path_and_query_parameters() {
        let spec = spec();
        let (method, path, op) = find_op(&spec, "tasks.get").unwrap();
        assert_eq!(method, "get");
        assert_eq!(
            build_path(path, op, &["ref=notion:work:a b:c".into()]).unwrap(),
            "/v1/tasks/notion:work:a%20b:c"
        );
        assert!(
            build_path(path, op, &[])
                .unwrap_err()
                .to_string()
                .contains("ref")
        );

        let (_, path, op) = find_op(&spec, "tasks.list").unwrap();
        assert_eq!(
            build_path(path, op, &["text=shader cache".into(), "limit=5".into()]).unwrap(),
            "/v1/tasks?text=shader+cache&limit=5"
        );
        let err = build_path(path, op, &["colour=red".into()]).unwrap_err();
        assert!(err.to_string().contains("colour"), "{err}");
        assert!(build_path(path, op, &["oops".into()]).is_err());
    }

    #[test]
    fn ops_are_listed_by_id_with_their_referenced_types() {
        let spec = spec();
        let ops = list_ops(&spec);
        let ids: Vec<&str> = ops.iter().map(|o| o[0].as_str()).collect();
        assert_eq!(ids, ["tasks.get", "tasks.list", "tasks.update"]);
        assert_eq!(ops[1][3], "tasks:read");
        let (_, _, update) = find_op(&spec, "tasks.update").unwrap();
        let schemas = referenced_schemas(&spec, update);
        let names: Vec<&String> = schemas.keys().collect();
        assert_eq!(names, ["TaskStatus", "UpdateTaskRequest"]);
    }

    fn task(id: &str, title: &str, extra: Value) -> TaskItem {
        let mut v = json!({
            "ref": format!("notion:work:77ade4f1-450f-82a0-8ce2-0712ef4f3d7e:{id}"),
            "title": title, "account": "work", "writable": true,
            "url": "https://app.notion.com/p/x", "updated_at": "2026-11-09T15:12:00Z",
        });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn tables_show_keys_or_refs_from_an_older_hub() {
        let keyed = task("a", "One", json!({"key": "VOP-1"}));
        let old = task("b", "Two", json!({}));
        assert_eq!(
            table_ids(&[keyed, old.clone()]),
            ["VOP-1".to_owned(), old.task_ref]
        );
    }

    #[test]
    fn cells_drop_control_characters() {
        assert_eq!(
            cell("Clear\u{1b}[2J screen\u{8}\n now"),
            "Clear[2J screen now"
        );
        assert_eq!(cell(" \t"), "-");
    }

    #[test]
    fn tables_have_one_line_per_task_and_notes() {
        let tasks = [
            task(
                "3d5de4f1-450f-8025-9a39-cee08e746af4",
                "Real time\tmultiplayer",
                json!({"key": "VOP-12", "status": "in_progress", "priority": "high", "assignees": ["ivan-sakal", "balsa"], "project": "vopus"}),
            ),
            task(
                "3d5de4f1-450f-8025-9a39-000000000001",
                "Opera scene",
                json!({"key": "XRI-3", "due": "2026-11-30", "writable": false, "project": "vopus"}),
            ),
        ];
        let ids = table_ids(&tasks);
        let table = task_table(&tasks, &ids, &["a note".into()]);
        assert_eq!(
            table,
            "id\tstatus\tpriority\tdue\tassignees\tupdated\ttitle\turl\n\
             VOP-12\tin_progress\thigh\t-\tivan-sakal,balsa\t2026-11-09\tReal time multiplayer\thttps://app.notion.com/p/x\n\
             XRI-3\t-\t-\t2026-11-30\t-\t2026-11-09\tOpera scene\thttps://app.notion.com/p/x\n\
             # id is the task's key: pass it to `atrium tasks get` or `atrium tasks update`\n\
             # to the user, name a task by its title, linked to its url\n\
             # read-only, writes are refused: XRI-…\n\
             # a note"
        );

        let mixed = [
            tasks[0].clone(),
            task("x1", "Laundry", json!({"project": "life"})),
        ];
        let table = task_table(&mixed, &["a".into(), "b".into()], &[]);
        assert!(
            table.starts_with(
                "id\tstatus\tpriority\tdue\tassignees\tupdated\tproject\ttitle\turl\n"
            )
        );
        assert!(table.contains("\tlife\tLaundry\t"), "{table}");
        assert_eq!(task_table(&[], &[], &[]), "# no tasks match");

        let family = [
            task(
                "p1",
                "Pack",
                json!({"key": "TAS-1", "size": "quick", "progress": {"done": 1, "total": 3}}),
            ),
            task(
                "k1",
                "Charger",
                json!({"key": "TAS-2", "parent": {"ref": "notion:work:db:p1", "key": "TAS-1", "title": "Pack"}}),
            ),
        ];
        let table = task_table(&family, &table_ids(&family), &[]);
        assert!(
            table.starts_with(
                "id\tstatus\tpriority\tdue\tassignees\tupdated\tsize\tparent\tsubtasks\ttitle\turl\n"
            ),
            "{table}"
        );
        assert!(table.contains("\tquick\t-\t1/3\tPack\t"), "{table}");
        assert!(table.contains("\t-\tTAS-1\t-\tCharger"), "{table}");

        let waiting = [task(
            "l1",
            "License",
            json!({"key": "TAS-5", "blocked": true, "blocked_by": [
                {"ref": "notion:work:db:b1", "key": "TAS-3", "title": "Build", "status": "in_progress"},
                {"ref": "notion:work:db:b2", "key": "TAS-4", "title": "Account", "status": "done"}]}),
        )];
        let table = task_table(&waiting, &table_ids(&waiting), &[]);
        assert!(table.contains("\tblocked_by\ttitle\t"), "{table}");
        assert!(table.contains("\tTAS-3\tLicense\t"), "{table}");
    }

    #[test]
    fn blockers_are_added_and_removed_by_key_or_ref() {
        let link = |r: &str, k: &str| TaskLink {
            task_ref: r.into(),
            key: Some(k.into()),
            title: String::new(),
            status: None,
            size: None,
            due: None,
            progress: None,
        };
        let current = [
            link("notion:p:db:a", "TAS-1"),
            link("notion:p:db:b", "TAS-2"),
        ];
        let out = edit_blockers(
            &current,
            &["tas-2".into(), "TAS-9".into()],
            &["notion:p:db:a".into()],
        );
        assert_eq!(out, ["notion:p:db:b", "TAS-9"]);
    }

    #[test]
    fn reviews_print_counts_flagged_tasks_and_recently_done_ones() {
        let flagged = task(
            "3d5de4f1-450f-8025-9a39-cee08e746af4",
            "Voice chat",
            json!({"key": "VOP-7", "status": "todo", "priority": "high", "assignees": ["veljko"]}),
        );
        let mut flagged = serde_json::to_value(&flagged).unwrap();
        flagged["warnings"] = json!(["stale", "idle_priority"]);
        let done = task(
            "3d5de4f1-450f-8025-9a39-000000000001",
            "Movement",
            json!({"key": "VOP-2", "status": "done"}),
        );
        let review: TaskReview = serde_json::from_value(json!({
            "project": "vopus", "date": "2026-11-10",
            "stale_days": 30, "idle_days": 14, "done_days": 14,
            "counts": { "open": 16, "todo": 9, "in_progress": 7, "blocked": 0, "no_status": 0,
                        "no_due": 16, "unassigned": 7 },
            "people": [{ "person": "veljko", "open": 2, "in_progress": 1 }],
            "flagged": [flagged],
            "recently_done": [done],
            "recently_done_truncated": false,
        }))
        .unwrap();
        let table = review_table(&review);
        assert_eq!(
            table,
            "# vopus on 2026-11-10: 16 open (9 todo, 7 in_progress, 0 blocked, 0 without status), \
             16 without a due date, 7 unassigned\n\
             # open per person: veljko 2 (1 in progress)\n\
             # flagged: stale = no edit for 30+ days, idle_* = no edit for 14+ days\n\
             id\tstatus\tpriority\tdue\tassignees\tupdated\twarnings\ttitle\turl\n\
             VOP-7\ttodo\thigh\t-\tveljko\t2026-11-09\tstale,idle_priority\tVoice chat\thttps://app.notion.com/p/x\n\
             # done or cancelled, last edited in the last 14 days:\n\
             id\tstatus\tpriority\tdue\tassignees\tupdated\ttitle\turl\n\
             VOP-2\tdone\t-\t-\t-\t2026-11-09\tMovement\thttps://app.notion.com/p/x\n\
             # id is the task's key: pass it to `atrium tasks get` or `atrium tasks update`\n\
             # to the user, name a task by its title, linked to its url"
        );
    }

    #[test]
    fn enums_parse_as_the_api_spells_them() {
        assert_eq!(
            parse_enum::<TaskStatus>("in_progress"),
            Ok(TaskStatus::InProgress)
        );
        assert!(parse_enum::<Priority>("P1").is_err());
    }

    #[test]
    fn complete_sets_fields_of_the_action_or_its_change() {
        let change = Action::UpdateTask {
            task: "notion:personal:db:p".into(),
            change: UpdateTaskRequest::default(),
        };
        let set = ["due=2026-11-24".to_owned(), "priority=high".to_owned()];
        let Action::UpdateTask { change, .. } = changed_action(&change, &set).unwrap() else {
            panic!("kept its kind");
        };
        assert_eq!(change.due, "2026-11-24".parse().ok());
        assert_eq!(change.priority, Some(Priority::High));

        let task = Action::CreateTask(TaskDraft {
            title: "Reply to Lena".into(),
            ..TaskDraft::default()
        });
        let set = ["title=Reply to Lena about VAT".to_owned()];
        let Action::CreateTask(d) = changed_action(&task, &set).unwrap() else {
            panic!("kept its kind");
        };
        assert_eq!(d.title, "Reply to Lena about VAT");
        assert!(changed_action(&task, &["due=Monday".to_owned()]).is_err());
        assert!(changed_action(&task, &["no-equals".to_owned()]).is_err());
    }

    #[test]
    fn a_quote_comes_from_a_meeting_note() {
        let common = |key: &str| AddCommon {
            source_key: Some(key.into()),
            item_title: None,
            quote: Some(" Mara sends the budget by Friday ".into()),
        };
        let Some(Origin::Meeting {
            note_id, excerpt, ..
        }) = common("note:b5277eb5").source().unwrap()
        else {
            panic!("a meeting note");
        };
        assert_eq!(note_id, "b5277eb5");
        assert_eq!(excerpt.as_deref(), Some("Mara sends the budget by Friday"));
        assert!(common("email:personal:m1").source().is_err());
    }

    #[test]
    fn the_inbox_parses_its_commands() {
        let cli = Cli::try_parse_from([
            "atrium",
            "inbox",
            "add",
            "change",
            "TAS-12",
            "--due",
            "2026-11-28",
            "--source-key",
            "email:personal:m1",
        ])
        .unwrap();
        let Command::Inbox(InboxCommand::Add(add)) = cli.command else {
            panic!("an inbox add");
        };
        assert!(matches!(*add, InboxAddCommand::Change { .. }));
        let id = Uuid::new_v4().to_string();
        assert!(
            Cli::try_parse_from([
                "atrium",
                "inbox",
                "complete",
                &id,
                "--set",
                "due=2026-11-24"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["atrium", "inbox", "return", &id]).is_err());
    }
}
