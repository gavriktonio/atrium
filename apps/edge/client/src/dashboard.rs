//! The dashboard's logic, without UI or OS code: cached views refreshed from
//! the hub, writes shown at once and sent through the hub's outbox (or
//! queued here while it is unreachable), and the hub's live events turned
//! into refreshes of just what changed.
//!
//! The app shell owns a [`Dashboard`] and passes a [`Sink`] that forwards
//! changes to the UI as Tauri events.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use atrium_core::api::{
    CreateMeetingRequest, CreateTaskRequest, DatabaseInfo, HandoffJobState, HubEvent, MeetingBody,
    TaskBody, TaskItem, UpdateMeetingRequest, UpdateProjectRequest, UpdateTaskRequest, WriteStatus,
    database_ref, parse_task_ref,
};
use atrium_core::capture::{CaptureMethod, CapturePayload};
use atrium_core::inbox::{FeedbackRequest, ItemState};
use atrium_core::model::TaskStatus;
use atrium_core::suggestion::Action;
use chrono::{DateTime, FixedOffset, Utc};
use serde::Serialize;
use uuid::Uuid;

use crate::store::{Pending, PendingState, Store, View};
use crate::views::{self, ViewKey};
use crate::writes::{self, Outcome, QueuedWrite, Write, WriteQueue};
use crate::{ClientError, HubClient};

/// The longest wait between two attempts to reach the hub.
const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// The hub client, shared by the dashboard and the capture form. Pairing
/// replaces it while the app runs.
#[derive(Default)]
pub struct SharedClient {
    inner: RwLock<Option<(String, HubClient)>>,
}

impl SharedClient {
    pub fn new(url: Option<String>, client: Option<HubClient>) -> Self {
        Self {
            inner: RwLock::new(url.zip(client)),
        }
    }

    pub fn get(&self) -> Option<HubClient> {
        self.inner
            .read()
            .expect("client lock")
            .as_ref()
            .map(|(_, c)| c.clone())
    }

    pub fn url(&self) -> Option<String> {
        self.inner
            .read()
            .expect("client lock")
            .as_ref()
            .map(|(u, _)| u.clone())
    }

    pub fn set(&self, url: String, client: HubClient) {
        *self.inner.write().expect("client lock") = Some((url, client));
    }
}

/// Where the dashboard reports changes (the app shell emits them to the UI).
pub trait Sink: Send + Sync {
    fn views_changed(&self, keys: &[ViewKey]);
    fn write_settled(&self, settled: &Settled);
    fn connection_changed(&self, connection: &Connection);
    /// A hand-off asked of a machine changed state (ADR 0025).
    fn handoff_changed(&self, _job: i64, _machine: &str, _state: HandoffJobState, _task: &str) {}
}

/// A write is done, or failed for good.
#[derive(Debug, Clone, Serialize)]
pub struct Settled {
    pub id: Uuid,
    pub target: String,
    pub ok: bool,
    pub error: Option<String>,
    /// What a create made, when known: the new task's or entry's ref (for
    /// an Undo, which deletes or cancels it).
    pub created: Option<String>,
}

/// What the task pane shows beyond the cached task, read from the hub now:
/// its other properties, its page body and its database's properties.
#[derive(Debug, Default, Serialize)]
pub struct TaskDetails {
    pub task: Option<TaskItem>,
    pub body: Option<TaskBody>,
    pub database: Option<DatabaseInfo>,
    /// What could not be read (offline, an older hub).
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Connection {
    /// A hub URL and a token are set.
    pub configured: bool,
    pub hub_url: Option<String>,
    /// None until the first attempt.
    pub reachable: Option<bool>,
    /// The live event stream is open.
    pub live: bool,
    /// The last successful refresh.
    pub synced_at: Option<DateTime<Utc>>,
    /// Writes waiting in the local queue.
    pub queued: usize,
    /// Why the hub could not be reached.
    pub error: Option<String>,
}

pub struct Dashboard {
    hub: Arc<SharedClient>,
    store: Store,
    queue: WriteQueue,
    sink: Arc<dyn Sink>,
    /// Part of every idempotency key, e.g. `mac` or `android`.
    device: String,
    connection: Mutex<Connection>,
    /// Wakes the live loop: reconnect now (new client, app resumed).
    kick: tokio::sync::Notify,
    /// One flush at a time, so queued writes go out in order.
    flushing: tokio::sync::Mutex<()>,
    /// Writes shown but not sent yet: they go out when their Undo expires.
    held: Mutex<HashSet<Uuid>>,
}

impl Dashboard {
    pub fn new(
        hub: Arc<SharedClient>,
        store: Store,
        queue: WriteQueue,
        device: &str,
        sink: Arc<dyn Sink>,
    ) -> Self {
        // Writes queued before a restart still show on screen.
        for w in queue.list() {
            store.add_pending(Pending {
                id: w.id,
                write: w.write,
                state: PendingState::Waiting,
                outbox_id: None,
            });
        }
        let connection = Connection {
            configured: hub.get().is_some(),
            hub_url: hub.url(),
            queued: queue.len(),
            ..Connection::default()
        };
        Self {
            hub,
            store,
            queue,
            sink,
            device: device.to_owned(),
            connection: Mutex::new(connection),
            kick: tokio::sync::Notify::new(),
            flushing: tokio::sync::Mutex::new(()),
            held: Mutex::new(HashSet::new()),
        }
    }

