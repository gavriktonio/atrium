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

use std::fmt;

use atrium_core::api::{
    CreateSuggestionRequest, CreateTaskRequest, DatabaseInfo, HubEvent, PersonLoad, PersonOption,
    ProjectInfo, ProjectsResponse, ReviewCounts, ReviewedTask, SearchHit, SearchResponse, TaskItem,
    TaskList, TaskListQuery, TaskReview, TaskReviewQuery, TaskWarning, TodayResponse,
    UpdateTaskRequest, WriteResult, WriteStatus, database_ref, parse_database_ref, parse_task_ref,
};
use atrium_core::model::{
    ContainerRef, PersonId, Priority, SourceRef, Task, TaskDraft, TaskStatus,
};
use atrium_core::suggestion::{Action, Origin, Suggestion, SuggestionStatus};
use atrium_store::outbox::Enqueued;
use chrono::Utc;
use uuid::Uuid;

use crate::api::Api;
use crate::db;
use crate::knowledge::SearchFilter;
use crate::notion::Write;
use crate::registry::{Registry, Target};
use crate::suggestions::GuessMeta;
use crate::tasks::{SyncStatus, TaskFilter};
use crate::tokens::{Forbidden, Principal, Scope};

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
const MAX_LINK: usize = 2_000;
const MAX_KEY: usize = 200;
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

fn me(api: &Api, reg: &Registry) -> Option<PersonId> {
    api.me.as_deref().and_then(|m| reg.resolve_me(m))
}

/// Whether the caller may read every configured account (`*`, or an
/// account-wide `tasks:read`).
fn reads_every_account(api: &Api, p: &Principal) -> bool {
    api.hub
        .accounts()
        .iter()
        .all(|a| p.allows(&Scope::TasksRead(Some(a.id.clone()))))
}

/// The account a suggestion belongs to: its draft's database's, or else
/// its project's (through the registry). None when neither resolves.
pub fn suggestion_account(reg: &Registry, s: &Suggestion) -> Option<String> {
    let Action::CreateTask(d) = &s.action;
    d.target
        .as_ref()
        .map(|t| t.account.clone())
        .or_else(|| d.project.as_deref().and_then(|p| reg.project_account(p)))
}

