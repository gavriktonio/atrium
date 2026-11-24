//! The hub's operations for agents and apps: one function per operation,
//! each taking the caller's [`Principal`] and enforcing its scopes and
//! account allow-lists. The REST handlers in [`crate::api`] and the MCP
//! tools in [`crate::mcp`] are thin wrappers over these, so they cannot
//! drift apart (ADR 0010).
//!
//! Reads come from the task cache and only ever cover accounts the caller
//! may read. The cache treats an empty account list as "all accounts", so
//! every read here goes through [`readable`] and answers with nothing when
//! the caller can read no account. Writes go through the outbox with the
//! principal's name as the audited actor.
//!
//! The synchronous functions read and write SQLite: async callers run them
//! through [`db::blocking`]. The async ones do that for their own database
//! work.

use std::collections::{BTreeSet, HashMap};
use std::fmt;

use atrium_core::api::{
    CreateSuggestionRequest, CreateTaskRequest, DatabaseInfo, DeleteTaskQuery, HubEvent,
    LocalJobsStatus, PeopleResponse, PersonInfo, PersonLoad, PersonOption, ProjectInfo,
    ProjectRepo, ProjectsQuery, ProjectsResponse, ReviewCounts, ReviewedTask, SearchHit,
    SearchResponse, TaskBody, TaskItem, TaskList, TaskListQuery, TaskReview, TaskReviewQuery,
    TaskWarning, TodayResponse, UpdateProjectRequest, UpdateTaskRequest, WriteResult, WriteStatus,
    database_ref, parse_database_ref, parse_task_ref, task_ref,
};
use atrium_core::connector::{BodyEdit, PageBody, TaskSink};
use atrium_core::model::{
    AccountId, ContainerRef, PersonId, Priority, ProjectId, SourceRef, Task, TaskDraft, TaskStatus,
};

use atrium_core::inbox::AddInboxItemRequest;
use atrium_core::suggestion::{Action, Suggestion};
use atrium_store::outbox::Enqueued;
use chrono::{NaiveDate, Utc};
use chrono_tz::Tz;
use dependencies::Dependencies;
use family::Family;
use uuid::Uuid;

use crate::api::Api;
use crate::db;
use crate::knowledge::SearchFilter;
use crate::notion::Write;
use crate::registry::{Registry, Target};
use crate::tasks::{Cache, KeyPrefix, SyncStatus, TaskFilter, valid_prefix};
use crate::tokens::{Forbidden, Principal, Scope};

pub mod dependencies;
pub mod family;
pub mod handoff;
pub mod inbox;
pub mod meetings;
pub mod messages;

pub use handoff::handoff_task;

/// Tasks returned by [`list_tasks`] without a `limit`, and at most.
pub const DEFAULT_LIMIT: usize = 50;
pub const MAX_LIMIT: usize = 200;
/// Search hits returned without a `limit`, and at most.
pub const DEFAULT_HITS: usize = 5;
/// [`review_tasks`] defaults, in days, and the most it accepts.
pub const STALE_DAYS: u32 = 30;
pub const IDLE_DAYS: u32 = 14;
pub const DONE_DAYS: u32 = 14;
const MAX_DAYS: u32 = 3_650;
pub const MAX_HITS: usize = 20;

pub const MAX_TITLE: usize = 2_000;
const MAX_BODY: usize = 50_000;
pub(crate) const MAX_LINK: usize = 2_000;
pub(crate) const MAX_KEY: usize = 200;
const MAX_QUERY: usize = 500;

/// Why an operation was refused. REST maps these to 400, 403, 404, 409,
/// 503 and 500; MCP returns them as tool errors.
#[derive(Debug)]
pub enum Error {
    BadInput(String),
    Forbidden(Forbidden),
    NotFound(String),
    /// A read-only account, or a database the hub cannot write to.
    Conflict(String),
    Unavailable(String),
    Internal(anyhow::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadInput(m) | Self::NotFound(m) | Self::Conflict(m) | Self::Unavailable(m) => {
                f.write_str(m)
            }
            Self::Forbidden(e) => e.fmt(f),
            Self::Internal(e) => write!(f, "{e:#}"),
        }
    }
}

impl From<Forbidden> for Error {
    fn from(e: Forbidden) -> Self {
        Self::Forbidden(e)
    }
}

impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        Self::Internal(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

fn bad<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::BadInput(msg.into()))
}

/// The accounts whose tasks the caller may read; 403 without any
/// `tasks:read` scope. May be empty (a scope for an account that is not
/// configured): callers must then answer with nothing.
fn readable(api: &Api, p: &Principal) -> Result<Vec<String>> {
    let any = p
        .scopes
        .iter()
        .any(|s| matches!(s, Scope::All | Scope::TasksRead(_)));
    if !any {
        return Err(Forbidden {
            principal: p.name.clone(),
            scope: Scope::TasksRead(None),
        }
        .into());
    }
    Ok(p.readable_accounts(api.hub.accounts().iter().map(|a| a.id.as_str())))
}

/// 403 without any `tasks:write` scope, checked before a write's input is
/// resolved or validated, so a token that may not write at all learns that
/// first. The precise per-account check follows once the target is known.
fn may_write_somewhere(p: &Principal) -> Result<()> {
    let any = p
        .scopes
        .iter()
        .any(|s| matches!(s, Scope::All | Scope::TasksWrite(_)));
    if any {
        Ok(())
    } else {
        Err(Forbidden {
            principal: p.name.clone(),
            scope: Scope::TasksWrite(None),
        }
        .into())
    }
}

fn is_account(api: &Api, id: &str) -> bool {
    api.hub.accounts().iter().any(|a| a.id == id)
}

fn item(api: &Api, t: &Task) -> TaskItem {
    TaskItem::new(t, api.hub.is_writable(&t.source.container.account))
}

/// A task's links to other tasks: its family and its dependencies.
type Links = (Family, Dependencies);

/// The links of each of `tasks`, in order.
fn links_of(cache: &Cache, tasks: &[&Task]) -> anyhow::Result<Vec<Links>> {
    let families = family::of(cache, tasks)?;
    let dependencies = dependencies::of(cache, tasks)?;
    Ok(families.into_iter().zip(dependencies).collect())
}

/// `item` with its parent, subtasks, progress and next subtask, and the
/// tasks it is blocked by and blocking.
fn with_links(item: TaskItem, (f, d): Links) -> TaskItem {
    TaskItem {
        parent: f.parent,
        subtasks: f.subtasks,
        progress: f.progress,
        next: f.next,
        blocked_by: d.blocked_by,
        blocking: d.blocking,
        blocked: d.blocked,
        ..item
    }
}

/// Tasks as lists return them, each with its key, latest thread and
/// links, and without their other properties.
fn items<'a>(api: &Api, tasks: impl IntoIterator<Item = &'a Task>) -> Result<Vec<TaskItem>> {
    let tasks: Vec<&Task> = tasks.into_iter().collect();
    let keys = api.tasks.keys_of(tasks.iter().map(|t| &t.source))?;
    let mut threads = api.handoffs.latest(tasks.iter().map(|t| &t.source))?;
    let links = links_of(&api.tasks, &tasks)?;
    Ok(tasks
        .into_iter()
        .zip(links)
        .map(|(t, l)| {
            let item = TaskItem {
                key: keys.get(&t.source).cloned(),
                thread: threads.remove(&task_ref(&t.source)),
                ..item(api, t)
            };
            with_links(item, l).brief()
        })
        .collect())
}

/// How a connector's error reads to the caller.
pub(crate) fn source_error(e: atrium_core::Error) -> Error {
    use atrium_core::Error as E;
    match e {
        E::NotFound(m) => Error::NotFound(m),
        E::Conflict(m) => Error::Conflict(m),
        E::Mapping(m) => Error::BadInput(m),
        E::Config(m) => Error::Internal(anyhow::anyhow!(m)),
        other => Error::Unavailable(other.to_string()),
    }
}

/// `item`'s key, latest thread and links, looked up off the async runtime.
async fn with_key(api: &Api, mut item: TaskItem) -> Result<TaskItem> {
    let Some(source) = parse_task_ref(&item.task_ref) else {
        return Ok(item);
    };
    let (tasks, handoffs) = (api.tasks.clone(), api.handoffs.clone());
    let (keys, threads, links) = db::blocking(move || -> anyhow::Result<_> {
        let links = match tasks.get(&source)? {
            Some(t) => links_of(&tasks, &[&t])?.pop(),
            None => None,
        };
        Ok((
            tasks.keys_of([&source])?,
            handoffs.latest([&source])?,
            links,
        ))
    })
    .await?;
    item.key = keys.into_values().next();
    item.thread = threads.into_values().next();
    Ok(match links {
        Some(l) => with_links(item, l),
        None => item,
    })
}

