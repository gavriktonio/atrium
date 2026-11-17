//! Inbox items (ADR 0030): one thing to decide each, a suggestion with one
//! action or a meeting note. Agents add items; the user accepts, dismisses,
//! snoozes or hands them off; the agent an item was handed off to
//! completes it or gives it back. Accepting and completing write through
//! the outbox, as `tasks.create`, `tasks.update` and `meetings.create` do.

use std::sync::Arc;
use std::time::Duration;

use atrium_ai::jobs::guess_task_properties::body_with_capture;
use atrium_core::api::{
    AcceptResponse, HandoffJob, HandoffJobRequest, HubEvent, TaskThread, WriteStatus,
    parse_database_ref, parse_task_ref, task_ref,
};
use atrium_core::inbox::{
    AcceptItemRequest, AddInboxItemRequest, CompleteItemRequest, FEEDBACK_COMMENT_MAX,
    FeedbackRequest, InboxDecision, InboxHandoffRequest, InboxItem, InboxListQuery, ItemFeedback,
    ItemHandoff, ItemKind, ItemState, MeetingNote, NOTE_MINUTES, NoteSteps, PushNoteRequest,
    ReturnItemRequest, SkipEmailRequest, SkippedEmail, SkippedQuery, SnoozeRequest, match_meeting,
};
use atrium_core::model::TaskDraft;
use atrium_core::suggestion::{Action, Origin, Suggestion, SuggestionStatus};
use chrono::Utc;
use uuid::Uuid;

use super::{
    Error, MAX_KEY, MAX_TITLE, Result, bad, check_draft, may_see_suggestion, resolve, target_of,
};
use crate::api::Api;
use crate::db;
use crate::inbox::{Filter, GuessMeta, Row};
use crate::notion::Write;
use crate::registry::Registry;
use crate::tokens::{Principal, Scope};

/// Notes typed in the capture form, in characters; an agent's body has the
/// larger cap of [`check_draft`].
const MAX_NOTES: usize = 20_000;
/// Items returned without a `limit`, and at most.
pub const DEFAULT_LIMIT: usize = 100;
pub const MAX_LIMIT: usize = 500;
/// How long the Skipped log keeps an email.
const SKIPPED_DAYS: i64 = 30;
/// How often snoozed items are checked for waking up.
const WAKE_EVERY: Duration = Duration::from_secs(60);

/// The account an item is about: its task's database's, its draft's (or
/// its project's), its calendar's, or a note's meeting's. None when none
/// resolves.
pub fn item_account(reg: &Registry, item: &InboxItem) -> Option<String> {
    if let Some(n) = &item.note {
        return n
            .meeting
            .as_deref()
            .and_then(atrium_core::api::parse_meeting_ref)
            .map(|s| s.container.account);
    }
    match item.action.as_ref()? {
        Action::CreateTask(d) => d
            .target
            .as_ref()
            .map(|t| t.account.clone())
            .or_else(|| d.project.as_deref().and_then(|p| reg.project_account(p))),
        Action::UpdateTask { task, .. } => parse_task_ref(task).map(|s| s.container.account),
        Action::CreateEvent(m) => parse_database_ref(&m.calendar).map(|c| c.account),
    }
}

/// The item as callers get it: with its account.
fn view(reg: &Registry, mut item: InboxItem) -> InboxItem {
    item.account = item_account(reg, &item);
    item
}

/// The suggestion an item was, for the `suggestions.*` aliases: only items
/// that create a task have one.
pub fn to_suggestion(item: &InboxItem) -> Option<Suggestion> {
    let action @ Action::CreateTask(_) = item.action.as_ref()? else {
        return None;
    };
    Some(Suggestion {
        id: item.id,
        action: action.clone(),
        origin: item.source.clone(),
        guesses: item.guesses.clone(),
        status: match item.state {
            ItemState::Ready | ItemState::Processing => SuggestionStatus::Pending,
            ItemState::Done => SuggestionStatus::Accepted,
            ItemState::Dismissed => SuggestionStatus::Dismissed,
        },
        created_at: item.created_at,
    })
}

/// Tells devices about an item: `inbox.changed`, and the suggestion events
/// apps from before inbox items listen for.
pub fn announce(api: &Api, reg: &Registry, item: &InboxItem, created: bool) {
    let account = item_account(reg, item);
    if let Some(s) = to_suggestion(item) {
        api.events.emit(if created {
            HubEvent::SuggestionCreated {
                id: s.id,
                account: account.clone(),
            }
        } else {
            HubEvent::SuggestionUpdated {
                id: s.id,
                status: s.status,
                account: account.clone(),
            }
        });
    }
    api.events.emit(HubEvent::InboxChanged {
        id: item.id,
        state: item.state,
        account,
    });
}

/// The row, if the caller may see it ([`may_see_suggestion`]); 404
/// otherwise, as if it did not exist.
pub fn visible_row(api: &Api, p: &Principal, id: Uuid) -> Result<Row> {
    let row = api
        .inbox
        .get(id)?
        .ok_or_else(|| Error::NotFound(format!("no inbox item {id}")))?;
    let account = item_account(&api.registry(), &row.item);
    if may_see_suggestion(api, p, account.as_deref()) {
        Ok(row)
    } else {
        Err(Error::NotFound(format!("no inbox item {id}")))
    }
}

fn parse_states(s: Option<&str>) -> Result<Vec<ItemState>> {
    let Some(s) = s.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(vec![ItemState::Ready]);
    };
    s.split(',')
        .map(|p| {
            ItemState::parse(p.trim())
                .ok_or_else(|| Error::BadInput(format!("bad state {:?}", p.trim())))
        })
        .collect()
}