/// Whether the caller may see a suggestion of `account` (from
/// [`suggestion_account`]) and its events. Reviewing needs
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
        | HubEvent::SuggestionUpdated { account, .. } => {
            may_see_suggestion(api, p, account.as_deref())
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
        api.tasks.today(me.as_deref(), date, &accounts)?
    };
    Ok(TodayResponse {
        date,
        timezone: api.timezone.name().to_owned(),
        note: me.is_none().then(|| {
            "hub.me is not set or not in the people directory, so these are everyone's tasks"
                .to_owned()
        }),
        me,
        tasks: tasks.iter().map(|t| item(api, t)).collect(),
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
    let filter = TaskFilter {
        accounts,
        project: q.project.filter(|p| !p.trim().is_empty()),
        assignee,
        due_on_or_before: q.due_on_or_before,
        due_on_or_after: q.due_on_or_after,
        include_done: q.include_done,
        text: q.text,
        limit: Some(limit + 1),
        ..TaskFilter::default()
    };
    let mut tasks = api.tasks.query(&filter)?;
    let truncated = tasks.len() > limit;
    tasks.truncate(limit);
    Ok(TaskList {
        tasks: tasks.iter().map(|t| item(api, t)).collect(),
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
    let age = |t: &Task| {
        (date - t.updated_at.with_timezone(&api.timezone).date_naive())
            .num_days()
            .max(0)
    };

    let mut counts = ReviewCounts::default();
    let mut people: Vec<PersonLoad> = Vec::new();
    let mut flagged = Vec::new();
    let mut done = Vec::new();
    for t in &tasks {
        if matches!(t.status, Some(TaskStatus::Done | TaskStatus::Cancelled)) {
            if age(t) <= i64::from(done_days) {
                done.push(t);
            }
            continue;
        }
        counts.open += 1;
        match t.status {
            Some(TaskStatus::Todo) => counts.todo += 1,
            Some(TaskStatus::InProgress) => counts.in_progress += 1,
            Some(TaskStatus::Blocked) => counts.blocked += 1,
            _ => counts.no_status += 1,
        }
        if t.due.is_none() {
            counts.no_due += 1;
        }
        for a in &t.assignees {
            let load = match people.iter_mut().find(|l| &l.person == a) {
                Some(l) => l,
                None => {
                    people.push(PersonLoad {
                        person: a.clone(),
                        open: 0,
                        in_progress: 0,
                    });
                    people.last_mut().expect("just pushed")
                }
            };
            load.open += 1;
            load.in_progress += usize::from(t.status == Some(TaskStatus::InProgress));
        }
        let idle = age(t) >= i64::from(idle_days);
        let mut warnings = Vec::new();
        if t.due.is_some_and(|d| d < date) {
            warnings.push(TaskWarning::Overdue);
        }
        if age(t) >= i64::from(stale_days) {
            warnings.push(TaskWarning::Stale);
        }
        if t.assignees.is_empty() && !no_assignee_field.contains(&t.source.container) {
            warnings.push(TaskWarning::Unassigned);
            counts.unassigned += 1;
        }
        if idle && matches!(t.priority, Some(Priority::Urgent | Priority::High)) {
            warnings.push(TaskWarning::IdlePriority);
        }
        if idle && t.status == Some(TaskStatus::InProgress) {
            warnings.push(TaskWarning::IdleInProgress);
        }
        if t.status == Some(TaskStatus::Blocked) {
            warnings.push(TaskWarning::Blocked);
        }
        if !warnings.is_empty() {
            flagged.push(ReviewedTask {
                task: item(api, t),
                warnings,
            });
        }
    }
    people.sort_by(|a, b| b.open.cmp(&a.open).then_with(|| a.person.cmp(&b.person)));
    done.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
    let recently_done_truncated = done.len() > DEFAULT_LIMIT;
    done.truncate(DEFAULT_LIMIT);
    Ok(TaskReview {
        project,
        date,
        stale_days,
        idle_days,
        done_days,
        counts,
        people,
        flagged,
        recently_done: done.into_iter().map(|t| item(api, t)).collect(),
        recently_done_truncated,
    })
}

fn source_of(r: &str) -> Result<SourceRef> {
    parse_task_ref(r).ok_or_else(|| {
        Error::BadInput(format!(
            "{r:?} is not a task ref (connector:account:database:id, as returned by today and list_tasks)"
        ))
    })
}

pub fn get_task(api: &Api, p: &Principal, r: &str) -> Result<TaskItem> {
    let source = source_of(r)?;
    p.require(&Scope::TasksRead(Some(source.container.account.clone())))?;
    match api.tasks.get(&source)? {
        Some(t) => Ok(item(api, &t)),
        None => Err(Error::NotFound(format!("no task {r}"))),
    }
}

/// Projects, their task databases (writable or not) and assignable people,
/// for the accounts the caller may read.
pub fn list_projects(api: &Api, p: &Principal) -> Result<ProjectsResponse> {
    let accounts = readable(api, p)?;
    let can_read = |a: &str| accounts.iter().any(|x| x == a);
    let reg = api.registry();
    let info = |t: &Target, writable: bool| DatabaseInfo {
        db_ref: database_ref(&t.container),
        name: t.name.clone(),
        account: t.container.account.clone(),
        project: t.project_id.clone(),
        writable,
        people: if writable {
            t.people.clone()
        } else {
            Vec::new()
        },
    };
    let databases: Vec<DatabaseInfo> = reg
        .targets
        .iter()
        .map(|t| info(t, api.hub.is_writable(&t.container.account)))
        .chain(reg.read_only.iter().map(|t| info(t, false)))
        .filter(|d| can_read(&d.account))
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
            let shown = match &account {
                Some(a) => can_read(a),
                None => !refs.is_empty(),
            };
            shown.then(|| ProjectInfo {
                id: pr.id.clone(),
                name: pr.name.clone(),
                account,
                databases: refs,
                people: pr.people.clone(),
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
    };
    let Some(container) = container else {
        return Ok(None);
    };
    let (suggestions, tasks) = (api.suggestions.clone(), api.tasks.clone());
    let task = db::blocking(move || -> anyhow::Result<Option<Task>> {
        let Some((Some(external_id), _)) = suggestions.sent(outbox_id)? else {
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
    let Some(target) = target_of(&reg, req.database.as_deref(), req.project.as_deref())? else {
        return bad("give a database (a ref from list_projects) or a project id");
    };
    let account = target.account.clone();
    p.require(&Scope::TasksWrite(Some(account.clone())))?;
    let draft = TaskDraft {
        title: req.title,
        target: Some(target),
        status: req.status,
        priority: req.priority,
        due: req.due,
        project: req.project.filter(|p| !p.trim().is_empty()),
        assignees: req.assignees,
        body: req.body,
        source_link: req.source_link,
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
    let source = source_of(r)?;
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
    if title.is_none()
        && req.status.is_none()
        && req.priority.is_none()
        && req.due.is_none()
        && !req.clear_due
        && req.assignees.is_none()
    {
        return bad("nothing to change: give title, status, priority, due, clear_due or assignees");
    }
    let (tasks, cached) = (api.tasks.clone(), source.clone());
    if db::blocking(move || tasks.get(&cached)).await?.is_none() {
        return Err(Error::NotFound(format!("no task {r}")));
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
    };
    write(api, p, &account, "task.update", &w, &key).await
}

/// A pending suggestion from an agent, for the user to accept or dismiss.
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
        status: None,
        priority: req.priority,
        due: req.due,
        project,
        assignees: req.assignees,
        body: req.body,
        source_link: req.source_link,
    };
    let draft = check_draft(api, &reg, draft, false)?;
    let key = match req.idempotency_key.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(k) if k.chars().count() > MAX_KEY => {
            return bad(format!("the idempotency key is over {MAX_KEY} characters"));
        }
        Some(k) => Some(format!("agent:{}:{k}", p.name)),
    };
    let suggestion = Suggestion {
        id: Uuid::new_v4(),
        action: Action::CreateTask(draft),
        origin: Origin::Agent {
            client: p.name.clone(),
        },
        guesses: Vec::new(),
        status: SuggestionStatus::Pending,
        created_at: Utc::now(),
    };
    let row = api
        .suggestions
        .insert_keyed(&suggestion, key.as_deref(), &GuessMeta::default())?;
    if row.suggestion.id == suggestion.id {
        api.events.emit(HubEvent::SuggestionCreated {
            id: suggestion.id,
            account: suggestion_account(&reg, &suggestion),
        });
    }
    Ok(row.suggestion)
}

/// Searches the knowledge base, limited to documents of accounts the caller
/// may read.
pub async fn search(
    api: &Api,
    p: &Principal,
    query: &str,
    project: Option<String>,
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
    let filter = SearchFilter {
        project: project.filter(|p| !p.trim().is_empty()),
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

#[cfg(test)]
mod tests;