    pub fn view(&self, key: &ViewKey) -> View {
        self.store.view(key)
    }

    /// The views in the cache.
    pub fn keys(&self) -> Vec<ViewKey> {
        self.store.keys()
    }

    pub fn connection(&self) -> Connection {
        self.connection.lock().expect("connection lock").clone()
    }

    fn update_connection(&self, change: impl FnOnce(&mut Connection)) {
        let now = {
            let mut c = self.connection.lock().expect("connection lock");
            let before = c.clone();
            change(&mut c);
            c.configured = self.hub.get().is_some();
            c.hub_url = self.hub.url();
            c.queued = self.queue.len();
            (*c != before).then(|| c.clone())
        };
        if let Some(c) = now {
            self.sink.connection_changed(&c);
        }
    }

    fn reached(&self, result: &Result<(), ClientError>) {
        match result {
            Ok(()) => self.update_connection(|c| {
                c.reachable = Some(true);
                c.synced_at = Some(Utc::now());
                c.error = None;
            }),
            Err(e) if e.is_unreachable() => self.update_connection(|c| {
                c.reachable = Some(false);
                c.live = false;
                c.error = Some(e.to_string());
            }),
            Err(_) => {}
        }
    }

    /// The hub client was set or replaced (pairing): reconnect.
    pub fn reconnect(&self) {
        self.update_connection(|c| c.reachable = None);
        self.kick.notify_one();
    }

    /// Fetches a view from the hub and caches it; tells the UI if it changed.
    pub async fn refresh(&self, key: &ViewKey) -> Result<(), String> {
        let Some(client) = self.hub.get() else {
            return Err("not connected to a hub".into());
        };
        let today = self
            .store
            .date()
            .unwrap_or_else(|| chrono::Local::now().date_naive());
        let name = match key {
            ViewKey::Project(id) => self.store.project_name(id),
            _ => None,
        };
        let res = views::fetch(&client, key, today, name.as_deref()).await;
        let res = res.map(|data| {
            if self.store.put(key, data) {
                self.sink.views_changed(std::slice::from_ref(key));
            }
        });
        self.reached(&res);
        res.map_err(|e| e.to_string())
    }

    /// Refreshes the main views and every cached one, except months more
    /// than one away from today (they are read again when shown).
    pub async fn refresh_all(&self) {
        let mut keys = vec![
            ViewKey::Today,
            ViewKey::Tasks,
            ViewKey::Inbox,
            ViewKey::Projects,
        ];
        let today = self
            .store
            .date()
            .unwrap_or_else(|| chrono::Local::now().date_naive());
        for k in self.store.keys() {
            let near = match &k {
                ViewKey::Month(m) => (*m - today).num_days().abs() <= 62,
                _ => true,
            };
            if near && !keys.contains(&k) {
                keys.push(k);
            }
        }
        for k in keys {
            if let Err(e) = self.refresh(&k).await {
                tracing::debug!(view = k.name(), error = %e, "refresh failed");
                if self.connection().reachable == Some(false) {
                    return;
                }
            }
        }
    }

    // ---- Writes ----

    fn key(&self) -> String {
        format!("app:{}:{}", self.device, Uuid::new_v4())
    }

    /// Changes a task. Shows at once; call [`Dashboard::send`] with the id.
    pub fn update_task(&self, task_ref: String, mut change: UpdateTaskRequest) -> Uuid {
        change.idempotency_key = Some(self.key());
        self.begin(Write::UpdateTask { task_ref, change })
    }

    /// Creates a task. Shows at once (as a placeholder) in every task list.
    /// Without a status it is a new to-do: every task has one.
    pub fn create_task(&self, mut request: CreateTaskRequest) -> Uuid {
        request.idempotency_key = Some(self.key());
        if request.status.is_none() && request.status_option.is_none() {
            request.status = Some(TaskStatus::Todo);
        }
        self.begin(Write::CreateTask { request })
    }

    /// Deletes a task (to Notion's trash). It leaves every view at once;
    /// hold it ([`Dashboard::hold`]) for an Undo, since the hub has no
    /// inverse.
    pub fn delete_task(&self, task_ref: String) -> Uuid {
        let idempotency_key = self.key();
        self.begin(Write::DeleteTask {
            task_ref,
            idempotency_key,
        })
    }

    /// Creates a calendar entry. Shows at once (as a placeholder).
    pub fn create_meeting(&self, mut request: CreateMeetingRequest) -> Uuid {
        request.idempotency_key = Some(self.key());
        self.begin(Write::CreateMeeting { request })
    }

    pub fn update_meeting(&self, meeting_ref: String, mut change: UpdateMeetingRequest) -> Uuid {
        change.idempotency_key = Some(self.key());
        self.begin(Write::UpdateMeeting {
            meeting_ref,
            change,
        })
    }

    pub fn delete_meeting(&self, meeting_ref: String) -> Uuid {
        let idempotency_key = self.key();
        self.begin(Write::DeleteMeeting {
            meeting_ref,
            idempotency_key,
        })
    }