pub fn list(api: &Api, p: &Principal, q: InboxListQuery) -> Result<Vec<InboxItem>> {
    p.require(&Scope::InboxRead)?;
    let filter = Filter {
        states: parse_states(q.state.as_deref())?,
        kind: q.kind,
        source_key: q.source_key.filter(|k| !k.trim().is_empty()),
        hide_snoozed: q.hide_snoozed,
        now: Utc::now(),
    };
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT);
    let reg = api.registry();
    let items = api.inbox.list(&filter, limit, |item| {
        may_see_suggestion(api, p, item_account(&reg, item).as_deref())
    })?;
    Ok(items.into_iter().map(|i| view(&reg, i)).collect())
}

pub fn get(api: &Api, p: &Principal, id: Uuid) -> Result<InboxItem> {
    p.require(&Scope::InboxRead)?;
    Ok(view(&api.registry(), visible_row(api, p, id)?.item))
}

/// The key that groups items from `source`.
pub fn source_key(id: Uuid, source: &Origin) -> String {
    match source {
        Origin::Capture(_) => format!("capture:{id}"),
        Origin::Email {
            account,
            message_id,
            ..
        } => format!("email:{}:{message_id}", account.as_deref().unwrap_or("")),
        Origin::Meeting { note_id, .. } => format!("note:{note_id}"),
        Origin::Agent { client } => format!("agent:{client}"),
    }
}

/// An adder's idempotency key, namespaced by the principal.
fn client_key(p: &Principal, key: Option<&str>) -> Result<Option<String>> {
    match key.map(str::trim) {
        None | Some("") => Ok(None),
        Some(k) if k.chars().count() > MAX_KEY => {
            bad(format!("the idempotency key is over {MAX_KEY} characters"))
        }
        Some(k) => Ok(Some(format!("agent:{}:{k}", p.name))),
    }
}

/// Stores a new item (or finds the one under `key`) and announces it.
pub fn insert(
    api: &Api,
    reg: &Registry,
    item: InboxItem,
    key: Option<&str>,
    guess: &GuessMeta,
) -> Result<Row> {
    let row = api.inbox.insert(&item, key, guess)?;
    if row.item.id == item.id {
        announce(api, reg, &row.item, true);
    }
    Ok(row)
}

/// A suggestion's action, checked against the registry: a task draft with
/// a known target (filled in from its project), a task the caller can see
/// (a key becomes its ref), a calendar ref.
fn check_action(api: &Api, p: &Principal, reg: &Registry, action: Action) -> Result<Action> {
    Ok(match action {
        Action::CreateTask(mut d) => {
            d.project = d.project.filter(|p| !p.trim().is_empty());
            if d.target.is_none() {
                // A project without a writable database leaves the choice
                // to the user.
                d.target = match target_of(reg, None, d.project.as_deref()) {
                    Err(Error::Conflict(_)) => None,
                    other => other?,
                };
            }
            Action::CreateTask(check_draft(api, reg, d, false)?)
        }
        Action::UpdateTask { task, mut change } => {
            let source = resolve(&api.tasks, &super::reachable(api, p), &task)?;
            change.idempotency_key = None;
            Action::UpdateTask {
                task: task_ref(&source),
                change,
            }
        }
        Action::CreateEvent(mut m) => {
            if parse_database_ref(&m.calendar).is_none() {
                return bad("give `calendar`: a writable calendar ref from calendar.status");
            }
            if m.title.trim().is_empty() {
                return bad("an entry needs a title");
            }
            m.idempotency_key = None;
            Action::CreateEvent(m)
        }
    })
}

/// The title an item shows: the one given, else what its action names, else
/// the task it changes.
fn title_of(api: &Api, req_title: Option<String>, action: Option<&Action>) -> Result<String> {
    if let Some(t) = req_title
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
    {
        return Ok(t);
    }
    match action {
        Some(Action::UpdateTask { task, change }) => match &change.title {
            Some(t) => Ok(t.clone()),
            None => {
                let source = parse_task_ref(task)
                    .ok_or_else(|| Error::BadInput(format!("{task:?} is not a task ref")))?;
                Ok(api
                    .tasks
                    .get(&source)?
                    .map(|t| t.title)
                    .unwrap_or_else(|| "A task".into()))
            }
        },
        Some(a) => Ok(a.title().unwrap_or_default().to_owned()),
        None => Ok(String::new()),
    }
}

