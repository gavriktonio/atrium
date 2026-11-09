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

use atrium_core::api::TaskItem;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::views::{ViewData, ViewKey};
use crate::writes::Write;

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

    /// The views that show tasks of a database: Today, the projects list,
    /// and the project the database belongs to.
    pub fn views_for_database(&self, db_ref: &str) -> Vec<ViewKey> {
        let inner = self.lock();
        let mut keys = vec![ViewKey::Today, ViewKey::Projects];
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
                    .iter_mut()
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

    /// Drops a suggestion that was accepted or dismissed.
    pub fn forget_suggestion(&self, id: Uuid) -> bool {
        let cached = {
            let mut inner = self.lock();
            let Some(c) = inner.views.get_mut(&ViewKey::Inbox) else {
                return false;
            };
            let ViewData::Inbox(inbox) = &mut c.data else {
                return false;
            };
            let before = inbox.suggestions.len();
            inbox.suggestions.retain(|s| s.id != id);
            if inbox.suggestions.len() == before {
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
    }
}

/// Shows a pending write in a view, as the hub will have it once written.
fn apply(data: &mut ViewData, write: &Write) {
    match write {
        Write::UpdateTask { task_ref, change } => {
            for t in data
                .tasks_mut()
                .iter_mut()
                .filter(|t| &t.task_ref == task_ref)
            {
                if let Some(title) = &change.title {
                    t.title = title.clone();
                }
                if let Some(s) = &change.status {
                    t.status = Some(s.clone());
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
            }
        }
        Write::Accept { suggestion, .. } | Write::Dismiss { suggestion } => match data {
            ViewData::Inbox(inbox) => inbox.suggestions.retain(|s| s.id != *suggestion),
            ViewData::Today(today) => today.inbox = today.inbox.saturating_sub(1),
            _ => {}
        },
        Write::Capture { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::tests::task;
    use crate::views::{InboxView, TodayView};
    use atrium_core::api::UpdateTaskRequest;
    use atrium_core::model::TaskStatus;

    fn today(tasks: Vec<TaskItem>) -> ViewData {
        ViewData::Today(TodayView {
            date: "2026-11-09".parse().unwrap(),
            timezone: "UTC".into(),
            me: Some("me".into()),
            tasks,
            inbox: 2,
            note: None,
        })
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

    fn tasks_of(v: &View) -> &[TaskItem] {
        v.data.as_ref().unwrap().tasks()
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
    fn written_tasks_replace_cached_ones_everywhere() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.put(&ViewKey::Today, today(vec![task("a", None, None)]));
        store.put(
            &ViewKey::Inbox,
            ViewData::Inbox(InboxView {
                suggestions: vec![],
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