    /// Archives or restores a project on the hub, for every device. The
    /// Projects view shows it at once; the other views follow the hub.
    pub fn archive_project(&self, project: String, archived: bool) -> Uuid {
        self.begin(Write::UpdateProject {
            project,
            change: UpdateProjectRequest {
                archived: Some(archived),
                ..UpdateProjectRequest::default()
            },
        })
    }

    /// Archives a project on the hub through the write queue: on disk
    /// before this answers, so it survives a quit; [`Dashboard::flush`]
    /// sends it. For handing over archives kept on the device.
    pub fn queue_archive(&self, project: String) -> std::io::Result<Uuid> {
        let id = Uuid::new_v4();
        let write = Write::UpdateProject {
            project,
            change: UpdateProjectRequest {
                archived: Some(true),
                ..UpdateProjectRequest::default()
            },
        };
        self.queue.push(&QueuedWrite::new(id, write))?;
        self.update_connection(|_| {});
        Ok(id)
    }

    /// Accepts an inbox item, with the user's edits to its action.
    /// Accepts an item, as edited (`action`) or as it is. A task the user
    /// accepts without a status is a new to-do.
    pub fn accept(&self, item: Uuid, mut action: Option<Action>) -> Uuid {
        if let Some(Action::CreateTask(d)) = &mut action
            && d.status.is_none()
            && d.status_option.is_none()
        {
            d.status = Some(TaskStatus::Todo);
        }
        self.begin(Write::AcceptItem { item, action })
    }

    pub fn dismiss(&self, item: Uuid) -> Uuid {
        self.begin(Write::Dismiss { suggestion: item })
    }

    /// Says why the user turned an item down (ADR 0034).
    pub fn feedback(&self, item: Uuid, feedback: FeedbackRequest) -> Uuid {
        self.begin(Write::Feedback { item, feedback })
    }

    /// Snoozes an inbox item until `until`, or brings it back (none).
    pub fn snooze(&self, item: Uuid, until: Option<DateTime<FixedOffset>>) -> Uuid {
        self.begin(Write::Snooze { item, until })
    }

    /// Drops an item handed off from this device, and refreshes the Inbox
    /// and Today's count.
    pub async fn handed_off(&self, item: Uuid) {
        self.store.forget_item(item);
        self.changed_everywhere();
        self.refresh_inbox().await;
    }

    /// Reads the Inbox and Today's count from the hub again.
    pub async fn refresh_inbox(&self) {
        let _ = self.refresh(&ViewKey::Inbox).await;
        let _ = self.refresh(&ViewKey::Today).await;
    }

    /// Quick add: the text becomes a capture, and the hub's suggestion
    /// shows up in the Inbox.
    pub fn quick_add(&self, text: &str, app: &str) -> Uuid {
        let client_id = Uuid::new_v4();
        let capture = CapturePayload {
            selection: text.trim().to_owned(),
            context_before: None,
            context_after: None,
            app_name: Some(app.to_owned()),
            bundle_id: None,
            window_title: None,
            url: None,
            method: CaptureMethod::Manual,
            captured_at: Utc::now(),
        };
        self.begin(Write::Capture { client_id, capture })
    }

    fn begin(&self, write: Write) -> Uuid {
        let id = Uuid::new_v4();
        self.store.add_pending(Pending {
            id,
            write,
            state: PendingState::Sending,
            outbox_id: None,
        });
        self.changed_everywhere();
        id
    }

    /// Keeps a begun write on screen without sending it, until
    /// [`Dashboard::release`] (its Undo expired) or [`Dashboard::cancel`].
    /// For writes whose inverse the hub does not offer (dismissing or
    /// accepting a suggestion). A held write is not saved to disk: if the
    /// app quits first, the write is not made.
    pub fn hold(&self, id: Uuid) {
        self.held.lock().expect("held lock").insert(id);
    }

    /// Ends the hold; true when it was still held (then send it).
    pub fn release(&self, id: Uuid) -> bool {
        self.held.lock().expect("held lock").remove(&id)
    }

    /// Takes back a held write before it is sent. False when it is gone
    /// already (sent, or never held).
    pub fn cancel(&self, id: Uuid) -> bool {
        if !self.release(id) {
            return false;
        }
        self.store.remove_pending(id);
        self.changed_everywhere();
        true
    }

    fn changed_everywhere(&self) {
        self.sink.views_changed(&self.store.keys());
    }

    /// Sends a write begun with one of the methods above. While older
    /// writes wait in the queue, it joins them so they go out in order.
    pub async fn send(&self, id: Uuid) {
        let Some(p) = self.store.pending(id) else {
            return;
        };
        let client = match self.hub.get() {
            Some(c) if self.queue.is_empty() => c,
            _ => {
                self.enqueue(QueuedWrite::new(id, p.write), None);
                self.flush().await;
                return;
            }
        };
        let outcome = writes::send(&client, &p.write).await;
        if let Outcome::Retry(e) = &outcome {
            self.enqueue(QueuedWrite::new(id, p.write), Some(e.clone()));
            self.reached(&Err(ClientError::Unreachable(e.clone())));
            return;
        }
        self.reached(&Ok(()));
        self.settle(id, &p.write, outcome).await;
    }