pub fn add(api: &Api, p: &Principal, req: AddInboxItemRequest) -> Result<InboxItem> {
    p.require(&Scope::InboxAdd)?;
    let reg = api.registry();
    let key = client_key(p, req.idempotency_key.as_deref())?;
    if let Some(k) = &key
        && let Some(row) = api.inbox.by_key(k)?
    {
        if let (ItemKind::MeetingNote, Some(note)) = (row.item.kind, req.note) {
            return refresh_note(api, p, row, note, req.title);
        }
        return Ok(view(&reg, row.item));
    }
    let (kind, action, note) = match (req.action, req.note) {
        (Some(a), None) => (
            ItemKind::Suggestion,
            Some(check_action(api, p, &reg, a)?),
            None,
        ),
        (None, Some(mut n)) => {
            check_note(&n)?;
            find_meeting(api, p, &mut n)?;
            (ItemKind::MeetingNote, None, Some(n))
        }
        _ => return bad("give one `action` (a suggestion) or a `note` (a meeting note)"),
    };
    let source = match req.source {
        Some(Origin::Capture(_)) => return bad("captures come in through captures.create"),
        Some(s) => s,
        None if kind == ItemKind::MeetingNote => Origin::Meeting {
            note_id: note.as_ref().map(|n| n.note_id.clone()).unwrap_or_default(),
            event_id: note.as_ref().and_then(|n| n.meeting.clone()),
            excerpt: None,
        },
        // What an agent found processing a note shows under the note.
        None => match req
            .source_key
            .as_deref()
            .and_then(|k| k.strip_prefix("note:"))
        {
            Some(n) if !n.trim().is_empty() => Origin::Meeting {
                note_id: n.trim().to_owned(),
                event_id: None,
                excerpt: None,
            },
            _ => Origin::Agent {
                client: p.name.clone(),
            },
        },
    };
    let title = match &note {
        Some(n) if req.title.is_none() => n.title.trim().to_owned(),
        _ => title_of(api, req.title, action.as_ref())?,
    };
    if title.is_empty() {
        return bad("the title is empty");
    }
    if title.chars().count() > MAX_TITLE {
        return bad(format!("the title is over {MAX_TITLE} characters"));
    }
    let id = Uuid::new_v4();
    let source_key = match req.source_key.map(|k| k.trim().to_owned()) {
        Some(k) if k.chars().count() > MAX_KEY => {
            return bad(format!("the source key is over {MAX_KEY} characters"));
        }
        Some(k) if !k.is_empty() => k,
        _ => source_key(id, &source),
    };
    let item = InboxItem {
        id,
        kind,
        title,
        action,
        steps: note.as_ref().map(|_| NoteSteps::default()),
        note,
        source,
        source_key,
        guesses: req.guesses,
        state: ItemState::Ready,
        snoozed_until: None,
        handoff: None,
        returned: None,
        account: None,
        added_by: p.name.clone(),
        created_at: Utc::now(),
        decided_at: None,
        decided_by: None,
        result: None,
        feedback: None,
    };
    let row = insert(api, &reg, item, key.as_deref(), &GuessMeta::default())?;
    Ok(view(&reg, row.item))
}

/// Why an item cannot be decided now.
fn not_open(item: &InboxItem) -> Error {
    Error::Conflict(match item.state {
        ItemState::Done => "the item is done".into(),
        ItemState::Dismissed => "the item was dismissed".into(),
        ItemState::Processing => "the item was handed off to an agent".into(),
        ItemState::Ready => "the item was not handed off".into(),
    })
}

pub fn dismiss(api: &Api, p: &Principal, id: Uuid) -> Result<InboxItem> {
    p.require(&Scope::InboxReview)?;
    let reg = api.registry();
    // Checked first, so a caller cannot dismiss what it may not see.
    let row = visible_row(api, p, id)?;
    let from = [ItemState::Ready, ItemState::Processing];
    if !api
        .inbox
        .transition(id, &from, ItemState::Dismissed, &p.name)?
    {
        return match row.item.state {
            ItemState::Dismissed => Ok(view(&reg, row.item)),
            _ => Err(not_open(&row.item)),
        };
    }
    let item = visible_row(api, p, id)?.item;
    announce(api, &reg, &item, false);
    Ok(view(&reg, item))
}

pub fn snooze(api: &Api, p: &Principal, id: Uuid, req: SnoozeRequest) -> Result<InboxItem> {
    p.require(&Scope::InboxReview)?;
    let reg = api.registry();
    let row = visible_row(api, p, id)?;
    let until = req
        .until
        .map(|t| t.with_timezone(&Utc))
        .filter(|t| *t > Utc::now());
    if !api.inbox.snooze(id, until)? {
        return Err(not_open(&row.item));
    }
    let item = visible_row(api, p, id)?.item;
    announce(api, &reg, &item, false);
    Ok(view(&reg, item))
}

/// Records why the user turned an item down (ADR 0034): a reason, a
/// comment, both, or neither to clear it. Any state: the app sends it
/// after a dismissal it may still undo. Email classification learns from
/// it.
pub fn feedback(api: &Api, p: &Principal, id: Uuid, req: FeedbackRequest) -> Result<InboxItem> {
    p.require(&Scope::InboxReview)?;
    let reg = api.registry();
    visible_row(api, p, id)?;
    let comment = req
        .comment
        .map(|c| {
            c.trim()
                .chars()
                .take(FEEDBACK_COMMENT_MAX)
                .collect::<String>()
        })
        .filter(|c| !c.is_empty());
    let feedback = (req.reason.is_some() || comment.is_some()).then(|| ItemFeedback {
        reason: req.reason,
        comment,
        at: Utc::now(),
    });
    api.inbox.set_feedback(id, feedback.as_ref())?;
    let item = visible_row(api, p, id)?.item;
    announce(api, &reg, &item, false);
    Ok(view(&reg, item))
}

/// Hands a suggestion off, or has an agent process a note (the note stays
/// in the Inbox).
pub fn handoff(api: &Api, p: &Principal, id: Uuid, req: InboxHandoffRequest) -> Result<InboxItem> {
    p.require(&Scope::InboxReview)?;
    let reg = api.registry();
    let row = visible_row(api, p, id)?;
    check_processable(&row.item)?;
    let h = ItemHandoff {
        comment: req.comment.trim().to_owned(),
        thread_id: req.thread_id.filter(|t| !t.trim().is_empty()),
        link: req.link.filter(|t| !t.trim().is_empty()),
        machine: req.machine.filter(|t| !t.trim().is_empty()),
        model: req.model.filter(|t| !t.trim().is_empty()),
        by: p.name.clone(),
        at: Utc::now(),
    };
    if h.comment.chars().count() > MAX_NOTES {
        return bad(format!("the comment is over {MAX_NOTES} characters"));
    }
    if !api.inbox.hand_off(id, &h)? {
        return Err(check_processable(&row.item)
            .err()
            .unwrap_or_else(|| not_open(&row.item)));
    }
    tracing::info!(item = %id, by = %p.name, "inbox item handed off");
    let item = visible_row(api, p, id)?.item;
    announce(api, &reg, &item, false);
    Ok(view(&reg, item))
}