fn me(api: &Api, reg: &Registry) -> Option<PersonId> {
    api.me.as_deref().and_then(|m| reg.resolve_me(m))
}

/// The ids of archived projects.
fn archived(api: &Api) -> Result<BTreeSet<ProjectId>> {
    Ok(api.archive.ids()?)
}

/// The projects a read leaves out: the archived ones, unless the caller
/// asked for them (`include`) or named a project (`named`).
pub fn hidden_projects(api: &Api, include: bool, named: Option<&str>) -> Result<Vec<ProjectId>> {
    if include || named.is_some_and(|p| !p.trim().is_empty()) {
        return Ok(Vec::new());
    }
    Ok(archived(api)?.into_iter().collect())
}

/// Whether the caller may read every configured account (`*`, or an
/// account-wide `tasks:read`).
fn reads_every_account(api: &Api, p: &Principal) -> bool {
    api.hub
        .accounts()
        .iter()
        .all(|a| p.allows(&Scope::TasksRead(Some(a.id.clone()))))
}

/// Whether the caller may see an inbox item of `account` (from
/// [`inbox::item_account`]) and its events. Reviewing needs
/// `suggestions:review` on top; this is the account half, the same rule as
/// for tasks: read access to the suggestion's account. A suggestion whose
/// account cannot be resolved (no database and no known project, e.g. a
/// capture the model could not place) may be about any account, so only a
/// caller that can read every configured account sees it.
pub fn may_see_suggestion(api: &Api, p: &Principal, account: Option<&str>) -> bool {
    match account {
        Some(a) => p.allows(&Scope::TasksRead(Some(a.to_owned()))),
        None => reads_every_account(api, p),
    }
}

/// Whether the caller may see `event`: events of an account need read
/// access to it, and suggestion events follow [`may_see_suggestion`].
pub fn visible(api: &Api, p: &Principal, event: &HubEvent) -> bool {
    match event {
        HubEvent::SuggestionCreated { account, .. }
        | HubEvent::SuggestionUpdated { account, .. }
        | HubEvent::InboxChanged { account, .. } => may_see_suggestion(api, p, account.as_deref()),
        HubEvent::MeetingsChanged { account, .. } => {
            p.allows(&Scope::MeetingsRead(Some(account.clone())))
        }
        HubEvent::MessageReceived { account, .. } => {
            p.allows(&Scope::MessagesRead(Some(account.clone())))
        }
        // An inbox item's hand-off follows the item.
        HubEvent::HandoffChanged { task, account, .. }
            if task.starts_with(crate::handoffs::ITEM_PREFIX) =>
        {
            p.allows(&Scope::InboxRead)
                && may_see_suggestion(api, p, Some(account.as_str()).filter(|a| !a.is_empty()))
        }
        // Archiving hides tasks and calendar entries alike.
        HubEvent::ProjectChanged {
            account: Some(account),
            ..
        } => {
            p.allows(&Scope::TasksRead(Some(account.clone())))
                || p.allows(&Scope::MeetingsRead(Some(account.clone())))
        }
        // A finished write is seen by whoever may read its account's tasks
        // or calendar entries (both kinds of write report through it).
        HubEvent::WriteFinished { account, .. } => {
            p.allows(&Scope::TasksRead(Some(account.clone())))
                || p.allows(&Scope::MeetingsRead(Some(account.clone())))
        }
        _ => event
            .account()
            .is_none_or(|a| p.allows(&Scope::TasksRead(Some(a.to_owned())))),
    }
}

/// Open tasks due today (in `hub.timezone`) or earlier that are the user's.
pub fn today(api: &Api, p: &Principal) -> Result<TodayResponse> {
    let accounts = readable(api, p)?;
    let date = Utc::now().with_timezone(&api.timezone).date_naive();
    let me = me(api, &api.registry());
    let tasks = if accounts.is_empty() {
        Vec::new()
    } else {
        let hidden = hidden_projects(api, false, None)?;
        api.tasks.today(me.as_deref(), date, &accounts, &hidden)?
    };
    Ok(TodayResponse {
        date,
        timezone: api.timezone.name().to_owned(),
        note: me.is_none().then(|| {
            "hub.me is not set or not in the people directory, so these are everyone's tasks"
                .to_owned()
        }),
        me,
        tasks: items(api, &tasks)?,
    })
}

pub fn list_tasks(api: &Api, p: &Principal, q: TaskListQuery) -> Result<TaskList> {
    let mut accounts = readable(api, p)?;
    if let Some(a) = q
        .account
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty())
    {
        if !is_account(api, a) {
            return bad(format!("unknown account {a:?}"));
        }
        p.require(&Scope::TasksRead(Some(a.to_owned())))?;
        accounts = vec![a.to_owned()];
    }
    if accounts.is_empty() {
        return Ok(TaskList {
            tasks: Vec::new(),
            truncated: false,
        });
    }
    let assignee = match q.assignee.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(a) if a.eq_ignore_ascii_case("me") => match me(api, &api.registry()) {
            Some(me) => Some(me),
            None => return bad("hub.me is not set or not in the people directory"),
        },
        Some(a) => Some(a.to_owned()),
    };
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let project = q.project.filter(|p| !p.trim().is_empty());
    let parent = match q.parent.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(r) => {
            let source = resolve(&api.tasks, &accounts, r)?;
            let Some(parent) = api.tasks.get(&source)? else {
                return Err(Error::NotFound(format!("no task {r}")));
            };
            Some(parent)
        }
    };
    let filter = TaskFilter {
        accounts,
        exclude_projects: hidden_projects(api, q.include_archived, project.as_deref())?,
        project,
        assignee,
        due_on_or_before: q.due_on_or_before,
        due_on_or_after: q.due_on_or_after,
        include_done: q.include_done,
        text: q.text,
        size: q.size,
        parent: parent.as_ref().map(|p| p.source.clone()),
        top_level: q.top_level,
        blocked: q.blocked,
        limit: Some(limit + 1),
        ..TaskFilter::default()
    };
    let mut tasks = api.tasks.query(&filter)?;
    // A parent's subtasks come in their order.
    if let Some(p) = &parent {
        let at = |t: &Task| p.subtasks.iter().position(|s| *s == t.source.external_id);
        tasks.sort_by_key(|t| at(t).unwrap_or(usize::MAX));
    }
    let truncated = tasks.len() > limit;
    tasks.truncate(limit);
    Ok(TaskList {
        tasks: items(api, &tasks)?,
        truncated,
    })
}

/// What in a project's task list needs attention: open tasks with
/// [`TaskWarning`]s, counts, each person's open tasks, and recently done
/// tasks. Day counts are in `hub.timezone`.
pub fn review_tasks(api: &Api, p: &Principal, q: TaskReviewQuery) -> Result<TaskReview> {
    let accounts = readable(api, p)?;
    let reg = api.registry();
    let project = q.project.trim().to_owned();
    if reg.project(&project).is_none() {
        return bad(format!(
            "unknown project {project:?}; projects.list has the ids"
        ));
    }
    if let Some(a) = reg.project_account(&project) {
        p.require(&Scope::TasksRead(Some(a)))?;
    }
    let days = |v: Option<u32>, default: u32, name: &str| match v.unwrap_or(default) {
        d @ 1..=MAX_DAYS => Ok(d),
        _ => bad(format!("{name} must be between 1 and {MAX_DAYS}")),
    };
    let stale_days = days(q.stale_days, STALE_DAYS, "stale_days")?;
    let idle_days = days(q.idle_days, IDLE_DAYS, "idle_days")?;
    let done_days = days(q.done_days, DONE_DAYS, "done_days")?;
    let date = Utc::now().with_timezone(&api.timezone).date_naive();
    let tasks = if accounts.is_empty() {
        Vec::new()
    } else {
        api.tasks.query(&TaskFilter {
            accounts,
            project: Some(project.clone()),
            include_done: true,
            ..TaskFilter::default()
        })?
    };
    // A container not synced yet counts as having an assignee field.
    let no_assignee_field: Vec<ContainerRef> = api
        .tasks
        .sync_status()?
        .into_iter()
        .filter(|s| s.maps_assignee == Some(false))
        .map(|s| s.container)
        .collect();
    let limits = ReviewLimits {
        stale_days,
        idle_days,
        done_days,
    };
    let waiting = dependencies::waiting(&api.tasks, &tasks)?;
    let r = review_of(
        &tasks,
        date,
        api.timezone,
        &no_assignee_field,
        &waiting,
        limits,
    );
    let flagged_items = items(api, r.flagged.iter().map(|(t, _)| *t))?;
    Ok(TaskReview {
        project,
        date,
        stale_days,
        idle_days,
        done_days,
        counts: r.counts,
        people: r.people,
        flagged: flagged_items
            .into_iter()
            .zip(r.flagged)
            .map(|(task, (_, warnings))| ReviewedTask { task, warnings })
            .collect(),
        recently_done: items(api, r.done)?,
        recently_done_truncated: r.done_truncated,
    })
}