    fn enqueue(&self, mut w: QueuedWrite, error: Option<String>) {
        w.last_error = error;
        let id = w.id;
        if let Err(e) = self.queue.push(&w) {
            tracing::error!(error = %e, "cannot queue a write; dropping it");
            self.store.remove_pending(id);
            self.sink.write_settled(&Settled {
                id,
                target: w.write.target(),
                ok: false,
                error: Some(format!("cannot save the change on this device: {e}")),
                created: None,
            });
        } else {
            self.store.set_state(id, PendingState::Waiting, None);
        }
        self.changed_everywhere();
        self.update_connection(|_| {});
    }

    /// Applies the hub's answer to a sent write.
    async fn settle(&self, id: Uuid, write: &Write, outcome: Outcome) {
        match outcome {
            Outcome::HubQueued {
                outbox_id: Some(outbox_id),
            } => {
                self.store
                    .set_state(id, PendingState::Saving, Some(outbox_id));
                self.changed_everywhere();
                return;
            }
            Outcome::Done { task, created } => {
                if let Some(t) = task {
                    if matches!(write, Write::CreateTask { .. }) {
                        self.store.insert_task(&t);
                    } else {
                        self.store.replace_task(&t);
                    }
                }
                if let Some(item) = write.inbox_item()
                    && !matches!(write, Write::Snooze { .. })
                {
                    self.store.forget_item(item);
                }
                if let Write::DeleteTask { task_ref, .. } = write {
                    self.store.remove_task(task_ref);
                }
                self.store.keep_project_change(write);
                self.store.remove_pending(id);
                let creates = matches!(
                    write,
                    Write::CreateTask { .. } | Write::CreateMeeting { .. }
                );
                self.sink.write_settled(&Settled {
                    id,
                    target: write.target(),
                    ok: true,
                    error: None,
                    created: created.filter(|_| creates),
                });
            }
            Outcome::HubQueued { outbox_id: None } => {
                // An accept the hub retries on its own: done from here.
                if let Write::Accept { suggestion: id, .. } | Write::AcceptItem { item: id, .. } =
                    write
                {
                    self.store.forget_item(*id);
                }
                self.store.remove_pending(id);
                self.sink.write_settled(&Settled {
                    id,
                    target: write.target(),
                    ok: true,
                    error: None,
                    created: None,
                });
            }
            Outcome::Failed(error) => {
                self.store.remove_pending(id);
                self.sink.write_settled(&Settled {
                    id,
                    target: write.target(),
                    ok: false,
                    error: Some(error),
                    created: None,
                });
            }
            Outcome::Retry(_) => unreachable!("handled by the caller"),
        }
        self.changed_everywhere();
        // A new task or inbox item shows up in other views.
        if write.inbox_item().is_some() || matches!(write, Write::Capture { .. }) {
            let _ = self.refresh(&ViewKey::Inbox).await;
            let _ = self.refresh(&ViewKey::Today).await;
        }
        if matches!(write, Write::Accept { .. } | Write::AcceptItem { .. }) {
            let _ = self.refresh(&ViewKey::Tasks).await;
            self.meetings_changed().await;
        }
        if write.is_meeting() {
            self.meetings_changed().await;
        }
        // What is hidden changed everywhere.
        if matches!(write, Write::UpdateProject { .. }) {
            self.refresh_all().await;
        }
    }

    /// Sends queued writes in order, stopping when the hub is unreachable.
    pub async fn flush(&self) {
        let _guard = self.flushing.lock().await;
        let Some(client) = self.hub.get() else {
            return;
        };
        for mut w in self.queue.list() {
            self.store.add_pending(Pending {
                id: w.id,
                write: w.write.clone(),
                state: PendingState::Sending,
                outbox_id: None,
            });
            let outcome = writes::send(&client, &w.write).await;
            match outcome {
                Outcome::Retry(e) => {
                    w.attempts += 1;
                    self.enqueue(w, Some(e.clone()));
                    self.reached(&Err(ClientError::Unreachable(e)));
                    return;
                }
                Outcome::Failed(ref e) => {
                    w.last_error = Some(e.clone());
                    if let Err(err) = self.queue.set_aside(&w) {
                        tracing::warn!(error = %err, "cannot set a refused write aside");
                        let _ = self.queue.remove(w.id);
                    }
                }
                _ => {
                    let _ = self.queue.remove(w.id);
                }
            }
            self.reached(&Ok(()));
            self.settle(w.id, &w.write, outcome).await;
            self.update_connection(|_| {});
        }
    }

    // ---- Live events ----