/// Whether an item can be handed off now: a ready suggestion, or a note
/// no agent is processing. A note processed before, done or not, can be
/// processed again (with another model, say).
fn check_processable(item: &InboxItem) -> Result<()> {
    let steps = item.steps.clone().unwrap_or_default();
    match item.kind {
        ItemKind::Suggestion if item.state == ItemState::Ready => Ok(()),
        ItemKind::MeetingNote if matches!(item.state, ItemState::Ready | ItemState::Done) => {
            if steps.processing_since.is_some() {
                Err(Error::Conflict(
                    "an agent is processing the note already".into(),
                ))
            } else {
                Ok(())
            }
        }
        _ => Err(not_open(item)),
    }
}

/// Asks a machine to hand an item off (ADR 0025, 0030): it starts the T3
/// thread and the job's finish records it on the item. `note` is the
/// user's comment.
pub fn request_handoff(
    api: &Api,
    p: &Principal,
    id: Uuid,
    mut req: HandoffJobRequest,
) -> Result<HandoffJob> {
    p.require(&Scope::InboxReview)?;
    let row = visible_row(api, p, id)?;
    check_processable(&row.item)?;
    req.repo = None;
    let machine = super::handoff::check_job(api, &mut req)?;
    let account = item_account(&api.registry(), &row.item).unwrap_or_default();
    let job = api
        .handoffs
        .request_item(id, &account, &req, &p.name, Utc::now())?;
    tracing::info!(job, item = %id, machine = %machine.label, by = %p.name, "inbox hand-off requested");
    let (job, account) = super::handoff::found(api.handoffs.job(job)?, job)?;
    super::handoff::announce(api, &job, account);
    Ok(job)
}

/// Records the thread a machine started for an item's job: the item is
/// handed off, with the job's note as the comment.
pub fn record_thread(api: &Api, id: Uuid, job: &HandoffJob, thread: &TaskThread) -> Result<()> {
    let h = ItemHandoff {
        comment: job.note.clone(),
        thread_id: Some(thread.thread_id.clone()),
        link: Some(thread.link.clone()),
        machine: thread.machine.clone(),
        model: thread.model.clone(),
        by: job.requested_by.clone(),
        at: thread.started_at,
    };
    if !api.inbox.hand_off(id, &h)? {
        return Err(Error::Conflict(
            "the thread started, but the item was decided meanwhile".into(),
        ));
    }
    if let Some(row) = api.inbox.get(id)? {
        announce(api, &api.registry(), &row.item, false);
    }
    Ok(())
}

pub fn give_back(api: &Api, p: &Principal, id: Uuid, req: ReturnItemRequest) -> Result<InboxItem> {
    p.require(&Scope::InboxAdd)?;
    let reg = api.registry();
    let row = visible_row(api, p, id)?;
    let reason = req.reason.trim();
    if reason.is_empty() {
        return bad("say why it is given back (`reason`)");
    }
    if reason.chars().count() > MAX_NOTES {
        return bad(format!("the reason is over {MAX_NOTES} characters"));
    }
    if !api.inbox.give_back(id, reason)? {
        return Err(not_open(&row.item));
    }
    let item = visible_row(api, p, id)?.item;
    announce(api, &reg, &item, false);
    Ok(view(&reg, item))
}

/// The action to write: the edited one, of the item's kind, or its own.
fn chosen(item: &InboxItem, edited: Option<Action>) -> Result<Action> {
    let Some(own) = &item.action else {
        return bad("a meeting note is pushed or processed, not accepted");
    };
    match edited {
        None => Ok(own.clone()),
        Some(a) if a.name() == own.name() => Ok(a),
        Some(a) => bad(format!(
            "this item would {}; it cannot become {}",
            own.name().replace('_', " a "),
            a.name().replace('_', " a ")
        )),
    }
}

/// Accept: the user applies an item, with their edits.
pub async fn accept(
    api: &Arc<Api>,
    p: &Principal,
    id: Uuid,
    req: AcceptItemRequest,
) -> Result<InboxDecision> {
    p.require(&Scope::InboxReview)?;
    apply(api, p, id, ItemState::Ready, req.action).await
}

/// Complete: the agent an item was handed off to applies it, with the
/// changes the user asked for.
pub async fn complete(
    api: &Arc<Api>,
    p: &Principal,
    id: Uuid,
    req: CompleteItemRequest,
) -> Result<InboxDecision> {
    p.require(&Scope::InboxAdd)?;
    let (a, p_) = (api.clone(), p.clone());
    let row = db::blocking(move || visible_row(&a, &p_, id)).await?;
    if row.item.kind == ItemKind::MeetingNote {
        if req.action.is_some() {
            return bad("a note is completed without an action: add one item per action first");
        }
        let (a, p_) = (api.clone(), p.clone());
        return db::blocking(move || note_processed(&a, &p_, row)).await;
    }
    apply(api, p, id, ItemState::Processing, req.action).await
}