/// The day limits of a review.
#[derive(Clone, Copy)]
struct ReviewLimits {
    stale_days: u32,
    idle_days: u32,
    done_days: u32,
}

/// [`review_tasks`] before its tasks become [`TaskItem`]s.
struct Review<'a> {
    counts: ReviewCounts,
    people: Vec<PersonLoad>,
    flagged: Vec<(&'a Task, Vec<TaskWarning>)>,
    done: Vec<&'a Task>,
    done_truncated: bool,
}

/// Reviews one project's `tasks` (done ones included) on `date`. A task's
/// age is the number of calendar days in `tz` since its last edit.
/// `waiting` says, for tasks with known blockers, whether one is still
/// open (see [`dependencies::waiting`]).
fn review_of<'a>(
    tasks: &'a [Task],
    date: NaiveDate,
    tz: Tz,
    no_assignee_field: &[ContainerRef],
    waiting: &HashMap<SourceRef, bool>,
    limits: ReviewLimits,
) -> Review<'a> {
    let age = |t: &Task| {
        (date - t.updated_at.with_timezone(&tz).date_naive())
            .num_days()
            .max(0)
    };
    let mut r = Review {
        counts: ReviewCounts::default(),
        people: Vec::new(),
        flagged: Vec::new(),
        done: Vec::new(),
        done_truncated: false,
    };
    for t in tasks {
        if matches!(t.status, Some(TaskStatus::Done | TaskStatus::Cancelled)) {
            if age(t) <= i64::from(limits.done_days) {
                r.done.push(t);
            }
            continue;
        }
        let c = &mut r.counts;
        c.open += 1;
        let waits = waiting.get(&t.source).copied();
        match t.status {
            _ if waits == Some(true) => c.blocked += 1,
            Some(TaskStatus::Todo) => c.todo += 1,
            Some(TaskStatus::InProgress) => c.in_progress += 1,
            Some(TaskStatus::Blocked) => c.blocked += 1,
            _ => c.no_status += 1,
        }
        if t.due.is_none() {
            c.no_due += 1;
        }
        for a in &t.assignees {
            let load = match r.people.iter_mut().position(|l| &l.person == a) {
                Some(i) => &mut r.people[i],
                None => {
                    r.people.push(PersonLoad {
                        person: a.clone(),
                        open: 0,
                        in_progress: 0,
                    });
                    r.people.last_mut().expect("just pushed")
                }
            };
            load.open += 1;
            load.in_progress += usize::from(t.status == Some(TaskStatus::InProgress));
        }
        let idle = age(t) >= i64::from(limits.idle_days);
        let mut warnings = Vec::new();
        if t.due.is_some_and(|d| d < date) {
            warnings.push(TaskWarning::Overdue);
        }
        if age(t) >= i64::from(limits.stale_days) {
            warnings.push(TaskWarning::Stale);
        }
        if t.assignees.is_empty() && !no_assignee_field.contains(&t.source.container) {
            warnings.push(TaskWarning::Unassigned);
            r.counts.unassigned += 1;
        }
        if idle && matches!(t.priority, Some(Priority::Urgent | Priority::High)) {
            warnings.push(TaskWarning::IdlePriority);
        }
        if idle && t.status == Some(TaskStatus::InProgress) {
            warnings.push(TaskWarning::IdleInProgress);
        }
        if t.status == Some(TaskStatus::Blocked) || waits == Some(true) {
            warnings.push(TaskWarning::Blocked);
        }
        if t.status == Some(TaskStatus::Blocked) && waits == Some(false) {
            warnings.push(TaskWarning::Unblocked);
        }
        if t.status.is_none() && t.status_option.is_none() {
            warnings.push(TaskWarning::NoStatus);
        }
        if !warnings.is_empty() {
            r.flagged.push((t, warnings));
        }
    }
    r.people
        .sort_by(|a, b| b.open.cmp(&a.open).then_with(|| a.person.cmp(&b.person)));
    r.done.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
    r.done_truncated = r.done.len() > DEFAULT_LIMIT;
    r.done.truncate(DEFAULT_LIMIT);
    r
}

/// The Notion page id in a page URL, or a bare page id with or without
/// dashes, in the cache's form (`8-4-4-4-12`, lowercase). A database view
/// link names the open page in its `p` parameter; its path is the database.
fn page_id(s: &str) -> Option<String> {
    let url = s.starts_with("https://") || s.starts_with("http://");
    let opened = s
        .split_once('?')
        .and_then(|(_, q)| q.split(['&', '#']).find_map(|kv| kv.strip_prefix("p=")))
        .filter(|p| !p.is_empty());
    let id = match opened {
        Some(p) if url => p,
        _ if url => s
            .split(['?', '#'])
            .next()?
            .trim_end_matches('/')
            .rsplit('/')
            .next()?,
        _ => s,
    };
    let hex: String = id.chars().filter(|c| *c != '-').collect();
    let hex = if url {
        hex.get(hex.len().checked_sub(32)?..)?
    } else if hex.len() == 32 {
        &hex
    } else {
        return None;
    };
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let h = hex.to_ascii_lowercase();
    Some(format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    ))
}

/// A task key: `VOP-42`, any case, an optional `-` and leading `#`.
/// Returns the prefix (uppercase) and the number.
fn parse_key(s: &str) -> Option<(String, i64)> {
    let s = s.strip_prefix('#').unwrap_or(s);
    let prefix: String = s.chars().take_while(char::is_ascii_alphabetic).collect();
    let rest = &s[prefix.len()..];
    let digits = rest.strip_prefix('-').unwrap_or(rest);
    let ok = valid_prefix(&prefix)
        && (1..=7).contains(&digits.len())
        && digits.chars().all(|c| c.is_ascii_digit());
    ok.then(|| Some((prefix.to_ascii_uppercase(), digits.parse().ok()?)))
        .flatten()
}

/// Whether `a` and `b` are one edit apart (a changed, added, removed or
/// swapped letter).
fn one_edit(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a == b {
        return false;
    }
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let (x, y) = (&a[start..], &b[start..]);
    match x.len().abs_diff(y.len()) {
        0 => x[1..] == y[1..] || (x.len() >= 2 && x[0] == y[1] && x[1] == y[0] && x[2..] == y[2..]),
        1 => x.get(1..) == Some(y) || y.get(1..) == Some(x),
        _ => false,
    }
}

/// The task a `{ref}` argument names: a task ref, a key (`VOP-42`), a
/// Notion page URL or a bare page id. Keys, URLs and page ids only find
/// tasks in `accounts`; one elsewhere answers like an unknown one.
pub fn resolve(cache: &Cache, accounts: &[String], r: &str) -> Result<SourceRef> {
    let s = r.trim();
    if let Some(source) = parse_task_ref(s) {
        return Ok(source);
    }
    if let Some(id) = page_id(s) {
        let mut found: Vec<SourceRef> = cache
            .find_external(&id)?
            .into_iter()
            .filter(|f| accounts.contains(&f.container.account))
            .collect();
        return match found.len() {
            0 => Err(Error::NotFound(format!("no task with page id {id}"))),
            1 => Ok(found.remove(0)),
            _ => bad(format!(
                "page {id} is in several databases; pass the task's key or ref"
            )),
        };
    }
    if let Some((prefix, n)) = parse_key(s) {
        let key = format!("{prefix}-{n}");
        let prefixes: Vec<KeyPrefix> = cache
            .prefixes()?
            .into_iter()
            .filter(|k| accounts.contains(&k.container.account))
            .collect();
        let Some(kp) = prefixes
            .iter()
            .find(|k| k.prefix.eq_ignore_ascii_case(&prefix))
        else {
            let primary: Vec<&str> = prefixes
                .iter()
                .filter(|k| k.primary)
                .map(|k| k.prefix.as_str())
                .collect();
            let hint = primary
                .iter()
                .find(|p| one_edit(p, &prefix))
                .map(|p| format!(" (did you mean {p}?)"))
                .unwrap_or_default();
            return bad(format!(
                "no key prefix {prefix}{hint}; the prefixes are {}",
                primary.join(", ")
            ));
        };
        return match cache.keyed(&kp.container, n)? {
            Some(k) if k.live => Ok(k.source),
            Some(k) => Err(Error::NotFound(format!(
                "{key} ({:?}) is no longer in Notion",
                k.title
            ))),
            None => Err(Error::NotFound(format!("no task {key}"))),
        };
    }
    bad(format!(
        "{r:?} is not a task key (VOP-42), ref, Notion page URL or page id"
    ))
}

