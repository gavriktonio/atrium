//! Hand-offs through the hub (ADR 0025): the machines that can start T3
//! threads, the jobs any device asks of them, and the threads they record.
//! Nothing here changes Notion.

use atrium_core::api::{
    FinishHandoffJob, HandoffJob, HandoffJobRequest, HandoffJobState, HandoffJobs, HandoffMachine,
    HandoffRequest, HubEvent, MachineReport, MachinesResponse, TaskItem, TaskThread, database_ref,
    task_ref,
};
use atrium_core::model::SourceRef;
use chrono::Utc;

use super::{
    Error, MAX_KEY, MAX_LINK, Result, bad, item, links_of, may_write_somewhere, reachable,
    readable, with_links,
};
use crate::api::Api;
use crate::handoffs::Claim;
use crate::tokens::{Principal, Scope};

const MAX_LABEL: usize = 100;
const MAX_PLACES: usize = 1_000;
const MAX_MODELS: usize = 50;
const MAX_NOTE: usize = 20_000;

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

/// Fails the jobs that waited too long, and says so.
fn expire(api: &Api) -> Result<()> {
    for (job, machine, task, account) in api.handoffs.expire(Utc::now())? {
        api.events.emit(HubEvent::HandoffChanged {
            job,
            machine,
            state: HandoffJobState::Failed,
            task,
            account,
        });
    }
    Ok(())
}

/// Every machine that ever reported, for callers that can read tasks.
pub fn list_machines(api: &Api, p: &Principal) -> Result<MachinesResponse> {
    readable(api, p)?;
    Ok(MachinesResponse {
        machines: api.handoffs.machines(Utc::now())?,
    })
}

/// A machine reports what it can run; needs a write scope, since it will
/// record threads.
pub fn report_machine(
    api: &Api,
    p: &Principal,
    id: &str,
    mut r: MachineReport,
) -> Result<HandoffMachine> {
    may_write_somewhere(p)?;
    if !valid_id(id) {
        return bad("a machine id is 1 to 64 letters, digits, `-` or `_`");
    }
    r.label = r.label.trim().to_owned();
    if r.label.is_empty() || r.label.chars().count() > MAX_LABEL {
        return bad(format!("label is empty or over {MAX_LABEL} characters"));
    }
    if r.os.chars().count() > MAX_LABEL {
        return bad("os is too long");
    }
    if r.places.len() > MAX_PLACES || r.models.len() > MAX_MODELS {
        return bad(format!(
            "at most {MAX_PLACES} places and {MAX_MODELS} models"
        ));
    }
    let long = |s: &str| s.is_empty() || s.chars().count() > MAX_LINK;
    if r.places.iter().any(|x| long(&x.repo) || long(&x.path))
        || r.models.iter().any(|m| long(&m.label))
    {
        return bad("a place needs a repo and a path, a model a label");
    }
    Ok(api.handoffs.report(id, &r, &p.name, Utc::now())?)
}

/// The task a caller may write, by any ref the hub knows.
fn writable_task(api: &Api, p: &Principal, r: &str) -> Result<SourceRef> {
    may_write_somewhere(p)?;
    let source = super::resolve(&api.tasks, &reachable(api, p), r)?;
    p.require(&Scope::TasksWrite(Some(source.container.account.clone())))?;
    Ok(source)
}

/// Asks a machine to hand a task off. Needs `tasks:write` for the task's
/// account; the machine must be online and offer the model and repository.
pub fn request_handoff(
    api: &Api,
    p: &Principal,
    r: &str,
    mut req: HandoffJobRequest,
) -> Result<HandoffJob> {
    let source = writable_task(api, p, r)?;
    if api.tasks.get(&source)?.is_none() {
        return Err(Error::NotFound(format!("no task {r}")));
    }
    let machine = check_job(api, &mut req)?;
    let id = api.handoffs.request(&source, &req, &p.name, Utc::now())?;
    tracing::info!(job = id, task = %task_ref(&source), machine = %machine.label, by = %p.name, "hand-off requested");
    let (job, account) = found(api.handoffs.job(id)?, id)?;
    announce(api, &job, account);
    Ok(job)
}