/// Writes an item's action as `p` and marks it done: from `from` (ready for
/// accept, processing for complete). Repeating it reports the first write.
async fn apply(
    api: &Arc<Api>,
    p: &Principal,
    id: Uuid,
    from: ItemState,
    edited: Option<Action>,
) -> Result<InboxDecision> {
    let (a, p_, edited_) = (api.clone(), p.clone(), edited.clone());
    let row = db::blocking(move || visible_row(&a, &p_, id)).await?;
    if row.item.state != from {
        return if row.item.state == ItemState::Done {
            decided(api, p, row).await
        } else {
            Err(not_open(&row.item))
        };
    }
    let action = chosen(&row.item, edited_)?;
    match action {
        Action::CreateTask(draft) => create_task(api, p, &row.item, from, draft).await,
        Action::UpdateTask { task, mut change } => {
            mark_done(api, p, id, from).await?;
            change.idempotency_key = Some(format!("inbox:{id}:update_task"));
            let written = super::update_task(api, p, &task, change.clone()).await;
            let action = Action::UpdateTask { task, change };
            match written {
                Ok(w) => {
                    let result = AcceptResponse {
                        status: w.status,
                        url: w.task.and_then(|t| t.url),
                        error: w.error,
                    };
                    finish(api, p, id, action, w.outbox_id, result).await
                }
                Err(e) => Err(undo(api, id, from, e).await),
            }
        }
        Action::CreateEvent(mut req) => {
            mark_done(api, p, id, from).await?;
            req.idempotency_key = Some(format!("inbox:{id}:create_event"));
            let written = super::meetings::create_meeting(api, p, req.clone()).await;
            let action = Action::CreateEvent(req);
            match written {
                Ok(w) => {
                    let result = AcceptResponse {
                        status: w.status,
                        url: w.meeting.and_then(|m| m.url),
                        error: w.error,
                    };
                    finish(api, p, id, action, w.outbox_id, result).await
                }
                Err(e) => Err(undo(api, id, from, e).await),
            }
        }
    }
}

/// Marks an item done before its write is queued; a concurrent decision
/// wins.
async fn mark_done(api: &Api, p: &Principal, id: Uuid, from: ItemState) -> Result<()> {
    let (store, by) = (api.inbox.clone(), p.name.clone());
    let row = db::blocking(move || -> anyhow::Result<Option<Row>> {
        if store.transition(id, &[from], ItemState::Done, &by)? {
            return Ok(None);
        }
        store.get(id)
    })
    .await?;
    match row {
        None => Ok(()),
        Some(row) => Err(not_open(&row.item)),
    }
}

/// Puts an item back when its write was refused before it was queued.
async fn undo(api: &Api, id: Uuid, to: ItemState, e: Error) -> Error {
    let store = api.inbox.clone();
    if let Err(u) = db::blocking(move || store.undo_done(id, to)).await {
        tracing::error!(error = %u, item = %id, "could not reopen an inbox item");
    }
    e
}

/// Records an item's write and announces it.
async fn finish(
    api: &Api,
    p: &Principal,
    id: Uuid,
    action: Action,
    outbox_id: i64,
    result: AcceptResponse,
) -> Result<InboxDecision> {
    let (store, r) = (api.inbox.clone(), result.clone());
    let row = db::blocking(move || -> anyhow::Result<Option<Row>> {
        store.set_written(id, &action, outbox_id, &r)?;
        store.get(id)
    })
    .await
    .map_err(Error::Internal)?
    .ok_or_else(|| Error::NotFound(format!("no inbox item {id}")))?;
    let reg = api.registry();
    announce(api, &reg, &row.item, false);
    tracing::info!(item = %id, by = %p.name, outbox_id, "inbox item applied");
    Ok(InboxDecision {
        item: view(&reg, row.item),
        write: result,
        outbox_id: Some(outbox_id),
    })
}

/// A draft as written: checked against the registry with a target, and a
/// capture's selection below the notes.
fn prepare_draft(api: &Api, source: &Origin, draft: TaskDraft) -> Result<TaskDraft> {
    let mut draft = check_draft(api, &api.registry(), draft, true)?;
    if let Origin::Capture(c) = source {
        if draft
            .body
            .as_ref()
            .is_some_and(|b| b.chars().count() > MAX_NOTES)
        {
            return bad(format!("the notes are over {MAX_NOTES} characters"));
        }
        if !c.selection.trim().is_empty() {
            draft.body = Some(body_with_capture(draft.body.as_deref(), c));
        }
        if draft.source_link.is_none() {
            draft.source_link = c.link().map(String::from);
        }
    }
    Ok(draft)
}

/// Creating a task: queued and marked done in one transaction, so a
/// concurrent dismiss either wins first (nothing is queued) or finds it
/// done. Keyed `suggestion:<id>:create_task`, as before inbox items.
async fn create_task(
    api: &Arc<Api>,
    p: &Principal,
    item: &InboxItem,
    from: ItemState,
    draft: TaskDraft,
) -> Result<InboxDecision> {
    // A draft without a target is refused below.
    if let Some(target) = &draft.target {
        p.require(&Scope::TasksWrite(Some(target.account.clone())))?;
    }
    let (a, p_, id, source) = (api.clone(), p.clone(), item.id, item.source.clone());
    let queued = db::blocking(move || -> Result<Option<(String, i64)>> {
        let draft = prepare_draft(&a, &source, draft)?;
        let account = draft
            .target
            .as_ref()
            .map(|t| t.account.clone())
            .unwrap_or_default();
        let key = format!("suggestion:{id}:create_task");
        let write = Write::Create {
            draft: draft.clone(),
        };
        let action = Action::CreateTask(draft);
        let queued = a
            .hub
            .queue_with(
                &account,
                "task.create",
                &write,
                &key,
                &p_.name,
                |conn, outbox_id| {
                    crate::inbox::Store::accept_on(conn, id, &[from], &action, outbox_id, &p_.name)
                },
            )
            .map_err(|e| {
                if a.hub.is_writable(&account) {
                    Error::Internal(e)
                } else {
                    Error::Conflict(e.to_string())
                }
            })?;
        Ok(queued.map(|q| (account, q.id())))
    })
    .await?;
    let Some((account, outbox_id)) = queued else {
        // Decided by a concurrent request in the meantime.
        let (a, p_, id) = (api.clone(), p.clone(), item.id);
        let row = db::blocking(move || visible_row(&a, &p_, id)).await?;
        return match row.item.state {
            ItemState::Done => decided(api, p, row).await,
            _ => Err(not_open(&row.item)),
        };
    };
    let reg = api.registry();
    let (store, id) = (api.inbox.clone(), item.id);
    if let Some(row) = db::blocking(move || store.get(id)).await? {
        announce(api, &reg, &row.item, false);
    }
    let (result, _) = api.send_now(&account, outbox_id).await?;
    let (store, r) = (api.inbox.clone(), result.clone());
    let row = db::blocking(move || -> anyhow::Result<Option<Row>> {
        store.set_result(id, &r)?;
        store.get(id)
    })
    .await
    .map_err(Error::Internal)?
    .ok_or_else(|| Error::NotFound(format!("no inbox item {id}")))?;
    tracing::info!(item = %id, by = %p.name, outbox_id, "inbox item applied");
    Ok(InboxDecision {
        item: view(&reg, row.item),
        write: result,
        outbox_id: Some(outbox_id),
    })
}