    /// What a hub event changes.
    pub async fn handle(&self, event: HubEvent) {
        match event {
            // Items that create a task also send `inbox.changed`; mail
            // shows up through the items it becomes.
            HubEvent::SuggestionCreated { .. }
            | HubEvent::SuggestionUpdated { .. }
            | HubEvent::MessageReceived { .. } => {}
            HubEvent::InboxChanged { id, state, .. } => {
                if state != ItemState::Ready {
                    self.store.forget_item(id);
                }
                let _ = self.refresh(&ViewKey::Inbox).await;
                let _ = self.refresh(&ViewKey::Today).await;
            }
            HubEvent::TaskChanged {
                task: Some(task_ref),
                database,
                ..
            } => self.task_changed(&task_ref, &database).await,
            HubEvent::TaskChanged {
                task: None,
                database,
                ..
            } => {
                for k in self.store.views_for_database(&database) {
                    let _ = self.refresh(&k).await;
                }
            }
            HubEvent::WriteFinished {
                outbox_id,
                status,
                task,
                ..
            } => {
                if let Some(id) = self.store.pending_for_outbox(outbox_id)
                    && let Some(p) = self.store.remove_pending(id)
                {
                    let creates = matches!(p.write, Write::CreateTask { .. });
                    self.sink.write_settled(&Settled {
                        id,
                        target: p.write.target(),
                        ok: status == WriteStatus::Sent,
                        error: (status != WriteStatus::Sent).then(|| {
                            if p.write.is_meeting() {
                                "the hub could not write the change to the calendar".into()
                            } else {
                                "the hub could not write the change to Notion".into()
                            }
                        }),
                        created: task
                            .clone()
                            .filter(|_| creates && status == WriteStatus::Sent),
                    });
                    self.changed_everywhere();
                    if p.write.is_meeting() {
                        self.meetings_changed().await;
                    }
                }
                if let Some(r) = task {
                    let db = r.rsplit_once(':').map(|(db, _)| db.to_owned());
                    self.task_changed(&r, &db.unwrap_or_default()).await;
                }
            }
            HubEvent::MeetingsChanged { .. } => self.meetings_changed().await,
            HubEvent::ProjectChanged { .. } | HubEvent::Resync => self.refresh_all().await,
            HubEvent::HandoffChanged {
                job,
                machine,
                state,
                task,
                ..
            } => self.sink.handoff_changed(job, &machine, state, &task),
        }
    }

    /// Calendar entries changed: refetch the views that show them.
    async fn meetings_changed(&self) {
        let today = self
            .store
            .date()
            .unwrap_or_else(|| chrono::Local::now().date_naive());
        for k in self.store.keys() {
            let shows = match &k {
                ViewKey::Today | ViewKey::Calendar => true,
                ViewKey::Month(m) => (*m - today).num_days().abs() <= 62,
                _ => false,
            };
            if shows {
                let _ = self.refresh(&k).await;
            }
        }
    }

    /// What the task pane shows beyond the cached task, read from the hub
    /// now (`tasks.get`, `tasks.body`, `databases.get`).
    pub async fn task_details(&self, task_ref: &str) -> TaskDetails {
        let Some(client) = self.hub.get() else {
            return TaskDetails {
                error: Some("Not paired with a hub.".into()),
                ..TaskDetails::default()
            };
        };
        let db_ref = parse_task_ref(task_ref).map(|s| database_ref(&s.container));
        let database = async {
            match &db_ref {
                Some(r) => Some(client.database(r).await),
                None => None,
            }
        };
        let (task, body, database) = tokio::join!(
            client.get_task(task_ref),
            client.task_body(task_ref),
            database
        );
        let mut errors = Vec::new();
        let task = kept(task, &mut errors);
        let body = kept(body, &mut errors);
        let database = database.and_then(|d| kept(d, &mut errors));
        TaskDetails {
            task,
            body,
            database,
            error: (!errors.is_empty()).then(|| errors.join("; ")),
        }
    }

    /// A Notion entry's page body for the meeting pane, read from the hub
    /// now (`meetings.body`).
    pub async fn meeting_body(&self, meeting_ref: &str) -> Result<MeetingBody, String> {
        let Some(client) = self.hub.get() else {
            return Err("Not paired with a hub.".into());
        };
        client
            .meeting_body(meeting_ref)
            .await
            .map_err(|e| e.to_string())
    }

    /// Shows a task as the hub just answered with it (after a hand-off) in
    /// every view that has it, without waiting for the event.
    pub fn show_task(&self, item: &TaskItem) {
        let touched = self.store.replace_task(item);
        if !touched.is_empty() {
            self.sink.views_changed(&touched);
        }
    }

    async fn task_changed(&self, task_ref: &str, database: &str) {
        let Some(client) = self.hub.get() else {
            return;
        };
        let touched = match client.get_task(task_ref).await {
            Ok(item) => self.store.replace_task(&item),
            Err(e) => {
                tracing::debug!(task = task_ref, error = %e, "cannot fetch a changed task");
                Vec::new()
            }
        };
        if touched.is_empty() {
            // New to these views, gone, or moved: refetch what shows it.
            for k in self.store.views_for_database(database) {
                let _ = self.refresh(&k).await;
            }
        } else {
            self.sink.views_changed(&touched);
            if self.store.keys().contains(&ViewKey::Projects) {
                let _ = self.refresh(&ViewKey::Projects).await;
            }
        }
    }