/// Checks a job for its machine: online, offering the model and the
/// repository; the note's length. Sets the machine's id and the cleaned
/// repository on `req`.
pub(super) fn check_job(api: &Api, req: &mut HandoffJobRequest) -> Result<HandoffMachine> {
    let Some(machine) = api.handoffs.machine(req.machine.trim(), Utc::now())? else {
        return Err(Error::NotFound(format!(
            "no machine {:?}; handoff.machines lists them",
            req.machine
        )));
    };
    if !machine.online {
        return Err(Error::Conflict(format!(
            "{} is offline (last seen {})",
            machine.label, machine.seen_at
        )));
    }
    if !machine.models.iter().any(|m| m.label == req.model) {
        return bad(format!(
            "{} has no model {:?}; it has {}",
            machine.label,
            req.model,
            machine
                .models
                .iter()
                .map(|m| m.label.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    req.repo = req
        .repo
        .take()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    if let Some(repo) = &req.repo
        && !machine.places.iter().any(|x| &x.repo == repo)
    {
        return bad(format!("{} has no repository {repo}", machine.label));
    }
    if req.note.chars().count() > MAX_NOTE {
        return bad(format!("note is over {MAX_NOTE} characters"));
    }
    req.machine = machine.id.clone();
    Ok(machine)
}

pub(super) fn found(job: Option<(HandoffJob, String)>, id: i64) -> Result<(HandoffJob, String)> {
    job.ok_or_else(|| Error::NotFound(format!("no hand-off job {id}")))
}

pub(super) fn announce(api: &Api, job: &HandoffJob, account: String) {
    api.events.emit(HubEvent::HandoffChanged {
        job: job.id,
        machine: job.machine.clone(),
        state: job.state,
        task: job.task_ref.clone(),
        account,
    });
}

/// A machine's jobs waiting to start, those the caller may write.
pub fn pending_jobs(api: &Api, p: &Principal, machine: &str) -> Result<HandoffJobs> {
    may_write_somewhere(p)?;
    expire(api)?;
    let jobs = api
        .handoffs
        .jobs(machine, HandoffJobState::Pending)?
        .into_iter()
        .filter(|(job, account)| may_run(p, job, account))
        .map(|(j, _)| j)
        .collect();
    Ok(HandoffJobs { jobs })
}

/// One job, for whoever may read its task.
pub fn get_job(api: &Api, p: &Principal, id: i64) -> Result<HandoffJob> {
    expire(api)?;
    let (job, account) = found(api.handoffs.job(id)?, id)?;
    if job.item.is_some() {
        p.require(&Scope::InboxRead)?;
    } else if !p.allows(&Scope::TasksWrite(Some(account.clone()))) {
        p.require(&Scope::TasksRead(Some(account)))?;
    }
    Ok(job)
}

/// Whether the caller may run a job: write access to its task's account,
/// or for an inbox item, `inbox:review` (the user's apps have it).
fn may_run(p: &Principal, job: &HandoffJob, account: &str) -> bool {
    match job.item {
        Some(_) => p.allows(&Scope::InboxReview),
        None => p.allows(&Scope::TasksWrite(Some(account.to_owned()))),
    }
}

/// [`may_run`], as a 403.
fn require_run(api: &Api, p: &Principal, id: i64) -> Result<()> {
    let (job, account) = found(api.handoffs.job(id)?, id)?;
    if may_run(p, &job, &account) {
        return Ok(());
    }
    Err(match job.item {
        Some(_) => p.require(&Scope::InboxReview).unwrap_err().into(),
        None => p
            .require(&Scope::TasksWrite(Some(account)))
            .unwrap_err()
            .into(),
    })
}

/// The machine takes a pending job; a second claim is refused.
pub fn claim_job(api: &Api, p: &Principal, id: i64) -> Result<HandoffJob> {
    expire(api)?;
    require_run(api, p, id)?;
    match api.handoffs.claim(id, Utc::now())? {
        Claim::Claimed(job) => {
            let account = found(api.handoffs.job(id)?, id)?.1;
            announce(api, &job, account);
            Ok(*job)
        }
        Claim::Gone(state) => Err(Error::Conflict(format!(
            "hand-off job {id} is no longer pending ({state:?})"
        ))),
        Claim::Missing => Err(Error::NotFound(format!("no hand-off job {id}"))),
    }
}

/// The machine says how a claimed job went: the thread it started, which
/// becomes the task's thread, or why it could not.
pub fn finish_job(api: &Api, p: &Principal, id: i64, req: FinishHandoffJob) -> Result<HandoffJob> {
    require_run(api, p, id)?;
    let (job, _) = found(api.handoffs.job(id)?, id)?;
    if !matches!(
        job.state,
        HandoffJobState::Claimed | HandoffJobState::Pending
    ) {
        return Err(Error::Conflict(format!(
            "hand-off job {id} has already finished"
        )));
    }
    let clip = |s: Option<String>| {
        s.map(|s| s.trim().chars().take(MAX_NOTE).collect::<String>())
            .filter(|s| !s.is_empty())
    };
    let (error, warning) = (clip(req.error), clip(req.warning));
    let mut warning = warning;
    let thread = match req.thread {
        Some(t) => {
            let thread = checked_thread(p, t)?;
            match job.item {
                Some(item) => {
                    if let Err(e) = super::inbox::record_thread(api, item, &job, &thread) {
                        warning = Some(e.to_string());
                    }
                }
                None => {
                    let source = super::resolve(&api.tasks, &reachable(api, p), &job.task_ref)?;
                    record(api, &source, &thread)?;
                }
            }
            Some(thread)
        }
        None if error.is_none() => return bad("give the thread it started, or the error"),
        None => None,
    };
    api.handoffs.finish(
        id,
        thread.as_ref(),
        error.as_deref(),
        warning.as_deref(),
        Utc::now(),
    )?;
    let (job, account) = found(api.handoffs.job(id)?, id)?;
    tracing::info!(job = id, state = ?job.state, machine = %job.machine_label, "hand-off finished");
    announce(api, &job, account);
    Ok(job)
}

/// A thread as recorded: checked, trimmed, by the caller, now.
fn checked_thread(p: &Principal, req: HandoffRequest) -> Result<TaskThread> {
    let trim = |s: Option<String>| s.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let thread_id = req.thread_id.trim().to_owned();
    let link = req.link.trim().to_owned();
    if thread_id.is_empty() || thread_id.chars().count() > MAX_KEY {
        return bad(format!("thread_id is empty or over {MAX_KEY} characters"));
    }
    if !link.starts_with("https://") || link.chars().count() > MAX_LINK {
        return bad(format!(
            "link must be an https:// address of at most {MAX_LINK} characters"
        ));
    }
    let (model, branch, machine) = (trim(req.model), trim(req.branch), trim(req.machine));
    if [&model, &branch, &machine]
        .iter()
        .any(|s| s.as_ref().is_some_and(|s| s.chars().count() > MAX_KEY))
    {
        return bad(format!(
            "model, branch and machine are at most {MAX_KEY} characters"
        ));
    }
    Ok(TaskThread {
        thread_id,
        link,
        model,
        branch,
        machine,
        started_at: Utc::now(),
        started_by: p.name.clone(),
    })
}

/// Keeps the thread as the task's latest and tells every device.
fn record(api: &Api, source: &SourceRef, thread: &TaskThread) -> Result<()> {
    api.handoffs.add(source, thread)?;
    tracing::info!(task = %task_ref(source), thread = %thread.thread_id, by = %thread.started_by, "task handed off");
    api.events.emit(HubEvent::TaskChanged {
        account: source.container.account.clone(),
        database: database_ref(&source.container),
        task: Some(task_ref(source)),
    });
    Ok(())
}

/// Records that a task was handed off to an agent thread, which becomes
/// its `thread` on every device (ADR 0023). Needs `tasks:write` for the
/// task's account; Notion is not changed.
pub fn handoff_task(api: &Api, p: &Principal, r: &str, req: HandoffRequest) -> Result<TaskItem> {
    let source = writable_task(api, p, r)?;
    let thread = checked_thread(p, req)?;
    let Some(task) = api.tasks.get(&source)? else {
        return Err(Error::NotFound(format!("no task {r}")));
    };
    record(api, &source, &thread)?;
    // Answered like a write: the write scope is enough to see the task.
    let key = api.tasks.keys_of([&source])?.into_values().next();
    let links = links_of(&api.tasks, &[&task])?.pop().unwrap_or_default();
    let item = TaskItem {
        key,
        thread: Some(thread),
        ..item(api, &task)
    };
    Ok(with_links(item, links))
}