/// A repeat of accept or complete reports where the first write stands.
/// That write may have gone to another account than the item's, so the
/// caller must also be able to read that one.
async fn decided(api: &Arc<Api>, p: &Principal, row: Row) -> Result<InboxDecision> {
    let reg = api.registry();
    let Some(outbox_id) = row.outbox_id else {
        // Marked done and its write not recorded yet: a concurrent apply.
        return Ok(InboxDecision {
            write: row.item.result.clone().unwrap_or(AcceptResponse {
                status: WriteStatus::Queued,
                url: None,
                error: None,
            }),
            item: view(&reg, row.item),
            outbox_id: None,
        });
    };
    let (a, id) = (api.clone(), row.item.id);
    let written_to = db::blocking(move || -> anyhow::Result<Option<String>> {
        Ok(a.hub
            .outbox()
            .get(outbox_id)?
            .and_then(|e| e.connector.split_once(':').map(|(_, acct)| acct.to_owned())))
    })
    .await?;
    if !may_see_suggestion(api, p, written_to.as_deref()) {
        return Err(Error::NotFound(format!("no inbox item {id}")));
    }
    let write = match &row.item.result {
        Some(r) if r.status != WriteStatus::Queued => r.clone(),
        _ => {
            let a = api.clone();
            db::blocking(move || -> anyhow::Result<AcceptResponse> {
                let r = a.outbox_status(outbox_id)?;
                a.inbox.set_result(id, &r)?;
                Ok(r)
            })
            .await?
        }
    };
    Ok(InboxDecision {
        item: view(&reg, row.item),
        write,
        outbox_id: Some(outbox_id),
    })
}

// ---- Meeting notes ----

/// The heading a note's summary goes under on its Notion page.
const SUMMARY_HEADING: &str = "AI Summary";
/// The longest summary, in characters.
const MAX_SUMMARY: usize = 50_000;

fn check_note(n: &MeetingNote) -> Result<()> {
    if n.note_id.trim().is_empty() {
        return bad("a meeting note needs its `note_id`");
    }
    if n.summary.chars().count() > MAX_SUMMARY {
        return bad(format!("the summary is over {MAX_SUMMARY} characters"));
    }
    if n.people.len() > 100 {
        return bad("a note names at most 100 people");
    }
    Ok(())
}

/// Fills in the calendar entry a note was recorded in, when it names none
/// (or one no longer cached): the Notion entry its time overlaps most,
/// among those `p` may read.
fn find_meeting(api: &Api, p: &Principal, note: &mut MeetingNote) -> Result<()> {
    let Some(start) = note.started_at else {
        return Ok(());
    };
    let end =
        start + chrono::Duration::minutes(i64::from(note.minutes.unwrap_or(NOTE_MINUTES).max(1)));
    let entries = super::meetings::entries_between(api, p, start, end)?;
    if let Some(r) = &note.meeting
        && let Some(e) = entries.iter().find(|e| e.meeting_ref == *r)
    {
        note.meeting_title = Some(e.title.clone());
        note.meeting_url = e.url.clone();
        return Ok(());
    }
    let found = match_meeting(note, &entries);
    note.meeting = found.map(|e| e.meeting_ref.clone());
    note.meeting_title = found.map(|e| e.title.clone());
    note.meeting_url = found.and_then(|e| e.url.clone());
    Ok(())
}

/// A note added again by the watcher, after it was edited in OpenWhispr:
/// its title, summary, people and length follow until it is pushed, and a
/// note that matched no entry looks again.
fn refresh_note(
    api: &Api,
    p: &Principal,
    row: Row,
    mut note: MeetingNote,
    title: Option<String>,
) -> Result<InboxItem> {
    let reg = api.registry();
    let pushed = row
        .item
        .steps
        .as_ref()
        .is_some_and(|s| s.pushed_at.is_some());
    if row.item.state != ItemState::Ready || pushed {
        return Ok(view(&reg, row.item));
    }
    check_note(&note)?;
    let old = row.item.note.clone().unwrap_or_default();
    // The entry stays as matched (or as chosen) unless there was none.
    note.meeting = note.meeting.or(old.meeting.clone());
    note.meeting_title = old.meeting_title.clone();
    note.meeting_url = old.meeting_url.clone();
    if note.meeting.is_none() {
        find_meeting(api, p, &mut note)?;
    }
    let title = title
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| note.title.trim().to_owned());
    if title.is_empty() || title.chars().count() > MAX_TITLE {
        return bad(format!("the title is empty or over {MAX_TITLE} characters"));
    }
    let same = serde_json::to_value(&note).ok() == serde_json::to_value(&old).ok()
        && title == row.item.title;
    if same {
        return Ok(view(&reg, row.item));
    }
    let edited = api.inbox.edit_note(row.item.id, |item| {
        if item.steps.as_ref().is_some_and(|s| s.pushed_at.is_some()) {
            return false;
        }
        item.title = title;
        item.note = Some(note);
        true
    })?;
    let Some((changed, row)) = edited else {
        return Err(Error::NotFound(format!("no inbox item {}", row.item.id)));
    };
    if changed {
        announce(api, &reg, &row.item, false);
    }
    Ok(view(&reg, row.item))
}