/// The accounts a caller may name tasks in: those it may read or write.
fn reachable(api: &Api, p: &Principal) -> Vec<String> {
    api.hub
        .accounts()
        .iter()
        .map(|a| a.id.clone())
        .filter(|a| {
            p.allows(&Scope::TasksRead(Some(a.clone())))
                || p.allows(&Scope::TasksWrite(Some(a.clone())))
        })
        .collect()
}

pub fn get_task(api: &Api, p: &Principal, r: &str) -> Result<TaskItem> {
    let accounts = readable(api, p)?;
    let source = resolve(&api.tasks, &accounts, r)?;
    p.require(&Scope::TasksRead(Some(source.container.account.clone())))?;
    match api.tasks.get(&source)? {
        Some(t) => {
            let key = api.tasks.keys_of([&t.source])?.into_values().next();
            let thread = api.handoffs.latest([&t.source])?.into_values().next();
            let links = links_of(&api.tasks, &[&t])?.pop().unwrap_or_default();
            let item = TaskItem {
                key,
                thread,
                ..item(api, &t)
            };
            Ok(with_links(item, links))
        }
        None => Err(Error::NotFound(format!("no task {r}"))),
    }
}

/// A task's page body, read from its source now.
pub async fn get_task_body(api: &Api, p: &Principal, r: &str) -> Result<TaskBody> {
    let (tasks, accounts, r_) = (api.tasks.clone(), readable(api, p)?, r.to_owned());
    let source = db::blocking(move || -> Result<SourceRef> {
        let source = resolve(&tasks, &accounts, &r_)?;
        match tasks.get(&source)? {
            Some(_) => Ok(source),
            None => Err(Error::NotFound(format!("no task {r_}"))),
        }
    })
    .await?;
    p.require(&Scope::TasksRead(Some(source.container.account.clone())))?;
    let body = api
        .hub
        .connector()
        .task_body(&source)
        .await
        .map_err(source_error)?;
    let writable = api.hub.is_writable(&source.container.account);
    let body = body_view(body, writable, "the account is read-only");
    Ok(TaskBody {
        task_ref: task_ref(&source),
        markdown: body.markdown,
        editable: body.editable,
        reason: body.reason,
        version: body.version,
        truncated: body.truncated,
    })
}

/// A body as a caller sees it: not editable where the hub cannot write,
/// for the reason `read_only`.
pub(crate) fn body_view(body: PageBody, writable: bool, read_only: &str) -> PageBody {
    PageBody {
        editable: body.editable && writable,
        reason: match body.reason {
            None if body.editable && !writable => Some(read_only.into()),
            reason => reason,
        },
        ..body
    }
}

/// The body change a `tasks.update` or `meetings.update` asks for: `body`
/// (with its `body_version`) replaces, `append_body` adds, at the end or
/// under the heading `under`.
pub(crate) fn body_edit(
    body: Option<String>,
    version: Option<String>,
    append: Option<String>,
    under: Option<String>,
) -> Result<Option<BodyEdit>> {
    let under = under.map(|h| h.trim().to_owned());
    let edit = match (body, append) {
        (Some(_), Some(_)) => return bad("give either body or append_body, not both"),
        (Some(_), None) if under.is_some() => {
            return bad("append_under goes with append_body");
        }
        (Some(markdown), None) => Some(BodyEdit::Replace {
            markdown,
            base: version.filter(|v| !v.trim().is_empty()),
        }),
        (None, Some(markdown)) if markdown.trim().is_empty() => {
            return bad("append_body is empty");
        }
        (None, Some(_)) if under.as_deref() == Some("") => {
            return bad("append_under is empty: name a heading, e.g. Agenda");
        }
        (None, Some(markdown)) => Some(match under {
            Some(heading) if heading.chars().count() > MAX_TITLE => {
                return bad(format!("append_under is over {MAX_TITLE} characters"));
            }
            Some(heading) => BodyEdit::AppendUnder { heading, markdown },
            None => BodyEdit::Append { markdown },
        }),
        (None, None) if version.is_some() => {
            return bad("body_version goes with body");
        }
        (None, None) if under.is_some() => return bad("append_under goes with append_body"),
        (None, None) => None,
    };
    if let Some(
        BodyEdit::Replace { markdown, .. }
        | BodyEdit::Append { markdown }
        | BodyEdit::AppendUnder { markdown, .. },
    ) = &edit
        && markdown.chars().count() > MAX_BODY
    {
        return bad(format!("the body is over {MAX_BODY} characters"));
    }
    Ok(edit)
}

/// One task database with its properties, as `list_projects` shows it.
pub fn get_database(api: &Api, p: &Principal, r: &str) -> Result<DatabaseInfo> {
    let Some(container) = parse_database_ref(r.trim()) else {
        return bad(format!(
            "{r:?} is not a database ref (connector:account:database, from list_projects)"
        ));
    };
    // Named, so found even when its project is archived.
    let all = ProjectsQuery {
        include_archived: true,
    };
    let mut db = list_projects(api, p, all)?
        .databases
        .into_iter()
        .find(|d| parse_database_ref(&d.db_ref).as_ref() == Some(&container))
        .ok_or_else(|| Error::NotFound(format!("no task database {r}")))?;
    db.properties = api
        .tasks
        .fields_of(&container)?
        .map(|f| f.properties)
        .unwrap_or_default();
    Ok(db)
}

/// Checks a status option and properties against what the last sync saw
/// of the database; unknown until its first sync, and then the connector
/// checks them when it writes.
fn check_fields(
    tasks: &Cache,
    container: &ContainerRef,
    status: Option<&TaskStatus>,
    status_option: Option<&str>,
    properties: &serde_json::Map<String, serde_json::Value>,
) -> Result<()> {
    if status.is_some() && status_option.is_some() {
        return bad("give either status or status_option, not both");
    }
    let Some(fields) = tasks.fields_of(container)? else {
        return Ok(());
    };
    if let Some(o) = status_option
        && !fields.statuses.is_empty()
        && !fields
            .statuses
            .iter()
            .any(|s| s.name.eq_ignore_ascii_case(o.trim()))
    {
        let names: Vec<&str> = fields.statuses.iter().map(|s| s.name.as_str()).collect();
        return bad(format!(
            "{o:?} is not a status of this database; statuses: {}",
            names.join(", ")
        ));
    }
    for name in properties.keys() {
        match fields.properties.iter().find(|p| &p.name == name) {
            None => return bad(format!("this database has no property {name:?}")),
            Some(p) if p.writable => {}
            Some(p) => {
                return bad(match &p.field {
                    Some(f) => format!("property {name:?} is the task's {f}: set {f} instead"),
                    None => format!("property {name:?} ({}) cannot be written", p.kind),
                });
            }
        }
    }
    Ok(())
}

