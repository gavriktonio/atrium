//! The dashboard's cache: the hub's last answer for each view, one JSON file
//! each, plus the user's writes that the hub has not confirmed yet.
//!
//! The cache keeps the hub's answers as they were. Pending writes are applied
//! on top whenever a view is read, so the screen shows a change at once, a
//! refresh that arrives before the write is done does not undo it, and a
//! write that fails is reverted by dropping it.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use atrium_core::api::{
    CreateMeetingRequest, CreateTaskRequest, MeetingItem, TaskItem, TaskLink, UpdateMeetingRequest,
    parse_database_ref,
};
use atrium_core::model::TaskStatus;
use chrono::{DateTime, FixedOffset, NaiveDate, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::views::{ViewData, ViewKey, is_open, sort_meetings};
use crate::writes::{Write, new_meeting_ref, new_task_ref};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cached {
    pub data: ViewData,
    pub synced_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingState {
    /// Being sent to the hub.
    Sending,
    /// The hub is unreachable: in the local queue.
    Waiting,
    /// The hub has it and is retrying the write to Notion.
    Saving,
}

#[derive(Debug, Clone)]
pub struct Pending {
    pub id: Uuid,
    pub write: Write,
    pub state: PendingState,
    /// The hub's outbox entry, while [`PendingState::Saving`].
    pub outbox_id: Option<i64>,
}

/// A view as the UI gets it: the cached answer with pending writes applied.
#[derive(Debug, Clone, Serialize)]
pub struct View {
    pub key: ViewKey,
    /// None until the view has been fetched once.
    pub data: Option<ViewData>,
    pub synced_at: Option<DateTime<Utc>>,
    /// Writes not confirmed yet, for the "Saving" and "Waiting" marks.
    pub pending: Vec<Mark>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Mark {
    pub id: Uuid,
    /// A task ref or a suggestion id.
    pub target: String,
    pub state: PendingState,
    /// For a quick add: the text, since it has no suggestion yet.
    pub text: Option<String>,
}

pub struct Store {
    dir: PathBuf,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    views: HashMap<ViewKey, Cached>,
    pending: Vec<Pending>,
}

impl Store {
    /// Opens the cache folder and reads every view in it. Unreadable files
    /// (e.g. from an older version) are ignored and fetched again.
    pub fn open(dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let mut views = HashMap::new();
        for entry in std::fs::read_dir(dir)?.filter_map(|e| e.ok()) {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let read = std::fs::read(&path)
                .ok()
                .and_then(|b| serde_json::from_slice::<Cached>(&b).ok());
            match read {
                Some(c) => {
                    views.insert(key_of(&c.data), c);
                }
                None => tracing::debug!(path = %path.display(), "skipped a cached view"),
            }
        }
        Ok(Self {
            dir: dir.to_owned(),
            inner: Mutex::new(Inner {
                views,
                pending: Vec::new(),
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().expect("store lock")
    }

    fn save(&self, key: &ViewKey, cached: &Cached) {
        let path = self.dir.join(key.file_name());
        let tmp = path.with_extension("tmp");
        let res = serde_json::to_vec(cached)
            .map_err(io::Error::other)
            .and_then(|b| std::fs::write(&tmp, b))
            .and_then(|()| std::fs::rename(&tmp, &path));
        if let Err(e) = res {
            tracing::warn!(view = key.name(), error = %e, "cannot cache the view");
        }
    }

    pub fn view(&self, key: &ViewKey) -> View {
        let inner = self.lock();
        let cached = inner.views.get(key);
        let data = cached.map(|c| {
            let mut data = c.data.clone();
            for p in &inner.pending {
                apply(&mut data, &p.write);
            }
            data
        });
        View {
            key: key.clone(),
            data,
            synced_at: cached.map(|c| c.synced_at),
            pending: inner
                .pending
                .iter()
                .map(|p| Mark {
                    id: p.id,
                    target: p.write.target(),
                    state: p.state,
                    text: match &p.write {
                        Write::Capture { capture, .. } => Some(capture.selection.clone()),
                        _ => None,
                    },
                })
                .collect(),
        }
    }

    /// The views in the cache.
    pub fn keys(&self) -> Vec<ViewKey> {
        self.lock().views.keys().cloned().collect()
    }

    /// Stores a fresh answer. True when it differs from the cached one.
    pub fn put(&self, key: &ViewKey, data: ViewData) -> bool {
        let cached = Cached {
            data,
            synced_at: Utc::now(),
        };
        let changed = {
            let mut inner = self.lock();
            let same = inner.views.get(key).is_some_and(|old| {
                serde_json::to_value(&old.data).ok() == serde_json::to_value(&cached.data).ok()
            });
            inner.views.insert(key.clone(), cached.clone());
            !same
        };
        self.save(key, &cached);
        changed
    }

    /// The hub's date, from the last Today.
    pub fn date(&self) -> Option<NaiveDate> {
        match &self.lock().views.get(&ViewKey::Today)?.data {
            ViewData::Today(t) => Some(t.date),
            _ => None,
        }
    }

    pub fn project_name(&self, id: &str) -> Option<String> {
        match &self.lock().views.get(&ViewKey::Projects)?.data {
            ViewData::Projects(p) => p
                .directory
                .projects
                .iter()
                .find(|p| p.id == id)
                .map(|p| p.name.clone()),
            _ => None,
        }
    }

    /// The views that show tasks of a database: Today, every task, the
    /// projects list, and the project the database belongs to. Review is
    /// refreshed when it is opened and on reconnect, not per sync pass.
    pub fn views_for_database(&self, db_ref: &str) -> Vec<ViewKey> {
        let inner = self.lock();
        let mut keys = vec![ViewKey::Today, ViewKey::Tasks, ViewKey::Projects];
        if let Some(Cached {
            data: ViewData::Projects(p),
            ..
        }) = inner.views.get(&ViewKey::Projects)
        {
            for db in p.directory.databases.iter().filter(|d| d.db_ref == db_ref) {
                if let Some(project) = &db.project {
                    keys.push(ViewKey::Project(project.clone()));
                }
            }
        }
        keys.retain(|k| inner.views.contains_key(k));
        keys
    }

    /// Makes a written project change part of the cached views, so they do
    /// not show the old state until their next fetch.
    pub fn keep_project_change(&self, write: &Write) {
        if !matches!(write, Write::UpdateProject { .. }) {
            return;
        }
        let touched: Vec<(ViewKey, Cached)> = {
            let mut inner = self.lock();
            inner
                .views
                .iter_mut()
                .filter(|(k, _)| matches!(k, ViewKey::Projects))
                .map(|(key, cached)| {
                    apply(&mut cached.data, write);
                    (key.clone(), cached.clone())
                })
                .collect()
        };
        for (key, cached) in &touched {
            self.save(key, cached);
        }
    }

    /// Replaces a task wherever it is cached; the views it was in.
    pub fn replace_task(&self, item: &TaskItem) -> Vec<ViewKey> {
        let mut touched = Vec::new();
        {
            let mut inner = self.lock();
            for (key, cached) in inner.views.iter_mut() {
                let mut hit = false;
                for t in cached
                    .data
                    .tasks_mut()
                    .into_iter()
                    .filter(|t| t.task_ref == item.task_ref)
                {
                    *t = item.clone();
                    hit = true;
                }
                if hit {
                    touched.push((key.clone(), cached.clone()));
                }
            }
        }
        for (key, cached) in &touched {
            self.save(key, cached);
        }
        touched.into_iter().map(|(k, _)| k).collect()
    }

    /// Drops a task the hub deleted from every view; the views it was in.
    pub fn remove_task(&self, task_ref: &str) -> Vec<ViewKey> {
        let mut touched = Vec::new();
        {
            let mut inner = self.lock();
            for (key, cached) in inner.views.iter_mut() {
                if cached.data.drop_task(task_ref) {
                    touched.push((key.clone(), cached.clone()));
                }
            }
        }
        for (key, cached) in &touched {
            self.save(key, cached);
        }
        touched.into_iter().map(|(k, _)| k).collect()
    }

    /// Adds a task the hub just created to the views that list it: every
    /// task, and its project's page. The views it was added to.
    pub fn insert_task(&self, item: &TaskItem) -> Vec<ViewKey> {
        let mut touched = Vec::new();
        {
            let mut inner = self.lock();
            let project = item.project.clone().map(ViewKey::Project);
            for (key, cached) in inner.views.iter_mut() {
                let list = match (&mut cached.data, key) {
                    (ViewData::Tasks(v), _) => &mut v.tasks,
                    (ViewData::Project(v), k) if Some(k) == project.as_ref() => &mut v.tasks,
                    _ => continue,
                };
                if !is_open(item) || list.iter().any(|t| t.task_ref == item.task_ref) {
                    continue;
                }
                list.insert(0, item.clone());
                touched.push((key.clone(), cached.clone()));
            }
        }
        for (key, cached) in &touched {
            self.save(key, cached);
        }
        touched.into_iter().map(|(k, _)| k).collect()
    }

    /// Drops an inbox item that was decided or handed off.
    pub fn forget_item(&self, id: Uuid) -> bool {
        let cached = {
            let mut inner = self.lock();
            let Some(c) = inner.views.get_mut(&ViewKey::Inbox) else {
                return false;
            };
            let ViewData::Inbox(inbox) = &mut c.data else {
                return false;
            };
            let before = inbox.items.len();
            inbox.items.retain(|s| s.id != id);
            if inbox.items.len() == before {
                return false;
            }
            c.clone()
        };
        self.save(&ViewKey::Inbox, &cached);
        true
    }

    pub fn add_pending(&self, p: Pending) {
        let mut inner = self.lock();
        inner.pending.retain(|old| old.id != p.id);
        inner.pending.push(p);
    }

    pub fn pending(&self, id: Uuid) -> Option<Pending> {
        self.lock().pending.iter().find(|p| p.id == id).cloned()
    }

    pub fn set_state(&self, id: Uuid, state: PendingState, outbox_id: Option<i64>) {
        if let Some(p) = self.lock().pending.iter_mut().find(|p| p.id == id) {
            p.state = state;
            p.outbox_id = outbox_id;
        }
    }

    pub fn remove_pending(&self, id: Uuid) -> Option<Pending> {
        let mut inner = self.lock();
        let i = inner.pending.iter().position(|p| p.id == id)?;
        Some(inner.pending.remove(i))
    }

    /// The pending write the hub knows as this outbox entry.
    pub fn pending_for_outbox(&self, outbox_id: i64) -> Option<Uuid> {
        self.lock()
            .pending
            .iter()
            .find(|p| p.outbox_id == Some(outbox_id))
            .map(|p| p.id)
    }
}

fn key_of(data: &ViewData) -> ViewKey {
    match data {
        ViewData::Today(_) => ViewKey::Today,
        ViewData::Inbox(_) => ViewKey::Inbox,
        ViewData::Projects(_) => ViewKey::Projects,
        ViewData::Project(p) => ViewKey::Project(p.project.clone()),
        ViewData::Calendar(c) => c.month.map_or(ViewKey::Calendar, ViewKey::Month),
        ViewData::Tasks(_) => ViewKey::Tasks,
        ViewData::Review(_) => ViewKey::Review,
    }
}

/// What a new task will look like, until the hub answers.
fn task_placeholder(req: &CreateTaskRequest) -> TaskItem {
    TaskItem {
        task_ref: new_task_ref(req.idempotency_key.as_deref().unwrap_or_default()),
        key: None,
        title: req.title.clone(),
        status: Some(
            req.status
                .clone()
                .unwrap_or(atrium_core::model::TaskStatus::Todo),
        ),
        status_option: req.status_option.clone(),
        priority: req.priority,
        due: req.due,
        project: req.project.clone(),
        assignees: req.assignees.clone(),
        account: req
            .database
            .as_deref()
            .and_then(parse_database_ref)
            .map(|c| c.account)
            .unwrap_or_default(),
        writable: false,
        url: None,
        updated_at: Utc::now(),
        properties: Default::default(),
        thread: None,
        size: req.size,
        parent: req.parent.as_deref().map(|r| link(r, &HashMap::new())),
        subtasks: Vec::new(),
        progress: None,
        next: None,
        blocked_by: req
            .blocked_by
            .iter()
            .map(|r| link(r, &HashMap::new()))
            .collect(),
        blocking: req
            .blocking
            .iter()
            .map(|r| link(r, &HashMap::new()))
            .collect(),
        // Whether the blockers are open comes with the hub's answer.
        blocked: !req.blocked_by.is_empty(),
    }
}

/// Whether a blocker link still blocks, as far as this device knows: one
/// it has not read yet counts as open.
fn blocks(l: &TaskLink) -> bool {
    !matches!(l.status, Some(TaskStatus::Done | TaskStatus::Cancelled))
}

/// A task another one names, until the hub answers with the full link.
fn link(task_ref: &str, titles: &HashMap<String, String>) -> TaskLink {
    TaskLink {
        task_ref: task_ref.to_owned(),
        key: None,
        title: titles.get(task_ref).cloned().unwrap_or_default(),
        status: None,
        size: None,
        due: None,
        progress: None,
    }
}

fn midnight(d: NaiveDate) -> DateTime<Utc> {
    d.and_hms_opt(0, 0, 0).expect("midnight").and_utc()
}

/// The days a timed entry covers, in the offset it was given in.
fn timed_days(start: DateTime<FixedOffset>, end: DateTime<Utc>) -> (NaiveDate, NaiveDate) {
    let first = start.date_naive();
    let last = (end - TimeDelta::nanoseconds(1))
        .with_timezone(start.offset())
        .date_naive();
    (first, last.max(first))
}

/// What a new entry will look like, until the hub answers.
fn placeholder(req: &CreateMeetingRequest) -> Option<MeetingItem> {
    let (start, end, all_day, first, last) = match (req.start, req.date) {
        (Some(s), _) => {
            let e = req
                .end
                .map_or(s.to_utc() + TimeDelta::hours(1), |e| e.to_utc());
            let (first, last) = timed_days(s, e);
            (s.to_utc(), e, false, first, last)
        }
        (None, Some(d)) => {
            let l = req.end_date.unwrap_or(d).max(d);
            (midnight(d), midnight(l + TimeDelta::days(1)), true, d, l)
        }
        (None, None) => return None,
    };
    Some(MeetingItem {
        meeting_ref: new_meeting_ref(req.idempotency_key.as_deref().unwrap_or_default()),
        title: req.title.clone(),
        start,
        end,
        all_day,
        start_date: first,
        end_date: last,
        kind: req.kind,
        project: req.project.clone(),
        attendees: req.attendees.clone(),
        location: req.location.clone(),
        account: parse_database_ref(&req.calendar)
            .map(|c| c.account)
            .unwrap_or_default(),
        calendar: req.calendar.clone(),
        calendar_name: None,
        writable: false,
        repeats: false,
        series: None,
        url: None,
        updated_at: start,
    })
}

/// Applies a pending change to an entry, as the hub will have it.
fn change_meeting(m: &mut MeetingItem, c: &UpdateMeetingRequest) {
    if let Some(t) = &c.title {
        m.title = t.clone();
    }
    if let Some(k) = c.kind {
        m.kind = Some(k);
    }
    if c.clear_project {
        m.project = None;
    } else if let Some(p) = &c.project {
        m.project = Some(p.clone());
    }
    if c.clear_location {
        m.location = None;
    } else if let Some(l) = &c.location {
        m.location = Some(l.clone());
    }
    if let Some(a) = &c.attendees {
        m.attendees = a.clone();
    }
    if let Some(s) = c.start {
        let length = if m.all_day {
            TimeDelta::hours(1)
        } else {
            m.end - m.start
        };
        let e = c.end.map_or(s.to_utc() + length, |e| e.to_utc());
        (m.start, m.end, m.all_day) = (s.to_utc(), e, false);
        (m.start_date, m.end_date) = timed_days(s, e);
    } else if let Some(d) = c.date {
        let days = if m.all_day {
            (m.end_date - m.start_date).num_days()
        } else {
            0
        };
        let l = c.end_date.unwrap_or(d + TimeDelta::days(days)).max(d);
        (m.start, m.end, m.all_day) = (midnight(d), midnight(l + TimeDelta::days(1)), true);
        (m.start_date, m.end_date) = (d, l);
    } else if let Some(e) = c.end.filter(|_| !m.all_day) {
        m.end = e.to_utc();
        m.end_date = timed_days(m.start.with_timezone(e.offset()), m.end).1;
    } else if let Some(l) = c.end_date.filter(|_| m.all_day) {
        m.end = midnight(l + TimeDelta::days(1));
        m.end_date = l;
    }
}

/// Shows a pending write in a view, as the hub will have it once written.
fn apply(data: &mut ViewData, write: &Write) {
    match write {
        Write::UpdateTask { task_ref, change } => {
            // The titles and statuses of the tasks it names, as far as this
            // view knows them.
            let names =
                change.parent.is_some() || change.subtasks.is_some() || change.blocked_by.is_some();
            let (titles, statuses): (HashMap<String, String>, HashMap<String, TaskStatus>) =
                if names {
                    let ts = data.tasks();
                    (
                        ts.iter()
                            .map(|t| (t.task_ref.clone(), t.title.clone()))
                            .collect(),
                        ts.iter()
                            .filter_map(|t| t.status.clone().map(|s| (t.task_ref.clone(), s)))
                            .collect(),
                    )
                } else {
                    (HashMap::new(), HashMap::new())
                };
            for t in data
                .tasks_mut()
                .into_iter()
                .filter(|t| &t.task_ref == task_ref)
            {
                if let Some(title) = &change.title {
                    t.title = title.clone();
                }
                if let Some(s) = &change.status {
                    t.status = Some(s.clone());
                    t.status_option = None;
                }
                if let Some(o) = &change.status_option {
                    // What it means canonically comes with the hub's answer.
                    t.status_option = Some(o.clone());
                }
                for (name, value) in &change.properties {
                    t.properties.insert(name.clone(), value.clone());
                }
                if let Some(p) = change.priority {
                    t.priority = Some(p);
                }
                if change.clear_due {
                    t.due = None;
                } else if let Some(d) = change.due {
                    t.due = Some(d);
                }
                if let Some(a) = &change.assignees {
                    t.assignees = a.clone();
                }
                if let Some(p) = &change.project {
                    t.project = Some(p.clone());
                }
                if let Some(s) = change.size {
                    t.size = s;
                }
                if let Some(p) = &change.parent {
                    t.parent = p.as_deref().map(|r| link(r, &titles));
                }
                if let Some(order) = &change.subtasks {
                    // Progress and the next subtask come with the hub's answer.
                    let mut had = std::mem::take(&mut t.subtasks);
                    t.subtasks = order
                        .iter()
                        .map(|r| match had.iter().position(|l| &l.task_ref == r) {
                            Some(i) => had.remove(i),
                            None => link(r, &titles),
                        })
                        .collect();
                }
                if let Some(list) = &change.blocked_by {
                    let mut had = std::mem::take(&mut t.blocked_by);
                    t.blocked_by = list
                        .iter()
                        .map(|r| match had.iter().position(|l| &l.task_ref == r) {
                            Some(i) => had.remove(i),
                            None => TaskLink {
                                status: statuses.get(r).cloned(),
                                ..link(r, &titles)
                            },
                        })
                        .collect();
                    t.blocked = t.blocked_by.iter().any(blocks);
                }
            }
            // Finishing or reopening it frees or blocks the tasks it holds up.
            if let Some(s) = &change.status {
                for t in data.tasks_mut() {
                    let mut named = false;
                    for l in t.blocked_by.iter_mut().filter(|l| &l.task_ref == task_ref) {
                        l.status = Some(s.clone());
                        named = true;
                    }
                    if named {
                        t.blocked = t.blocked_by.iter().any(blocks);
                    }
                }
            }
        }
        Write::DeleteTask { task_ref, .. } => {
            data.drop_task(task_ref);
        }
        Write::Accept { suggestion: id, .. }
        | Write::AcceptItem { item: id, .. }
        | Write::Dismiss { suggestion: id } => match data {
            ViewData::Inbox(inbox) => inbox.items.retain(|s| s.id != *id),
            ViewData::Today(today) => today.inbox = today.inbox.saturating_sub(1),
            _ => {}
        },
        Write::Snooze { item, until } => match data {
            ViewData::Inbox(inbox) => {
                if let Some(i) = inbox.items.iter_mut().find(|i| i.id == *item) {
                    i.snoozed_until = until.map(|t| t.with_timezone(&Utc));
                }
            }
            ViewData::Today(today) if until.is_some() => {
                today.inbox = today.inbox.saturating_sub(1);
            }
            _ => {}
        },
        Write::CreateTask { request } => {
            // The tasks it is made to block wait for it at once.
            if !request.blocking.is_empty() {
                let me = TaskLink {
                    status: Some(request.status.clone().unwrap_or(TaskStatus::Todo)),
                    title: request.title.clone(),
                    ..link(
                        &new_task_ref(request.idempotency_key.as_deref().unwrap_or_default()),
                        &HashMap::new(),
                    )
                };
                for t in data
                    .tasks_mut()
                    .into_iter()
                    .filter(|t| request.blocking.contains(&t.task_ref))
                {
                    if !t.blocked_by.iter().any(|l| l.task_ref == me.task_ref) {
                        t.blocked_by.push(me.clone());
                    }
                    t.blocked = t.blocked_by.iter().any(blocks);
                }
            }
            let list = match data {
                ViewData::Tasks(v) => &mut v.tasks,
                ViewData::Project(v) if request.project.as_ref() == Some(&v.project) => {
                    &mut v.tasks
                }
                _ => return,
            };
            let t = task_placeholder(request);
            if !list.iter().any(|x| x.task_ref == t.task_ref) {
                list.insert(0, t);
            }
        }
        Write::Capture { .. } | Write::Feedback { .. } => {}
        Write::CreateMeeting { request } => {
            if let (Some((list, from, to)), Some(m)) = (data.meetings_mut(), placeholder(request))
                && m.start_date <= to
                && m.end_date >= from
                && !list.iter().any(|x| x.meeting_ref == m.meeting_ref)
            {
                list.push(m);
                sort_meetings(list);
            }
        }
        Write::UpdateMeeting {
            meeting_ref,
            change,
        } => {
            if let Some((list, _, _)) = data.meetings_mut() {
                for m in list.iter_mut().filter(|m| &m.meeting_ref == meeting_ref) {
                    change_meeting(m, change);
                }
                sort_meetings(list);
            }
        }
        Write::DeleteMeeting { meeting_ref, .. } => {
            if let Some((list, _, _)) = data.meetings_mut() {
                list.retain(|m| &m.meeting_ref != meeting_ref);
            }
        }
        Write::UpdateProject { project, change } => {
            if let (ViewData::Projects(v), Some(archived)) = (data, change.archived) {
                for p in v.directory.projects.iter_mut().filter(|p| &p.id == project) {
                    p.archived = archived;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::tests::task;
    use crate::views::{InboxView, TodayView};
    use atrium_core::api::UpdateTaskRequest;

    fn today(tasks: Vec<TaskItem>) -> ViewData {
        ViewData::Today(TodayView {
            date: "2026-11-09".parse().unwrap(),
            timezone: "UTC".into(),
            me: Some("me".into()),
            tasks,
            inbox: 2,
            note: None,
            meetings: vec![],
            calendar: true,
        })
    }

    fn calendar(meetings: Vec<MeetingItem>) -> ViewData {
        ViewData::Calendar(crate::views::CalendarView {
            from: "2026-11-09".parse().unwrap(),
            to: "2026-11-22".parse().unwrap(),
            timezone: "Europe/Amsterdam".into(),
            meetings,
            truncated: false,
            calendars: vec![],
            available: true,
            month: None,
        })
    }

    fn standup() -> MeetingItem {
        MeetingItem {
            meeting_ref: "notion:work:cal:a".into(),
            title: "Standup".into(),
            start: "2026-11-10T09:00:00Z".parse().unwrap(),
            end: "2026-11-10T09:15:00Z".parse().unwrap(),
            all_day: false,
            start_date: "2026-11-10".parse().unwrap(),
            end_date: "2026-11-10".parse().unwrap(),
            kind: None,
            project: None,
            attendees: vec![],
            location: Some("Room 1".into()),
            account: "work".into(),
            calendar: "notion:work:cal".into(),
            calendar_name: Some("TRL Calendar".into()),
            writable: true,
            repeats: false,
            series: None,
            url: None,
            updated_at: "2026-11-01T00:00:00Z".parse().unwrap(),
        }
    }

    fn meetings_of(v: &View) -> Vec<MeetingItem> {
        match v.data.as_ref().unwrap() {
            ViewData::Calendar(c) => c.meetings.clone(),
            _ => panic!("not the calendar"),
        }
    }

    #[test]
    fn pending_calendar_writes_show_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.put(&ViewKey::Calendar, calendar(vec![standup()]));
        let pend = |id: u128, write: Write| {
            store.add_pending(Pending {
                id: Uuid::from_u128(id),
                write,
                state: PendingState::Sending,
                outbox_id: None,
            })
        };
        pend(
            1,
            Write::CreateMeeting {
                request: CreateMeetingRequest {
                    title: "Lunch".into(),
                    calendar: "google:personal:you@example.org".into(),
                    start: Some("2026-11-10T08:00:00+01:00".parse().unwrap()),
                    idempotency_key: Some("k1".into()),
                    ..CreateMeetingRequest::default()
                },
            },
        );
        pend(
            2,
            Write::UpdateMeeting {
                meeting_ref: "notion:work:cal:a".into(),
                change: UpdateMeetingRequest {
                    start: Some("2026-11-12T10:00:00+01:00".parse().unwrap()),
                    clear_location: true,
                    ..UpdateMeetingRequest::default()
                },
            },
        );
        let m = meetings_of(&store.view(&ViewKey::Calendar));
        assert_eq!(m[0].title, "Lunch", "earliest first");
        assert_eq!(m[0].meeting_ref, "new:k1");
        assert!(!m[0].writable);
        let moved = &m[1];
        assert_eq!(moved.start_date.to_string(), "2026-11-12");
        assert_eq!(
            moved.end - moved.start,
            TimeDelta::minutes(15),
            "keeps its length"
        );
        assert_eq!(moved.location, None);

        pend(
            3,
            Write::DeleteMeeting {
                meeting_ref: "notion:work:cal:a".into(),
                idempotency_key: "k3".into(),
            },
        );
        let m = meetings_of(&store.view(&ViewKey::Calendar));
        assert_eq!(m.len(), 1);
        // Dropping the writes reverts them.
        for id in 1..=3 {
            store.remove_pending(Uuid::from_u128(id));
        }
        assert_eq!(
            meetings_of(&store.view(&ViewKey::Calendar)),
            vec![standup()]
        );
    }

    fn done(task_ref: &str) -> Write {
        Write::UpdateTask {
            task_ref: task_ref.into(),
            change: UpdateTaskRequest {
                status: Some(TaskStatus::Done),
                clear_due: true,
                ..UpdateTaskRequest::default()
            },
        }
    }

    fn tasks_of(v: &View) -> Vec<TaskItem> {
        v.data
            .as_ref()
            .unwrap()
            .tasks()
            .into_iter()
            .cloned()
            .collect()
    }

    #[test]
    fn a_new_task_shows_until_the_hub_answers_and_then_for_real() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let tasks = |t| {
            ViewData::Tasks(crate::views::TasksView {
                tasks: t,
                truncated: false,
            })
        };
        store.put(&ViewKey::Tasks, tasks(vec![task("a", None, None)]));
        store.put(&ViewKey::Today, today(vec![]));
        let id = Uuid::new_v4();
        store.add_pending(Pending {
            id,
            write: Write::CreateTask {
                request: CreateTaskRequest {
                    title: "Buy chalk".into(),
                    database: Some("notion:personal:d1".into()),
                    idempotency_key: Some("k".into()),
                    ..CreateTaskRequest::default()
                },
            },
            state: PendingState::Sending,
            outbox_id: None,
        });
        let v = tasks_of(&store.view(&ViewKey::Tasks));
        assert_eq!(
            (v[0].task_ref.as_str(), v[0].account.as_str()),
            ("new:k", "personal")
        );
        assert!(tasks_of(&store.view(&ViewKey::Today)).is_empty());
        store.remove_pending(id);
        let mut made = task("notion:personal:d1:n", None, None);
        made.project = Some("home".into());
        assert_eq!(store.insert_task(&made), vec![ViewKey::Tasks]);
        assert!(store.insert_task(&made).is_empty(), "only once");
        let v = tasks_of(&store.view(&ViewKey::Tasks));
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].task_ref, "notion:personal:d1:n");
    }

    #[test]
    fn a_new_blocker_blocks_its_tasks_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.put(&ViewKey::Today, today(vec![task("a", None, None)]));
        store.add_pending(Pending {
            id: Uuid::new_v4(),
            write: Write::CreateTask {
                request: CreateTaskRequest {
                    title: "Get the client id".into(),
                    blocking: vec!["a".into()],
                    idempotency_key: Some("k".into()),
                    ..CreateTaskRequest::default()
                },
            },
            state: PendingState::Sending,
            outbox_id: None,
        });
        let v = tasks_of(&store.view(&ViewKey::Today));
        let a = v.iter().find(|t| t.task_ref == "a").unwrap();
        assert!(a.blocked);
        assert_eq!(
            (
                a.blocked_by[0].task_ref.as_str(),
                a.blocked_by[0].title.as_str()
            ),
            ("new:k", "Get the client id")
        );
    }

    #[test]
    fn a_deleted_task_leaves_every_view_and_a_move_shows_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.put(
            &ViewKey::Tasks,
            ViewData::Tasks(crate::views::TasksView {
                tasks: vec![task("a", None, None), task("b", None, None)],
                truncated: false,
            }),
        );
        store.put(&ViewKey::Today, today(vec![task("a", None, None)]));
        let pend = |id: u128, write: Write| {
            store.add_pending(Pending {
                id: Uuid::from_u128(id),
                write,
                state: PendingState::Sending,
                outbox_id: None,
            })
        };
        pend(
            1,
            Write::DeleteTask {
                task_ref: "a".into(),
                idempotency_key: "k1".into(),
            },
        );
        pend(
            2,
            Write::UpdateTask {
                task_ref: "b".into(),
                change: UpdateTaskRequest {
                    project: Some("garden".into()),
                    ..UpdateTaskRequest::default()
                },
            },
        );
        let v = tasks_of(&store.view(&ViewKey::Tasks));
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].project.as_deref(), Some("garden"));
        assert!(tasks_of(&store.view(&ViewKey::Today)).is_empty());

        // Refused: dropping the writes brings both back as they were.
        store.remove_pending(Uuid::from_u128(1));
        store.remove_pending(Uuid::from_u128(2));
        let v = tasks_of(&store.view(&ViewKey::Tasks));
        assert_eq!(v.len(), 2);
        assert_eq!(v[1].project, None);

        // Sent: the task leaves the cache too.
        assert_eq!(store.remove_task("a").len(), 2);
        assert!(store.remove_task("a").is_empty());
        let again = Store::open(dir.path()).unwrap();
        assert_eq!(tasks_of(&again.view(&ViewKey::Tasks)).len(), 1);
    }

    #[test]
    fn views_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        assert!(store.view(&ViewKey::Today).data.is_none());
        assert!(store.put(&ViewKey::Today, today(vec![task("a", None, None)])));
        assert!(!store.put(&ViewKey::Today, today(vec![task("a", None, None)])));
        std::fs::write(dir.path().join("junk.json"), "{").unwrap();
        let again = Store::open(dir.path()).unwrap();
        assert_eq!(tasks_of(&again.view(&ViewKey::Today)).len(), 1);
        assert_eq!(
            again.date(),
            Some(NaiveDate::from_ymd_opt(2026, 11, 9).unwrap())
        );
    }

    #[test]
    fn pending_writes_show_until_dropped_and_survive_refreshes() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let mut a = task("a", Some("2026-11-09"), None);
        store.put(&ViewKey::Today, today(vec![a.clone()]));
        let id = Uuid::new_v4();
        store.add_pending(Pending {
            id,
            write: done("a"),
            state: PendingState::Sending,
            outbox_id: None,
        });
        let v = store.view(&ViewKey::Today);
        assert_eq!(tasks_of(&v)[0].status, Some(TaskStatus::Done));
        assert_eq!(tasks_of(&v)[0].due, None);
        assert_eq!(v.pending[0].target, "a");

        // A refresh with the old state does not undo the change.
        a.title = "renamed in Notion".into();
        store.put(&ViewKey::Today, today(vec![a]));
        let v = store.view(&ViewKey::Today);
        assert_eq!(tasks_of(&v)[0].status, Some(TaskStatus::Done));
        assert_eq!(tasks_of(&v)[0].title, "renamed in Notion");

        // Failed: dropping it reverts.
        store.remove_pending(id);
        let v = store.view(&ViewKey::Today);
        assert_eq!(tasks_of(&v)[0].status, Some(TaskStatus::Todo));
        assert!(v.pending.is_empty());
    }

    #[test]
    fn a_new_order_or_parent_shows_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let mut p = task("p", None, None);
        p.subtasks = ["a", "b"].map(|r| link(r, &HashMap::new())).to_vec();
        p.subtasks[0].title = "A".into();
        store.put(
            &ViewKey::Today,
            today(vec![p, task("a", None, None), task("c", None, None)]),
        );
        let pend = |r: &str, change: UpdateTaskRequest| Pending {
            id: Uuid::new_v4(),
            write: Write::UpdateTask {
                task_ref: r.into(),
                change,
            },
            state: PendingState::Sending,
            outbox_id: None,
        };
        store.add_pending(pend(
            "p",
            UpdateTaskRequest {
                subtasks: Some(vec!["c".into(), "a".into()]),
                ..Default::default()
            },
        ));
        store.add_pending(pend(
            "c",
            UpdateTaskRequest {
                parent: Some(Some("p".into())),
                size: Some(Some(atrium_core::model::TaskSize::Quick)),
                ..Default::default()
            },
        ));
        let ts = tasks_of(&store.view(&ViewKey::Today));
        let order: Vec<(&str, &str)> = ts[0]
            .subtasks
            .iter()
            .map(|l| (l.task_ref.as_str(), l.title.as_str()))
            .collect();
        assert_eq!(order, [("c", "c"), ("a", "A")]);
        let c = ts.iter().find(|t| t.task_ref == "c").unwrap();
        assert_eq!(c.parent.as_ref().map(|l| l.title.as_str()), Some("p"));
        assert_eq!(c.size, Some(atrium_core::model::TaskSize::Quick));
    }

    #[test]
    fn blockers_and_their_status_show_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.put(
            &ViewKey::Today,
            today(vec![task("license", None, None), task("build", None, None)]),
        );
        let pend = |r: &str, change: UpdateTaskRequest| Pending {
            id: Uuid::new_v4(),
            write: Write::UpdateTask {
                task_ref: r.into(),
                change,
            },
            state: PendingState::Sending,
            outbox_id: None,
        };
        store.add_pending(pend(
            "license",
            UpdateTaskRequest {
                blocked_by: Some(vec!["build".into()]),
                ..Default::default()
            },
        ));
        let license = |store: &Store| {
            tasks_of(&store.view(&ViewKey::Today))
                .into_iter()
                .find(|t| t.task_ref == "license")
                .unwrap()
        };
        let l = license(&store);
        assert!(l.blocked);
        assert_eq!(l.blocked_by[0].title, "build");
        assert_eq!(l.blocked_by[0].status, Some(TaskStatus::Todo));

        // Ticking the build frees the license.
        store.add_pending(pend(
            "build",
            UpdateTaskRequest {
                status: Some(TaskStatus::Done),
                ..Default::default()
            },
        ));
        assert!(!license(&store).blocked);
    }

    #[test]
    fn written_tasks_replace_cached_ones_everywhere() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.put(&ViewKey::Today, today(vec![task("a", None, None)]));
        store.put(
            &ViewKey::Inbox,
            ViewData::Inbox(InboxView {
                items: vec![],
                done: vec![],
            }),
        );
        let mut written = task("a", None, None);
        written.title = "new".into();
        assert_eq!(store.replace_task(&written), vec![ViewKey::Today]);
        assert!(store.replace_task(&task("b", None, None)).is_empty());
        let again = Store::open(dir.path()).unwrap();
        assert_eq!(tasks_of(&again.view(&ViewKey::Today))[0].title, "new");
    }
}