/// The note item `id`, if `p` may see it and it is still open.
fn open_note(api: &Api, p: &Principal, id: Uuid) -> Result<Row> {
    let row = visible_row(api, p, id)?;
    if row.item.kind != ItemKind::MeetingNote {
        return bad("only a meeting note is pushed or processed");
    }
    if row.item.state != ItemState::Ready {
        return Err(not_open(&row.item));
    }
    Ok(row)
}

/// A note with both steps ticked is done.
fn done_if_both(api: &Api, p: &Principal, row: Row) -> Result<InboxItem> {
    let both = row
        .item
        .steps
        .as_ref()
        .is_some_and(|s| s.pushed_at.is_some() && s.processed_at.is_some());
    let id = row.item.id;
    if both {
        api.inbox
            .transition(id, &[ItemState::Ready], ItemState::Done, &p.name)?;
    }
    let item = visible_row(api, p, id)?.item;
    announce(api, &api.registry(), &item, false);
    Ok(view(&api.registry(), item))
}

/// Push to Notion: the note's summary goes under "AI Summary" on the
/// Notion entry it matched (or the one chosen), or becomes the body of a
/// new entry for a meeting Notion doesn't have. Pushing again reports the
/// first push.
pub async fn push_note(
    api: &Arc<Api>,
    p: &Principal,
    id: Uuid,
    req: PushNoteRequest,
) -> Result<InboxItem> {
    p.require(&Scope::InboxReview)?;
    let (a, p_) = (api.clone(), p.clone());
    let row = db::blocking(move || open_note(&a, &p_, id)).await?;
    if row
        .item
        .steps
        .as_ref()
        .is_some_and(|s| s.pushed_at.is_some())
    {
        return Ok(view(&api.registry(), row.item));
    }
    let mut note = row.item.note.clone().unwrap_or_default();
    let summary = note.summary.trim().to_owned();
    if summary.is_empty() {
        return bad("the note has no summary yet: write or generate it in OpenWhispr first");
    }
    let key = format!("inbox:{id}:push");
    let written = match (req.create, req.meeting) {
        (Some(_), Some(_)) => return bad("give `meeting` or `create`, not both"),
        (Some(mut c), None) => {
            match parse_database_ref(&c.calendar) {
                Some(cal) if cal.connector == atrium_notion::client::CONNECTOR_ID => {}
                Some(_) => return bad("the summary goes to Notion: choose a Notion calendar"),
                None => {
                    return bad(
                        "give `create.calendar`: a Notion calendar ref from calendar.status",
                    );
                }
            }
            if c.title.trim().is_empty() {
                c.title = note.title.clone();
            }
            if c.start.is_none()
                && c.date.is_none()
                && let Some(start) = note.started_at
            {
                let minutes = i64::from(note.minutes.unwrap_or(NOTE_MINUTES).max(1));
                c.start = Some(start.fixed_offset());
                c.end = Some((start + chrono::Duration::minutes(minutes)).fixed_offset());
            }
            c.body = Some(format!("## {SUMMARY_HEADING}\n\n{summary}"));
            c.idempotency_key = Some(key);
            super::meetings::create_meeting(api, p, c).await?
        }
        (None, chosen) => {
            let target = match chosen.or_else(|| note.meeting.clone()) {
                Some(r) => r,
                None => {
                    let (a, p_, mut n) = (api.clone(), p.clone(), note.clone());
                    db::blocking(move || find_meeting(&a, &p_, &mut n).map(|()| n.meeting))
                        .await?
                        .ok_or_else(|| {
                            Error::Conflict(
                                "no Notion entry matches this note: choose one, or add it to Notion".into(),
                            )
                        })?
                }
            };
            super::meetings::add_section(api, p, &target, SUMMARY_HEADING, &summary, &key).await?
        }
    };
    if written.status == WriteStatus::Failed {
        return Err(Error::Conflict(format!(
            "Notion refused it: {}",
            written.error.unwrap_or_else(|| "no reason given".into())
        )));
    }
    if let Some(m) = &written.meeting {
        note.meeting = Some(m.meeting_ref.clone());
        note.meeting_title = Some(m.title.clone());
        note.meeting_url = m.url.clone();
    }
    let (a, p_) = (api.clone(), p.clone());
    let row = db::blocking(move || -> Result<Row> {
        let edited = a.inbox.edit_note(id, |item| {
            let steps = item.steps.get_or_insert_with(NoteSteps::default);
            if steps.pushed_at.is_some() {
                return false;
            }
            steps.pushed_at = Some(Utc::now());
            steps.pushed_to = note.meeting_url.clone();
            item.note = Some(note);
            true
        })?;
        edited
            .map(|(_, row)| row)
            .ok_or_else(|| Error::NotFound(format!("no inbox item {id}")))
    })
    .await?;
    tracing::info!(item = %id, by = %p.name, outbox_id = written.outbox_id, "meeting note pushed");
    let (a, p_) = (api.clone(), p_);
    db::blocking(move || done_if_both(&a, &p_, row)).await
}

/// Process: the T3 thread an agent reads the note in, as `inbox.handoff`
/// records it for a suggestion. The note stays in the Inbox, being
/// processed, until the agent completes or returns it. A note processed
/// before is processed again; a done one comes back to the Inbox for it.
pub fn process_note(
    api: &Api,
    p: &Principal,
    id: Uuid,
    req: InboxHandoffRequest,
) -> Result<InboxItem> {
    p.require(&Scope::InboxReview)?;
    if visible_row(api, p, id)?.item.kind != ItemKind::MeetingNote {
        return bad("only a meeting note is pushed or processed");
    }
    handoff(api, p, id, req)
}