/// Projects, their task databases (writable or not) and assignable people,
/// for the accounts the caller may read. Archived projects and their
/// databases are left out unless `include_archived`.
pub fn list_projects(api: &Api, p: &Principal, q: ProjectsQuery) -> Result<ProjectsResponse> {
    let accounts = readable(api, p)?;
    let can_read = |a: &str| accounts.iter().any(|x| x == a);
    let reg = api.registry();
    let archived = archived(api)?;
    let repos = api.handoffs.repos()?;
    let shown = |project: Option<&str>| {
        q.include_archived || project.is_none_or(|id| !archived.contains(id))
    };
    let prefixes = api.tasks.prefixes()?;
    let fields = api.tasks.fields()?;
    let info = |t: &Target, writable: bool| DatabaseInfo {
        db_ref: database_ref(&t.container),
        name: t.name.clone(),
        account: t.container.account.clone(),
        project: t.project_id.clone(),
        writable,
        project_field: writable && t.project_field,
        size_field: writable && t.size_field,
        subtask_field: writable && t.subtask_field,
        dependency_field: writable && t.dependency_field,
        people: if writable {
            t.people.clone()
        } else {
            Vec::new()
        },
        key_prefix: prefixes
            .iter()
            .find(|k| k.primary && k.container == t.container)
            .map(|k| k.prefix.clone()),
        statuses: fields
            .iter()
            .find(|(c, _)| *c == t.container)
            .map(|(_, f)| f.statuses.clone())
            .unwrap_or_default(),
        properties: Vec::new(),
    };
    let databases: Vec<DatabaseInfo> = reg
        .targets
        .iter()
        .map(|t| info(t, api.hub.is_writable(&t.container.account)))
        .chain(reg.read_only.iter().map(|t| info(t, false)))
        .filter(|d| can_read(&d.account) && shown(d.project.as_deref()))
        .collect();
    let projects = reg
        .projects
        .iter()
        .filter_map(|pr| {
            let refs: Vec<String> = pr
                .task_containers
                .iter()
                .map(database_ref)
                .chain(
                    reg.read_only
                        .iter()
                        .filter(|t| t.project_id.as_deref() == Some(pr.id.as_str()))
                        .map(|t| database_ref(&t.container)),
                )
                .filter(|r| databases.iter().any(|d| &d.db_ref == r))
                .collect();
            let account = pr.page.as_ref().map(|s| s.container.account.clone());
            let readable = match &account {
                Some(a) => can_read(a),
                None => !refs.is_empty(),
            };
            (readable && shown(Some(&pr.id))).then(|| ProjectInfo {
                id: pr.id.clone(),
                name: pr.name.clone(),
                account,
                databases: refs,
                people: pr.people.clone(),
                archived: archived.contains(&pr.id),
                repo: repos.get(&pr.id).cloned(),
            })
        })
        .collect();
    let people = reg
        .people
        .iter()
        .filter(|person| {
            person.identities.iter().any(|i| can_read(&i.account))
                || databases.iter().any(|d| d.people.contains(&person.id))
        })
        .map(|person| PersonOption {
            id: person.id.clone(),
            name: person.name.clone(),
        })
        .collect();
    Ok(ProjectsResponse {
        projects,
        databases,
        people,
        me: me(api, &reg),
    })
}

/// Who's who: everyone in an account the caller may read, by name.
pub fn list_people(api: &Api, p: &Principal) -> Result<PeopleResponse> {
    let accounts = readable(api, p)?;
    let reg = api.registry();
    let people = reg
        .people
        .iter()
        .filter_map(|person| {
            let mut seen: Vec<AccountId> = Vec::new();
            for i in &person.identities {
                if accounts.contains(&i.account) && !seen.contains(&i.account) {
                    seen.push(i.account.clone());
                }
            }
            (!seen.is_empty()).then(|| PersonInfo {
                id: person.id.clone(),
                name: person.name.clone(),
                accounts: seen,
            })
        })
        .collect();
    Ok(PeopleResponse {
        people,
        me: me(api, &reg),
    })
}

/// Archives or restores a project for every device and agent; Notion is
/// not changed. Needs `tasks:write` for every account the project lives in
/// (its page's and its databases'), and read access to see it at all.
pub fn update_project(
    api: &Api,
    p: &Principal,
    id: &str,
    req: UpdateProjectRequest,
) -> Result<ProjectInfo> {
    may_write_somewhere(p)?;
    let id = id.trim();
    let all = ProjectsQuery {
        include_archived: true,
    };
    let find = |list: ProjectsResponse| list.projects.into_iter().find(|x| x.id == id);
    let Some(info) = find(list_projects(api, p, all.clone())?) else {
        return Err(Error::NotFound(format!(
            "no project {id:?}; projects.list has the ids"
        )));
    };
    let reg = api.registry();
    let gone = || Error::NotFound(format!("no project {id:?}"));
    let project = reg.project(id).ok_or_else(gone)?;
    let accounts: BTreeSet<&str> = project
        .page
        .iter()
        .map(|s| s.container.account.as_str())
        .chain(project.task_containers.iter().map(|c| c.account.as_str()))
        .chain(
            reg.read_only
                .iter()
                .filter(|t| t.project_id.as_deref() == Some(id))
                .map(|t| t.container.account.as_str()),
        )
        .collect();
    for a in accounts {
        p.require(&Scope::TasksWrite(Some(a.to_owned())))?;
    }
    if req.archived.is_none() && req.repo.is_none() && req.base.is_none() {
        return bad("nothing to change: give `archived` or `repo`");
    }
    let mut changed = false;
    if let Some(archived) = req.archived
        && archived != info.archived
        && api.archive.set(id, archived, &p.name)?
    {
        tracing::info!(project = id, archived, by = %p.name, "project archive changed");
        changed = true;
    }
    if req.repo.is_some() || req.base.is_some() {
        let repo = req
            .repo
            .or_else(|| info.repo.as_ref().map(|r| r.repo.clone()))
            .map(|r| r.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let base = req
            .base
            .or_else(|| info.repo.as_ref().map(|r| r.base.clone()))
            .map(|b| b.trim().to_owned())
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| "main".into());
        if repo.chars().count() > MAX_LINK || base.chars().count() > MAX_KEY {
            return bad("repo or base is too long");
        }
        let set = (!repo.is_empty()).then_some(ProjectRepo { repo, base });
        if api.handoffs.set_repo(id, set.as_ref(), &p.name)? {
            tracing::info!(project = id, repo = ?set, by = %p.name, "project repository changed");
            changed = true;
        }
    }
    if changed {
        api.events.emit(HubEvent::ProjectChanged {
            project: id.to_owned(),
            account: reg.project_account(id),
        });
    }
    find(list_projects(api, p, all)?).ok_or_else(gone)
}

/// How to give the status every task needs (where its database has one);
/// the caller picks it, or asks the user.
const PICK_STATUS: &str = "give status (todo, in_progress, blocked, done or cancelled) or status_option (one of the database's statuses, from list_projects)";
const ASK_STATUS: &str = "If you are not sure which, ask the user";

fn too_long(s: &Option<String>, max: usize) -> bool {
    s.as_ref().is_some_and(|s| s.chars().count() > max)
}

/// Checks a task draft against the registry: a title, a known writable
/// target (when `require_target`), a known project, and assignees the
/// target accepts. Used by `create_task`, `create_suggestion` and accepting
/// a suggestion.
pub fn check_draft(
    api: &Api,
    reg: &Registry,
    mut draft: TaskDraft,
    require_target: bool,
) -> Result<TaskDraft> {
    draft.title = draft.title.trim().to_owned();
    if draft.title.is_empty() {
        return bad("the title is empty");
    }
    if draft.title.chars().count() > MAX_TITLE {
        return bad(format!("the title is over {MAX_TITLE} characters"));
    }
    if too_long(&draft.body, MAX_BODY) {
        return bad(format!("the body is over {MAX_BODY} characters"));
    }
    if too_long(&draft.source_link, MAX_LINK) {
        return bad(format!("the source link is over {MAX_LINK} characters"));
    }
    let target = match &draft.target {
        None if require_target => return bad("choose a task database"),
        None => None,
        Some(c) => match reg.target(c) {
            Some(t) if api.hub.is_writable(&c.account) => Some(t),
            _ if !api.hub.is_writable(&c.account) && is_account(api, &c.account) => {
                return Err(Error::Conflict(format!(
                    "account {:?} is read-only: the hub never writes to it",
                    c.account
                )));
            }
            _ => {
                return bad(format!(
                    "{}:{}/{} is not a writable, mapped task database",
                    c.connector, c.account, c.container_id
                ));
            }
        },
    };
    if let Some(p) = &draft.project
        && reg.project(p).is_none()
    {
        return bad(format!("unknown project {p:?}"));
    }
    if let Some(p) = draft.assignees.iter().find(|p| reg.person(p).is_none()) {
        return bad(format!("unknown person {p:?}"));
    }
    if draft.status.is_some() && draft.status_option.is_some() {
        return bad("give either status or status_option, not both");
    }
    if let Some(target) = target
        && target.status_field
        && draft.status.is_none()
        && draft.status_option.is_none()
    {
        return bad(format!(
            "a task needs a status: {PICK_STATUS}. {ASK_STATUS}"
        ));
    }
    if let Some(target) = target
        && let Some(p) = draft.assignees.iter().find(|p| !target.people.contains(p))
    {
        let name = reg.person(p).map_or(p.as_str(), |p| p.name.as_str());
        return bad(format!(
            "{name} cannot be assigned tasks in {}",
            target.name
        ));
    }
    Ok(draft)
}