    /// Keeps the event stream open while the app runs: refreshes and
    /// flushes on every (re)connect, and reconnects with backoff. Without
    /// the `events` scope it falls back to refreshing every minute.
    pub async fn run_live(self: Arc<Self>) {
        let mut backoff = Duration::from_secs(1);
        loop {
            let Some(client) = self.hub.get() else {
                self.kick.notified().await;
                continue;
            };
            match client.events().await {
                Ok(mut events) => {
                    self.update_connection(|c| c.live = true);
                    backoff = Duration::from_secs(1);
                    self.refresh_all().await;
                    self.flush().await;
                    loop {
                        tokio::select! {
                            event = events.next() => match event {
                                Some(Ok(e)) => self.handle(e).await,
                                Some(Err(e)) => {
                                    tracing::info!(error = %e, "event stream broke");
                                    break;
                                }
                                None => break,
                            },
                            () = self.kick.notified() => break,
                        }
                    }
                    self.update_connection(|c| c.live = false);
                }
                Err(e) if e.is_unreachable() => self.reached(&Err(e)),
                Err(e) => {
                    tracing::warn!(error = %e, "no live events; refreshing every minute");
                    backoff = MAX_BACKOFF;
                    self.refresh_all().await;
                    self.flush().await;
                }
            }
            tokio::select! {
                () = tokio::time::sleep(backoff) => {}
                () = self.kick.notified() => {}
            }
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    }

    /// The app came back to the front (phones close the stream in the
    /// background): reconnect and refresh now.
    pub fn resumed(&self) {
        self.kick.notify_one();
    }
}

/// The value, or None with the error noted.
fn kept<T>(r: Result<T, ClientError>, errors: &mut Vec<String>) -> Option<T> {
    r.map_err(|e| errors.push(e.to_string())).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::ViewData;
    use crate::views::tests::task;
    use atrium_core::model::TaskStatus;
    use serde_json::json;
    use wiremock::matchers::{
        body_json, method, path, path_regex, query_param, query_param_is_missing,
    };
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[derive(Default)]
    struct Recorder {
        views: Mutex<Vec<String>>,
        settled: Mutex<Vec<Settled>>,
    }

    impl Sink for Recorder {
        fn views_changed(&self, keys: &[ViewKey]) {
            let mut v = self.views.lock().unwrap();
            v.extend(keys.iter().map(ViewKey::name));
        }
        fn write_settled(&self, s: &Settled) {
            self.settled.lock().unwrap().push(s.clone());
        }
        fn connection_changed(&self, _: &Connection) {}
    }

    async fn hub() -> MockServer {
        let server = MockServer::start().await;
        let mut overdue = task("notion:personal:d1:a", Some("2026-11-08"), None);
        overdue.project = Some("home".into());
        Mock::given(method("GET"))
            .and(path("/v1/today"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "date": "2026-11-09", "timezone": "UTC", "me": "anton", "tasks": [overdue],
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/tasks"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "tasks": [task("notion:personal:d1:b", Some("2026-11-11"), None)], "truncated": false,
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/inbox"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
        server
    }

    fn dashboard(url: &str, dir: &std::path::Path, rec: &Arc<Recorder>) -> Dashboard {
        let client = HubClient::new(url, "t", Duration::from_secs(5));
        Dashboard::new(
            Arc::new(SharedClient::new(Some(url.into()), Some(client))),
            Store::open(&dir.join("cache")).unwrap(),
            WriteQueue::open(&dir.join("writes")).unwrap(),
            "test",
            rec.clone(),
        )
    }

    fn tasks_of(d: &Dashboard, key: &ViewKey) -> Vec<atrium_core::api::TaskItem> {
        let data = d.view(key).data.unwrap();
        data.tasks().into_iter().cloned().collect()
    }

    fn today_tasks(d: &Dashboard) -> Vec<atrium_core::api::TaskItem> {
        tasks_of(d, &ViewKey::Today)
    }

    #[tokio::test]
    async fn today_is_the_hubs_today() {
        let server = hub().await;
        let dir = tempfile::tempdir().unwrap();
        let rec = Arc::new(Recorder::default());
        let d = dashboard(&server.uri(), dir.path(), &rec);
        d.refresh(&ViewKey::Today).await.unwrap();
        let refs: Vec<_> = today_tasks(&d).into_iter().map(|t| t.task_ref).collect();
        assert_eq!(refs, ["notion:personal:d1:a"]);
        assert_eq!(*rec.views.lock().unwrap(), ["today"]);
        assert_eq!(d.connection().reachable, Some(true));
        // The same answer again changes nothing.
        d.refresh(&ViewKey::Today).await.unwrap();
        assert_eq!(rec.views.lock().unwrap().len(), 1);
    }

    fn in_project(r: &str, project: Option<&str>) -> atrium_core::api::TaskItem {
        let mut t = task(r, None, None);
        t.project = project.map(Into::into);
        t
    }

    async fn list(
        server: &MockServer,
        account: &str,
        project: Option<&str>,
        body: serde_json::Value,
    ) {
        let m = Mock::given(method("GET"))
            .and(path("/v1/tasks"))
            .and(query_param("account", account));
        let m = match project {
            Some(p) => m.and(query_param("project", p)),
            None => m.and(query_param_is_missing("project")),
        };
        m.respond_with(ResponseTemplate::new(200).set_body_json(body))
            .expect(1)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn every_task_is_read_per_account_and_a_cut_account_per_project() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/projects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "projects": [
                    { "id": "home", "name": "Home", "account": "personal", "databases": [] },
                    { "id": "w1", "name": "One", "account": "work", "databases": [] },
                    { "id": "w2", "name": "Two", "account": "work", "databases": [] },
                ],
                "databases": [], "people": [], "me": "anton",
            })))
            .mount(&server)
            .await;
        let (p1, wa, wb, wc) = (
            in_project("notion:personal:d1:p1", Some("home")),
            in_project("notion:work:d2:a", Some("w1")),
            in_project("notion:work:d2:b", Some("w1")),
            in_project("notion:work:d3:c", Some("w2")),
        );
        list(
            &server,
            "personal",
            None,
            json!({ "tasks": [p1], "truncated": false }),
        )
        .await;
        list(
            &server,
            "work",
            None,
            json!({ "tasks": [wa], "truncated": true }),
        )
        .await;
        list(
            &server,
            "work",
            Some("w1"),
            json!({ "tasks": [wa, wb], "truncated": false }),
        )
        .await;
        list(
            &server,
            "work",
            Some("w2"),
            json!({ "tasks": [wc], "truncated": false }),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let rec = Arc::new(Recorder::default());
        let d = dashboard(&server.uri(), dir.path(), &rec);
        d.refresh(&ViewKey::Tasks).await.unwrap();
        let mut refs: Vec<_> = tasks_of(&d, &ViewKey::Tasks)
            .into_iter()
            .map(|t| t.task_ref)
            .collect();
        refs.sort();
        assert_eq!(
            refs,
            [
                "notion:personal:d1:p1",
                "notion:work:d2:a",
                "notion:work:d2:b",
                "notion:work:d3:c"
            ]
        );
        let Some(crate::views::ViewData::Tasks(v)) = d.view(&ViewKey::Tasks).data else {
            panic!("not the tasks view");
        };
        assert!(!v.truncated, "every project was read whole");
    }