/// The agent processing a note is done: processed, with the items it added
/// counted; done if it was pushed too.
fn note_processed(api: &Api, p: &Principal, row: Row) -> Result<InboxDecision> {
    let id = row.item.id;
    let Some(since) = row.item.steps.as_ref().and_then(|s| s.processing_since) else {
        return Err(
            if row
                .item
                .steps
                .as_ref()
                .is_some_and(|s| s.processed_at.is_some())
            {
                Error::Conflict("the note is processed already".into())
            } else {
                Error::Conflict("the note is not being processed".into())
            },
        );
    };
    let made = api.inbox.made_since(&row.item.source_key, since)?;
    let edited = api.inbox.edit_note(id, |item| {
        let Some(steps) = item.steps.as_mut().filter(|s| s.processing_since.is_some()) else {
            return false;
        };
        steps.processing_since = None;
        steps.processed_at = Some(Utc::now());
        steps.made = made;
        true
    })?;
    let Some((true, row)) = edited else {
        return Err(Error::Conflict("the note is not being processed".into()));
    };
    tracing::info!(item = %id, by = %p.name, made, "meeting note processed");
    let item = done_if_both(api, p, row)?;
    Ok(InboxDecision {
        item,
        write: AcceptResponse {
            status: WriteStatus::Sent,
            url: None,
            error: None,
        },
        outbox_id: None,
    })
}

// ---- The Skipped log ----

pub fn skipped(api: &Api, p: &Principal, q: SkippedQuery) -> Result<Vec<SkippedEmail>> {
    p.require(&Scope::InboxRead)?;
    let days = q.days.unwrap_or(1).clamp(1, SKIPPED_DAYS);
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT);
    Ok(api
        .inbox
        .skipped(Utc::now() - chrono::Duration::days(days), limit)?)
}

pub fn skip(api: &Api, p: &Principal, req: SkipEmailRequest) -> Result<SkippedEmail> {
    p.require(&Scope::InboxAdd)?;
    if req.account.trim().is_empty() || req.message_id.trim().is_empty() {
        return bad("give the email's `account` and `message_id`");
    }
    if req.reason.trim().is_empty() {
        return bad("say why it was skipped (`reason`)");
    }
    let too_long = |s: &Option<String>| s.as_ref().is_some_and(|s| s.chars().count() > MAX_TITLE);
    if too_long(&req.subject) || too_long(&req.from) || req.reason.chars().count() > MAX_TITLE {
        return bad(format!("a field is over {MAX_TITLE} characters"));
    }
    Ok(api.inbox.skip(&req)?)
}

/// Makes an item from a skipped email: a task named after its subject, for
/// the user to edit and accept. Promotions are kept as corrections for the
/// classifier.
pub fn promote(api: &Api, p: &Principal, id: i64) -> Result<InboxItem> {
    p.require(&Scope::InboxReview)?;
    let reg = api.registry();
    let email = api
        .inbox
        .skipped_one(id)?
        .ok_or_else(|| Error::NotFound(format!("no skipped email {id}")))?;
    if let Some(item) = email.promoted {
        return get(api, p, item);
    }
    let title = match (&email.subject, &email.from) {
        (Some(s), _) if !s.trim().is_empty() => format!("Follow up: {}", s.trim()),
        (_, Some(f)) => format!("Follow up on the email from {f}"),
        _ => "Follow up on an email".into(),
    };
    let source = Origin::Email {
        message_id: email.message_id.clone(),
        account: Some(email.account.clone()),
        thread_id: email.thread_id.clone(),
        from: email.from.clone(),
        subject: email.subject.clone(),
        excerpt: None,
        link: None,
    };
    let item_id = Uuid::new_v4();
    let item = InboxItem {
        id: item_id,
        kind: ItemKind::Suggestion,
        title: title.clone(),
        action: Some(Action::CreateTask(TaskDraft {
            title: title.chars().take(MAX_TITLE).collect(),
            ..TaskDraft::default()
        })),
        note: None,
        source_key: source_key(item_id, &source),
        source,
        guesses: Vec::new(),
        state: ItemState::Ready,
        snoozed_until: None,
        steps: None,
        handoff: None,
        returned: None,
        account: None,
        added_by: p.name.clone(),
        created_at: Utc::now(),
        decided_at: None,
        decided_by: None,
        result: None,
        feedback: None,
    };
    let key = format!("skipped:{id}");
    let row = insert(api, &reg, item, Some(&key), &GuessMeta::default())?;
    api.inbox.promoted(id, row.item.id)?;
    tracing::info!(skipped = id, item = %row.item.id, by = %p.name, "skipped email promoted");
    Ok(view(&reg, row.item))
}

/// Announces items whose snooze ended, and forgets old skipped email.
pub async fn wake(api: Arc<Api>) {
    let mut last = Utc::now();
    loop {
        tokio::time::sleep(WAKE_EVERY).await;
        let now = Utc::now();
        let (store, after) = (api.inbox.clone(), last);
        match db::blocking(move || -> anyhow::Result<Vec<InboxItem>> {
            store.forget_skipped(now - chrono::Duration::days(SKIPPED_DAYS))?;
            store.woken(after, now)
        })
        .await
        {
            Ok(items) => {
                let reg = api.registry();
                for item in &items {
                    announce(&api, &reg, item, false);
                }
                last = now;
            }
            Err(e) => tracing::warn!(error = %e, "inbox wake-up check failed"),
        }
    }
}