/// The database a new task goes to: `database`, or the default database of
/// `project`.
fn target_of(
    reg: &Registry,
    database: Option<&str>,
    project: Option<&str>,
) -> Result<Option<ContainerRef>> {
    if let Some(db) = database.map(str::trim).filter(|d| !d.is_empty()) {
        return match parse_database_ref(db) {
            Some(c) => Ok(Some(c)),
            None => bad(format!(
                "{db:?} is not a database ref (connector:account:database, from list_projects)"
            )),
        };
    }
    let Some(id) = project else { return Ok(None) };
    let Some(p) = reg.project(id) else {
        return bad(format!("unknown project {id:?}"));
    };
    if let Some(c) = p.task_containers.first() {
        return Ok(Some(c.clone()));
    }
    if reg
        .read_only
        .iter()
        .any(|t| t.project_id.as_deref() == Some(id))
    {
        return Err(Error::Conflict(format!(
            "project {id:?} only has task databases in a read-only account"
        )));
    }
    bad(format!("project {id:?} has no task database"))
}

/// The outbox idempotency key for a caller's write: theirs or a new one,
/// namespaced by the principal so clients never collide.
fn write_key(p: &Principal, key: Option<&str>) -> Result<String> {
    match key.map(str::trim) {
        None | Some("") => Ok(format!("agent:{}:{}", p.name, Uuid::new_v4())),
        Some(k) if k.chars().count() > MAX_KEY => {
            bad(format!("the idempotency key is over {MAX_KEY} characters"))
        }
        Some(k) => Ok(format!("agent:{}:{k}", p.name)),
    }
}

/// Queues a write as `p`, sends it, and waits up to `send_timeout` for the
/// outcome (as accepting a suggestion does).
async fn write(
    api: &Api,
    p: &Principal,
    account: &str,
    action: &str,
    w: &Write,
    key: &str,
) -> Result<WriteResult> {
    let hub = api.hub.clone();
    let (account_, action_, w_, key_, actor) = (
        account.to_owned(),
        action.to_owned(),
        w.clone(),
        key.to_owned(),
        p.name.clone(),
    );
    let outbox_id =
        db::blocking(move || queue(&hub, &account_, &action_, &w_, &key_, &actor)).await?;
    let (sent, task) = api.send_now(account, outbox_id).await?;
    let task = match (sent.status, task) {
        (_, Some(t)) => Some(item(api, &t)),
        (WriteStatus::Sent, None) => written(api, outbox_id, w).await?,
        _ => None,
    };
    let task = match task {
        Some(t) => Some(with_key(api, t).await?),
        None => None,
    };
    Ok(WriteResult {
        status: sent.status,
        task,
        outbox_id,
        error: sent.error,
    })
}

/// Queues `w` for `account` as `actor`; returns the outbox entry. A reused
/// key must name the same kind of write.
fn queue(
    hub: &crate::notion::Hub,
    account: &str,
    action: &str,
    w: &Write,
    key: &str,
    actor: &str,
) -> Result<i64> {
    let queued = hub.queue(account, action, w, key, actor).map_err(|e| {
        if hub.is_writable(account) {
            Error::Internal(e)
        } else {
            Error::Conflict(e.to_string())
        }
    })?;
    if let Enqueued::Existing(id) = queued {
        let same = hub
            .outbox()
            .get(id)
            .map_err(anyhow::Error::from)?
            .is_some_and(|e| e.connector == format!("notion:{account}") && e.action == action);
        if !same {
            return Err(Error::Conflict(
                "this idempotency key was already used for another write".into(),
            ));
        }
    }
    Ok(queued.id())
}

/// The task an earlier send of `outbox_id` wrote, from the audit log and
/// the cache.
async fn written(api: &Api, outbox_id: i64, w: &Write) -> Result<Option<TaskItem>> {
    let container = match w {
        Write::Create { draft } => draft.target.clone(),
        Write::Update { task, .. } => Some(task.container.clone()),
        // Gone: nothing to read back.
        Write::Delete { .. } => None,
    };
    let Some(container) = container else {
        return Ok(None);
    };
    let (inbox, tasks) = (api.inbox.clone(), api.tasks.clone());
    let task = db::blocking(move || -> anyhow::Result<Option<Task>> {
        let Some((Some(external_id), _)) = inbox.sent(outbox_id)? else {
            return Ok(None);
        };
        tasks.get(&SourceRef {
            container,
            external_id,
        })
    })
    .await?;
    Ok(task.map(|t| item(api, &t)))
}

pub async fn create_task(api: &Api, p: &Principal, req: CreateTaskRequest) -> Result<WriteResult> {
    may_write_somewhere(p)?;
    let reg = api.registry();
    let parent = match req.parent.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(r) => {
            let (tasks, accounts, r_) = (api.tasks.clone(), reachable(api, p), r.to_owned());
            let task = db::blocking(move || -> Result<Task> {
                let s = resolve(&tasks, &accounts, &r_)?;
                tasks
                    .get(&s)?
                    .ok_or_else(|| Error::NotFound(format!("no task {r_}")))
            })
            .await?;
            Some(task)
        }
    };
    // A subtask goes in its parent's database.
    let target = match &parent {
        Some(parent) => match target_of(&reg, req.database.as_deref(), None)? {
            Some(c) if c != parent.source.container => {
                return bad(
                    "a subtask goes in its parent's database: leave database out, or give the parent's",
                );
            }
            _ => parent.source.container.clone(),
        },
        None => match target_of(&reg, req.database.as_deref(), req.project.as_deref())? {
            Some(c) => c,
            None => return bad("give a database (a ref from list_projects) or a project id"),
        },
    };
    if req.size.is_some() || parent.is_some() {
        check_links(&reg, &target, req.size.is_some(), parent.is_some())?;
    }
    let blocked_by = if req.blocked_by.is_empty() {
        Vec::new()
    } else {
        check_dependencies(&reg, &target)?;
        let (tasks, accounts, c) = (api.tasks.clone(), reachable(api, p), target.clone());
        let list = req.blocked_by;
        db::blocking(move || blockers(&tasks, &accounts, &c, None, &list)).await?
    };
    let blocking = if req.blocking.is_empty() {
        Vec::new()
    } else {
        check_dependencies(&reg, &target)?;
        let (tasks, accounts, c) = (api.tasks.clone(), reachable(api, p), target.clone());
        let (list, before) = (req.blocking, blocked_by.clone());
        db::blocking(move || waiting_for_new(&tasks, &accounts, &c, &before, &list)).await?
    };
    let account = target.account.clone();
    p.require(&Scope::TasksWrite(Some(account.clone())))?;
    let status_option = req
        .status_option
        .map(|o| o.trim().to_owned())
        .filter(|o| !o.is_empty());
    let (tasks, c) = (api.tasks.clone(), target.clone());
    let (s, o, props) = (
        req.status.clone(),
        status_option.clone(),
        req.properties.clone(),
    );
    db::blocking(move || check_fields(&tasks, &c, s.as_ref(), o.as_deref(), &props)).await?;
    let draft = TaskDraft {
        title: req.title,
        target: Some(target),
        status: req.status,
        status_option,
        priority: req.priority,
        due: req.due,
        project: req
            .project
            .filter(|p| !p.trim().is_empty())
            .or_else(|| parent.as_ref().and_then(|p| p.project.clone())),
        assignees: req.assignees,
        size: req.size,
        parent: parent.map(|p| p.source.external_id),
        blocked_by,
        blocking,
        body: req.body,
        source_link: req.source_link,
        properties: req.properties,
    };
    let draft = check_draft(api, &reg, draft, true)?;
    let key = write_key(p, req.idempotency_key.as_deref())?;
    write(
        api,
        p,
        &account,
        "task.create",
        &Write::Create { draft },
        &key,
    )
    .await
}