    #[tokio::test]
    async fn a_cut_list_that_cannot_be_split_says_so() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/projects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "projects": [{ "id": "w1", "name": "One", "account": "work", "databases": [] }],
                "databases": [], "people": [], "me": null,
            })))
            .mount(&server)
            .await;
        let loose = in_project("notion:work:d9:x", None);
        list(
            &server,
            "work",
            None,
            json!({ "tasks": [loose], "truncated": true }),
        )
        .await;
        list(
            &server,
            "work",
            Some("w1"),
            json!({ "tasks": [], "truncated": false }),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let rec = Arc::new(Recorder::default());
        let d = dashboard(&server.uri(), dir.path(), &rec);
        d.refresh(&ViewKey::Tasks).await.unwrap();
        let Some(crate::views::ViewData::Tasks(v)) = d.view(&ViewKey::Tasks).data else {
            panic!("not the tasks view");
        };
        assert!(v.truncated, "tasks without a project may be missing");
        assert_eq!(v.tasks.len(), 1);
    }

    #[tokio::test]
    async fn review_merges_projects_and_lists_the_ones_it_could_not_read() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/projects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "projects": [
                    { "id": "home", "name": "Home", "account": "personal", "databases": [] },
                    { "id": "secret", "name": "Secret", "account": "work", "databases": [] },
                ],
                "databases": [], "people": [], "me": null,
            })))
            .mount(&server)
            .await;
        let mut done = task("notion:personal:d1:done", None, None);
        done.status = Some(TaskStatus::Done);
        let mut flagged = serde_json::to_value(task("notion:personal:d1:f", None, None)).unwrap();
        flagged["warnings"] = json!(["stale", "unassigned"]);
        Mock::given(method("GET"))
            .and(path("/v1/tasks/review"))
            .and(query_param("project", "home"))
            .and(query_param("done_days", "14"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "project": "home", "date": "2026-11-10", "stale_days": 30, "idle_days": 14, "done_days": 14,
                "counts": { "open": 1, "todo": 1, "in_progress": 0, "blocked": 0, "no_status": 0, "no_due": 1, "unassigned": 1 },
                "people": [], "flagged": [flagged], "recently_done": [done], "recently_done_truncated": false,
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/tasks/review"))
            .and(query_param("project", "secret"))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({ "error": "no access" })))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let rec = Arc::new(Recorder::default());
        let d = dashboard(&server.uri(), dir.path(), &rec);
        d.refresh(&ViewKey::Review).await.unwrap();
        let Some(crate::views::ViewData::Review(v)) = d.view(&ViewKey::Review).data else {
            panic!("not the review view");
        };
        assert_eq!(v.flagged.len(), 1);
        assert_eq!(v.flagged[0].warnings.len(), 2);
        assert_eq!(v.done[0].task_ref, "notion:personal:d1:done");
        assert_eq!(v.failed, ["secret"]);
        assert_eq!(v.projects.len(), 1);
    }

    #[tokio::test]
    async fn a_held_write_is_shown_and_can_be_taken_back_unsent() {
        let server = hub().await;
        Mock::given(method("POST"))
            .and(path_regex("^/v1/inbox/.*/dismiss$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(0)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let rec = Arc::new(Recorder::default());
        let d = dashboard(&server.uri(), dir.path(), &rec);
        let id = d.dismiss(Uuid::new_v4());
        d.hold(id);
        assert_eq!(d.view(&ViewKey::Inbox).pending.len(), 1);
        assert!(d.cancel(id));
        assert!(d.view(&ViewKey::Inbox).pending.is_empty());
        assert!(!d.release(id), "nothing left to send");
        assert!(!d.cancel(id));
        assert!(rec.settled.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_created_task_joins_the_lists_with_its_ref() {
        let server = hub().await;
        let made = in_project("notion:personal:d1:new", Some("home"));
        Mock::given(method("POST"))
            .and(path("/v1/tasks"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "status": "sent", "outbox_id": 4, "task": made })),
            )
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let rec = Arc::new(Recorder::default());
        let d = dashboard(&server.uri(), dir.path(), &rec);
        d.store.put(
            &ViewKey::Tasks,
            crate::views::ViewData::Tasks(crate::views::TasksView {
                tasks: vec![],
                truncated: false,
            }),
        );
        let id = d.create_task(atrium_core::api::CreateTaskRequest {
            title: "Buy chalk".into(),
            project: Some("home".into()),
            ..Default::default()
        });
        assert!(
            tasks_of(&d, &ViewKey::Tasks)[0]
                .task_ref
                .starts_with("new:")
        );
        d.send(id).await;
        let refs: Vec<_> = tasks_of(&d, &ViewKey::Tasks)
            .into_iter()
            .map(|t| t.task_ref)
            .collect();
        assert_eq!(refs, ["notion:personal:d1:new"]);
        let settled = rec.settled.lock().unwrap();
        assert_eq!(
            settled[0].created.as_deref(),
            Some("notion:personal:d1:new")
        );
    }

    #[tokio::test]
    async fn a_refused_write_reverts() {
        let server = hub().await;
        Mock::given(method("PATCH"))
            .respond_with(ResponseTemplate::new(409).set_body_json(json!({ "error": "read-only" })))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let rec = Arc::new(Recorder::default());
        let d = dashboard(&server.uri(), dir.path(), &rec);
        d.refresh(&ViewKey::Today).await.unwrap();
        let change = UpdateTaskRequest {
            status: Some(TaskStatus::Done),
            ..UpdateTaskRequest::default()
        };
        let id = d.update_task("notion:personal:d1:a".into(), change);
        assert_eq!(today_tasks(&d)[0].status, Some(TaskStatus::Done));
        d.send(id).await;
        assert_eq!(today_tasks(&d)[0].status, Some(TaskStatus::Todo));
        let settled = rec.settled.lock().unwrap();
        assert!(!settled[0].ok);
        assert!(settled[0].error.as_deref().unwrap().contains("read-only"));
    }

    #[tokio::test]
    async fn archiving_a_project_shows_at_once_and_goes_to_the_hub() {
        let server = hub().await;
        Mock::given(method("GET"))
            .and(path("/v1/projects"))
            .and(query_param("include_archived", "true"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "projects": [{ "id": "harbor", "name": "Harbor", "account": "work", "databases": [] }],
                "databases": [], "people": [],
            })))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/v1/projects/harbor"))
            .and(body_json(json!({ "archived": true })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "harbor", "name": "Harbor", "account": "work", "databases": [], "archived": true,
            })))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let rec = Arc::new(Recorder::default());
        let d = dashboard(&server.uri(), dir.path(), &rec);
        d.refresh(&ViewKey::Projects).await.unwrap();
        let archived = |d: &Dashboard| match d.view(&ViewKey::Projects).data {
            Some(ViewData::Projects(v)) => v.directory.projects[0].archived,
            other => panic!("not the projects view: {other:?}"),
        };
        assert!(!archived(&d));
        let id = d.archive_project("harbor".into(), true);
        assert!(archived(&d), "shown at once");
        d.send(id).await;
        let settled = rec.settled.lock().unwrap();
        assert!(settled[0].ok, "{:?}", settled[0]);
        assert_eq!(settled[0].target, "harbor");
    }

    #[tokio::test]
    async fn offline_writes_wait_and_go_out_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let rec = Arc::new(Recorder::default());
        // Nothing listens on port 9 (discard) on loopback.
        let d = dashboard("http://127.0.0.1:9", dir.path(), &rec);
        let first = d.update_task(
            "notion:personal:d1:a".into(),
            UpdateTaskRequest {
                title: Some("one".into()),
                ..UpdateTaskRequest::default()
            },
        );
        d.send(first).await;
        assert_eq!(d.connection().reachable, Some(false));
        assert_eq!(d.connection().queued, 1);
        let second = d.dismiss(Uuid::new_v4());
        d.send(second).await;
        assert_eq!(d.connection().queued, 2);
        let marks = d.view(&ViewKey::Today).pending;
        assert!(marks.iter().all(|m| m.state == PendingState::Waiting));

        // The hub is back: a new dashboard on the same folders (a restart)
        // still shows them, and a flush sends them oldest first.
        let server = hub().await;
        Mock::given(method("PATCH"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "status": "queued", "outbox_id": 3 })),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path_regex("^/v1/inbox/.*/dismiss$"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({ "error": "gone" })))
            .expect(1)
            .mount(&server)
            .await;
        let d = dashboard(&server.uri(), dir.path(), &rec);
        assert_eq!(d.view(&ViewKey::Today).pending.len(), 2);
        d.flush().await;
        assert_eq!(d.connection().queued, 0);
        // The update waits for the hub's outbox; the dismiss was refused.
        let marks = d.view(&ViewKey::Today).pending;
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].state, PendingState::Saving);
        assert!(
            dir.path()
                .join(format!("writes/{second}.failed.json"))
                .exists()
        );

        // The hub finishes the write.
        d.handle(HubEvent::WriteFinished {
            outbox_id: 3,
            account: "personal".into(),
            status: WriteStatus::Sent,
            task: None,
        })
        .await;
        assert!(d.view(&ViewKey::Today).pending.is_empty());
        let settled = rec.settled.lock().unwrap();
        assert_eq!(settled.iter().filter(|s| s.ok).count(), 1);
    }
}