pub async fn update_task(
    api: &Api,
    p: &Principal,
    r: &str,
    req: UpdateTaskRequest,
) -> Result<WriteResult> {
    may_write_somewhere(p)?;
    let expect = match req.expect_title.as_deref().map(collapse) {
        Some(e) if e.is_empty() => return bad("expect_title is empty"),
        other => other,
    };
    let (tasks, accounts, r_) = (api.tasks.clone(), reachable(api, p), r.to_owned());
    let source = db::blocking(move || resolve(&tasks, &accounts, &r_)).await?;
    let account = source.container.account.clone();
    p.require(&Scope::TasksWrite(Some(account.clone())))?;
    if !api.hub.is_writable(&account) {
        return Err(Error::Conflict(format!(
            "account {account:?} is read-only: the hub never writes to it"
        )));
    }
    if req.due.is_some() && req.clear_due {
        return bad("give either due or clear_due, not both");
    }
    let title = req.title.map(|t| t.trim().to_owned());
    if let Some(t) = &title {
        if t.is_empty() {
            return bad("the title is empty");
        }
        if t.chars().count() > MAX_TITLE {
            return bad(format!("the title is over {MAX_TITLE} characters"));
        }
    }
    if let Some(people) = &req.assignees {
        let reg = api.registry();
        if let Some(p) = people.iter().find(|p| reg.person(p).is_none()) {
            return bad(format!("unknown person {p:?}"));
        }
    }
    let project = req
        .project
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty());
    if let Some(id) = &project {
        check_move(&api.registry(), &source.container, id)?;
    }
    let links = req.parent.is_some() || req.subtasks.is_some();
    if req.size.is_some() || links {
        check_links(
            &api.registry(),
            &source.container,
            req.size.is_some(),
            links,
        )?;
    }
    if req.blocked_by.is_some() {
        check_dependencies(&api.registry(), &source.container)?;
    }
    let blocked_by = match req.blocked_by {
        Some(list) => {
            let (tasks, accounts, me) = (api.tasks.clone(), reachable(api, p), source.clone());
            Some(
                db::blocking(move || blockers(&tasks, &accounts, &me.container, Some(&me), &list))
                    .await?,
            )
        }
        None => None,
    };
    let (tasks, accounts, me) = (api.tasks.clone(), reachable(api, p), source.clone());
    let (parent, subtasks) = (req.parent, req.subtasks);
    let (parent, subtasks) = db::blocking(move || -> Result<_> {
        let parent = match parent {
            Some(Some(r)) => {
                let p = in_database(&tasks, &accounts, &me.container, &r)?;
                if lineage(&tasks, &p)?.contains(&me.external_id) {
                    return bad(format!(
                        "{} is this task or one of its subtasks: a task cannot be its own subtask",
                        r.trim()
                    ));
                }
                Some(Some(p.external_id))
            }
            Some(None) => Some(None),
            None => None,
        };
        let subtasks = match subtasks {
            Some(list) if list.len() > MAX_SUBTASKS => {
                return bad(format!("at most {MAX_SUBTASKS} subtasks"));
            }
            Some(list) => {
                let above = lineage(&tasks, &me)?;
                let mut out: Vec<String> = Vec::new();
                for r in &list {
                    let s = in_database(&tasks, &accounts, &me.container, r)?;
                    if above.contains(&s.external_id) {
                        return bad(format!(
                            "{} is this task or above it: a task cannot be its own subtask",
                            r.trim()
                        ));
                    }
                    if !out.contains(&s.external_id) {
                        out.push(s.external_id);
                    }
                }
                Some(out)
            }
            None => None,
        };
        Ok((parent, subtasks))
    })
    .await?;
    let status_option = req
        .status_option
        .map(|o| o.trim().to_owned())
        .filter(|o| !o.is_empty());
    let body = body_edit(req.body, req.body_version, req.append_body, None)?;
    if title.is_none()
        && req.status.is_none()
        && status_option.is_none()
        && req.priority.is_none()
        && req.due.is_none()
        && !req.clear_due
        && req.assignees.is_none()
        && project.is_none()
        && req.size.is_none()
        && parent.is_none()
        && subtasks.is_none()
        && blocked_by.is_none()
        && req.properties.is_empty()
        && body.is_none()
    {
        return bad(
            "nothing to change: give title, status, status_option, priority, due, clear_due, assignees, project, size, parent, subtasks, blocked_by, properties, body or append_body",
        );
    }
    let (tasks, c) = (api.tasks.clone(), source.container.clone());
    let (s, o, props) = (
        req.status.clone(),
        status_option.clone(),
        req.properties.clone(),
    );
    db::blocking(move || check_fields(&tasks, &c, s.as_ref(), o.as_deref(), &props)).await?;
    let (tasks, cached) = (api.tasks.clone(), source.clone());
    let Some(current) = db::blocking(move || tasks.get(&cached)).await? else {
        return Err(Error::NotFound(format!("no task {r}")));
    };
    // A task without a status (made in Notion) gets one with its next change.
    if current.status.is_none()
        && current.status_option.is_none()
        && req.status.is_none()
        && status_option.is_none()
        && api
            .registry()
            .target(&source.container)
            .is_some_and(|t| t.status_field)
    {
        return bad(format!(
            "{} has no status: {PICK_STATUS} with this change. {ASK_STATUS}",
            r.trim()
        ));
    }
    if let Some(e) = expect
        && !collapse(&current.title).contains(&e)
    {
        return Err(Error::Conflict(format!(
            "{} is {:?}, which does not contain {e:?}: nothing was changed",
            r.trim(),
            current.title
        )));
    }
    let key = write_key(p, req.idempotency_key.as_deref())?;
    let w = Write::Update {
        task: source,
        title,
        status: req.status,
        priority: req.priority,
        due: req.due,
        clear_due: req.clear_due,
        assignees: req.assignees,
        status_option,
        properties: req.properties,
        body,
        project,
        size: req.size,
        parent,
        subtasks,
        blocked_by,
    };
    write(api, p, &account, "task.update", &w, &key).await
}

/// The most subtasks one write sets (Notion's limit for a relation).
const MAX_SUBTASKS: usize = 100;

/// Whether tasks in `container` can take a size, and a parent and
/// subtasks, as asked.
fn check_links(reg: &Registry, container: &ContainerRef, size: bool, links: bool) -> Result<()> {
    let Some(target) = reg.target(container) else {
        return bad("the task's database is not a writable, mapped task database");
    };
    if size && !target.size_field {
        return Err(Error::Conflict(format!(
            "{} has no size: its mapping does not map one",
            target.name
        )));
    }
    if links && !target.subtask_field {
        return Err(Error::Conflict(format!(
            "tasks in {} cannot have subtasks: its mapping does not map parent and subtasks",
            target.name
        )));
    }
    Ok(())
}

/// Whether tasks in `container` can be blocked by others (ADR 0028).
fn check_dependencies(reg: &Registry, container: &ContainerRef) -> Result<()> {
    let Some(target) = reg.target(container) else {
        return bad("the task's database is not a writable, mapped task database");
    };
    if !target.dependency_field {
        return Err(Error::Conflict(format!(
            "tasks in {} cannot be blocked by others: its mapping does not map blocked_by and blocking",
            target.name
        )));
    }
    Ok(())
}

/// The page ids of the tasks `list` names as blockers of `me` (None for a
/// task not created yet), in order and once each. They have to be in
/// `container`, and none may be `me` or wait for it.
fn blockers(
    tasks: &Cache,
    accounts: &[String],
    container: &ContainerRef,
    me: Option<&SourceRef>,
    list: &[String],
) -> Result<Vec<String>> {
    if list.len() > MAX_SUBTASKS {
        return bad(format!("at most {MAX_SUBTASKS} tasks it is blocked by"));
    }
    let mut out: Vec<String> = Vec::new();
    for r in list {
        let s = resolve(tasks, accounts, r)?;
        if s.container != *container {
            return bad(format!(
                "{} is in another database: a task can only be blocked by tasks in its own database",
                r.trim()
            ));
        }
        if let Some(me) = me
            && dependencies::would_loop(tasks, me, &s)?
        {
            return bad(format!(
                "{} is this task or waits for it: blockers cannot loop",
                r.trim()
            ));
        }
        if !out.contains(&s.external_id) {
            out.push(s.external_id);
        }
    }
    Ok(out)
}

/// The page ids of the tasks `list` names as waiting for a task not
/// created yet, which will be blocked by `before` (page ids), in order and
/// once each. They have to be in `container`; none may be one of `before`
/// or a task one of those waits for, which would close a loop.
fn waiting_for_new(
    tasks: &Cache,
    accounts: &[String],
    container: &ContainerRef,
    before: &[String],
    list: &[String],
) -> Result<Vec<String>> {
    if list.len() > MAX_SUBTASKS {
        return bad(format!("at most {MAX_SUBTASKS} tasks it blocks"));
    }
    let mut out: Vec<String> = Vec::new();
    for r in list {
        let s = resolve(tasks, accounts, r)?;
        if s.container != *container {
            return bad(format!(
                "{} is in another database: a task can only block tasks in its own database",
                r.trim()
            ));
        }
        for b in before {
            let b = SourceRef {
                container: container.clone(),
                external_id: b.clone(),
            };
            if dependencies::would_loop(tasks, &s, &b)? {
                return bad(format!(
                    "{} is a task it is blocked by, or one of those waits for it: blockers cannot loop",
                    r.trim()
                ));
            }
        }
        if !out.contains(&s.external_id) {
            out.push(s.external_id);
        }
    }
    Ok(out)
}

/// The task `r` names, which has to be in `container`: subtasks stay in
/// their parent's database.
fn in_database(
    tasks: &Cache,
    accounts: &[String],
    container: &ContainerRef,
    r: &str,
) -> Result<SourceRef> {
    let s = resolve(tasks, accounts, r)?;
    if s.container != *container {
        return bad(format!(
            "{} is in another database: a subtask stays in its parent's database",
            r.trim()
        ));
    }
    Ok(s)
}

/// The page ids of `s` and of every task above it.
fn lineage(tasks: &Cache, s: &SourceRef) -> Result<Vec<String>> {
    let mut out = vec![s.external_id.clone()];
    let mut at = s.clone();
    for _ in 0..crate::tasks::MAX_DEPTH {
        let Some(p) = tasks.get(&at)?.and_then(|t| t.parent) else {
            break;
        };
        if out.contains(&p) {
            break;
        }
        out.push(p.clone());
        at.external_id = p;
    }
    Ok(out)
}

/// Whether a task in `container` can move to project `id`: the database
/// writes a project property, and the project could be named there (its
/// page is in the same account, or it lists the database).
fn check_move(reg: &Registry, container: &ContainerRef, id: &str) -> Result<()> {
    let Some(project) = reg.project(id) else {
        return bad(format!("unknown project {id:?}"));
    };
    let Some(target) = reg.target(container) else {
        return bad("the task's database is not a writable, mapped task database");
    };
    if !target.project_field {
        return Err(Error::Conflict(format!(
            "tasks in {} cannot change project: the database has no project property, so its tasks belong to its project",
            target.name
        )));
    }
    let here = project
        .page
        .as_ref()
        .is_some_and(|p| p.container.account == container.account)
        || project.task_containers.contains(container);
    if !here {
        return Err(Error::Conflict(format!(
            "{} is not in the same workspace as {}: a task cannot move between Notion workspaces",
            project.name, target.name
        )));
    }
    Ok(())
}

/// Moves a task to the trash of its source (Notion keeps it there, to
/// restore), through the outbox.
pub async fn delete_task(
    api: &Api,
    p: &Principal,
    r: &str,
    q: DeleteTaskQuery,
) -> Result<WriteResult> {
    may_write_somewhere(p)?;
    let expect = match q.expect_title.as_deref().map(collapse) {
        Some(e) if e.is_empty() => return bad("expect_title is empty"),
        other => other,
    };
    let (tasks, accounts, r_) = (api.tasks.clone(), reachable(api, p), r.to_owned());
    let source = db::blocking(move || resolve(&tasks, &accounts, &r_)).await?;
    let account = source.container.account.clone();
    p.require(&Scope::TasksWrite(Some(account.clone())))?;
    if !api.hub.is_writable(&account) {
        return Err(Error::Conflict(format!(
            "account {account:?} is read-only: the hub never writes to it"
        )));
    }
    let (tasks, cached) = (api.tasks.clone(), source.clone());
    let Some(current) = db::blocking(move || tasks.get(&cached)).await? else {
        return Err(Error::NotFound(format!("no task {r}")));
    };
    if let Some(e) = expect
        && !collapse(&current.title).contains(&e)
    {
        return Err(Error::Conflict(format!(
            "{} is {:?}, which does not contain {e:?}: nothing was deleted",
            r.trim(),
            current.title
        )));
    }
    let key = write_key(p, q.idempotency_key.as_deref())?;
    write(
        api,
        p,
        &account,
        "task.delete",
        &Write::Delete { task: source },
        &key,
    )
    .await
}

/// `s` in lowercase with runs of whitespace collapsed to one space, for
/// comparing titles.
fn collapse(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// A pending suggestion from an agent, for the user to accept or dismiss:
/// an inbox item that creates a task (the `suggestions.create` alias of
/// `inbox.add`).
pub fn create_suggestion(
    api: &Api,
    p: &Principal,
    req: CreateSuggestionRequest,
) -> Result<Suggestion> {
    p.require(&Scope::SuggestionsWrite)?;
    let reg = api.registry();
    let project = req.project.filter(|p| !p.trim().is_empty());
    // A project without a writable database leaves the choice to the user.
    let target = match target_of(&reg, req.database.as_deref(), project.as_deref()) {
        Err(Error::Conflict(_)) if req.database.is_none() => None,
        other => other?,
    };
    let draft = TaskDraft {
        title: req.title,
        target,
        status: req.status,
        status_option: req
            .status_option
            .map(|o| o.trim().to_owned())
            .filter(|o| !o.is_empty()),
        priority: req.priority,
        due: req.due,
        project,
        assignees: req.assignees,
        body: req.body,
        source_link: req.source_link,
        ..TaskDraft::default()
    };
    let item = inbox::add(
        api,
        p,
        AddInboxItemRequest {
            action: Some(Action::CreateTask(draft)),
            idempotency_key: req.idempotency_key,
            ..AddInboxItemRequest::default()
        },
    )?;
    inbox::to_suggestion(&item)
        .ok_or_else(|| Error::Internal(anyhow::anyhow!("item {} creates no task", item.id)))
}

/// Searches the knowledge base, limited to documents of accounts the caller
/// may read. Pages of archived projects are left out unless
/// `include_archived` or `project` names one.
pub async fn search(
    api: &Api,
    p: &Principal,
    query: &str,
    project: Option<String>,
    include_archived: bool,
    limit: Option<usize>,
) -> Result<SearchResponse> {
    p.require(&Scope::Search)?;
    let query = query.trim();
    if query.is_empty() {
        return bad("the query is empty");
    }
    if query.chars().count() > MAX_QUERY {
        return bad(format!("the query is over {MAX_QUERY} characters"));
    }
    let Some(kb) = &api.knowledge else {
        return Err(Error::Unavailable(
            "the knowledge base is not available".into(),
        ));
    };
    let project = project.filter(|p| !p.trim().is_empty());
    let exclude_projects = if include_archived || project.is_some() {
        Vec::new()
    } else {
        let archive = api.archive.clone();
        db::blocking(move || archive.ids())
            .await?
            .into_iter()
            .collect()
    };
    let filter = SearchFilter {
        project,
        exclude_projects,
        accounts: Some(p.readable_accounts(api.hub.accounts().iter().map(|a| a.id.as_str()))),
        sources: Vec::new(),
    };
    let limit = limit.unwrap_or(DEFAULT_HITS).clamp(1, MAX_HITS);
    let hits = kb.search(query, limit, filter).await?;
    Ok(SearchResponse {
        hits: hits
            .into_iter()
            .map(|h| SearchHit {
                title: h.title,
                url: h.url,
                project: h.project,
                account: h.account,
                heading: h.heading,
                snippet: h.snippet,
                text: h.text,
            })
            .collect(),
    })
}

/// The cache's sync state for the databases of readable accounts.
pub fn sync_status(api: &Api, p: &Principal) -> Result<Vec<SyncStatus>> {
    let accounts = readable(api, p)?;
    Ok(api
        .tasks
        .sync_status()?
        .into_iter()
        .filter(|s| accounts.contains(&s.container.account))
        .collect())
}

/// Classifies one email on the Mac's models, storing nothing (ADR 0033).
pub async fn classify_email(
    api: &Api,
    p: &Principal,
    email: atrium_ai::email::Email,
) -> Result<atrium_ai::email::Decision> {
    p.require(&Scope::InboxAdd)?;
    if email.subject.trim().is_empty() && email.body.trim().is_empty() {
        return Err(Error::BadInput(
            "give the email's `subject` or `body`".into(),
        ));
    }
    let classifier = api.classifier.clone().ok_or_else(|| {
        Error::Unavailable("the hub has no ai section: nothing to classify with".into())
    })?;
    classifier
        .classify(api, &email, Some(p))
        .await
        .map_err(|e| match e {
            atrium_core::Error::Unavailable(m) => {
                Error::Unavailable(format!("the Mac's models: {m}"))
            }
            other => Error::Internal(anyhow::anyhow!(other.to_string())),
        })
}

/// How many local-only jobs wait for the Mac. Counts only, so anyone who
/// may read the Inbox may see them.
pub fn local_jobs_status(api: &Api, p: &Principal) -> Result<LocalJobsStatus> {
    p.require(&Scope::InboxRead)?;
    Ok(api.local_jobs.status()?)
}

#[cfg(test)]
mod tests;
