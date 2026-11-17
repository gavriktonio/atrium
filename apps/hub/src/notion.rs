//! `atrium-hub notion ...`: the hub's Notion wiring. Builds the connector
//! from the config with a durable idempotency store, and sends every write
//! through the outbox so it is retried safely and recorded in the audit log.
//!
//! Writes are refused for accounts without `writable: true` in the config,
//! both when a write is queued and again when it is sent.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use async_trait::async_trait;
use atrium_core::api::{HubEvent, WriteStatus, database_ref, task_ref};
use atrium_core::config::{Config, NotionAccount};
use atrium_core::connector::{BodyEdit, TaskPatch, TaskQuery, TaskSink, TaskSource};
use atrium_core::model::{
    PersonId, Priority, ProjectId, SourceRef, Task, TaskDraft, TaskSize, TaskStatus,
};
use atrium_notion::idempotency::{IdempotencyStore, KeyState};
use atrium_notion::schema::Schema;
use atrium_notion::{NotionConnector, NotionOptions};
use atrium_store::audit::AuditRecord;
use atrium_store::outbox::{Claim, Enqueued, Entry, NewEntry, Outbox, Retry, Status};
use atrium_store::{Db, Migration};
use chrono::NaiveDate;
use clap::Subcommand;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::db;
use crate::tokens::CLI_ACTOR;

pub const MIGRATIONS: &[Migration] = &[Migration {
    name: "notion/0001_idempotency",
    sql: "CREATE TABLE notion_idempotency (
              scoped_key TEXT PRIMARY KEY,
              state TEXT NOT NULL,
              updated_at TEXT NOT NULL DEFAULT (datetime('now'))
          );",
}];

/// Upper bound for one write, including the client's retries and Retry-After
/// waits. Kept well under [`LEASE`] so an entry is never reclaimed while its
/// write may still be in progress. A create cut off here leaves its
/// idempotency key pending, and the next attempt looks for the page first.
const DISPATCH_DEADLINE: Duration = Duration::from_secs(300);

/// How long one attempt may hold an outbox entry before it can be reclaimed.
/// Entries are claimed one at a time, right before they are sent, so this
/// only has to cover one write including the client's own retries.
const LEASE: Duration = Duration::from_secs(600);

#[derive(Subcommand)]
pub enum NotionCommand {
    /// List an account's projects and their task/calendar data sources.
    Discover { account: String },
    /// Print a mapping YAML skeleton for a data source (save it under
    /// `<config dir>/mappings/` and review it). Calendars get an events
    /// mapping.
    DraftMapping {
        account: String,
        data_source_id: String,
        /// Draft an events mapping even if the data source does not look
        /// like a calendar.
        #[arg(long)]
        events: bool,
    },
    /// List open tasks in every mapped data source of an account.
    Tasks {
        account: String,
        #[arg(long)]
        due_before: Option<NaiveDate>,
        #[arg(long)]
        include_done: bool,
    },
    /// Queue and send a new task (writable accounts only).
    CreateTask {
        #[arg(long)]
        account: String,
        #[arg(long)]
        data_source: String,
        #[arg(long)]
        title: String,
        /// urgent | high | medium | low
        #[arg(long)]
        priority: Option<String>,
        /// todo | in_progress | blocked | done | cancelled
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        due: Option<NaiveDate>,
        /// Page body (Markdown).
        #[arg(long)]
        body: Option<String>,
        /// Idempotency key; a new one is generated if omitted. Re-running
        /// with the same key never creates a second page.
        #[arg(long)]
        key: Option<String>,
    },
    /// Queue and send an update to an existing task (writable accounts only).
    UpdateTask {
        #[arg(long)]
        account: String,
        #[arg(long)]
        data_source: String,
        #[arg(long)]
        page: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        priority: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        due: Option<NaiveDate>,
        #[arg(long)]
        key: Option<String>,
    },
    /// Send queued Notion writes that are due (e.g. retries).
    Flush,
}

/// Idempotency records in the hub's SQLite database.
pub struct SqliteIdempotencyStore {
    db: Db,
}

impl SqliteIdempotencyStore {
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

fn store_err(e: impl std::fmt::Display) -> atrium_core::Error {
    atrium_core::Error::Unavailable(format!("idempotency store: {e}"))
}

#[async_trait]
impl IdempotencyStore for SqliteIdempotencyStore {
    async fn get(&self, scoped_key: &str) -> atrium_core::Result<Option<KeyState>> {
        let db = self.db.clone();
        let key = scoped_key.to_owned();
        tokio::task::spawn_blocking(move || {
            let conn = db.conn().map_err(store_err)?;
            let text: Option<String> = conn
                .query_row(
                    "SELECT state FROM notion_idempotency WHERE scoped_key = ?1",
                    [&key],
                    |r| r.get(0),
                )
                .optional()
                .map_err(store_err)?;
            text.map(|t| serde_json::from_str(&t).map_err(store_err))
                .transpose()
        })
        .await
        .map_err(store_err)?
    }

    async fn put(&self, scoped_key: &str, state: KeyState) -> atrium_core::Result<()> {
        let db = self.db.clone();
        let key = scoped_key.to_owned();
        let text = serde_json::to_string(&state).map_err(store_err)?;
        tokio::task::spawn_blocking(move || {
            db.conn()
                .map_err(store_err)?
                .execute(
                    "INSERT INTO notion_idempotency (scoped_key, state) VALUES (?1, ?2)
                     ON CONFLICT(scoped_key) DO UPDATE
                     SET state = excluded.state, updated_at = datetime('now')",
                    [&key, &text],
                )
                .map_err(store_err)?;
            Ok(())
        })
        .await
        .map_err(store_err)?
    }

    async fn remove(&self, scoped_key: &str) -> atrium_core::Result<()> {
        let db = self.db.clone();
        let key = scoped_key.to_owned();
        tokio::task::spawn_blocking(move || {
            db.conn()
                .map_err(store_err)?
                .execute(
                    "DELETE FROM notion_idempotency WHERE scoped_key = ?1",
                    [&key],
                )
                .map_err(store_err)?;
            Ok(())
        })
        .await
        .map_err(store_err)?
    }
}

/// What a queued Notion write does. Stored as the outbox payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Write {
    Create {
        draft: TaskDraft,
    },
    Update {
        task: SourceRef,
        title: Option<String>,
        status: Option<TaskStatus>,
        priority: Option<Priority>,
        due: Option<NaiveDate>,
        /// Removes the due date (`due` is then None).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        clear_due: bool,
        /// Replaces the assignees. Absent in entries queued before it existed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assignees: Option<Vec<PersonId>>,
        /// A status option by name, instead of `status`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status_option: Option<String>,
        /// Other properties by name.
        #[serde(default, skip_serializing_if = "Map::is_empty")]
        properties: Map<String, Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<BodyEdit>,
        /// Moves the task to this project.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<ProjectId>,
        /// Sets (`Some(Some)`) or clears (`Some(None)`) the size.
        #[serde(
            default,
            deserialize_with = "nullable",
            skip_serializing_if = "Option::is_none"
        )]
        size: Option<Option<TaskSize>>,
        /// Makes it a subtask of this page in the same database, or takes
        /// it out of its parent (`Some(None)`).
        #[serde(
            default,
            deserialize_with = "nullable",
            skip_serializing_if = "Option::is_none"
        )]
        parent: Option<Option<String>>,
        /// Replaces the subtasks with these pages, in this order.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtasks: Option<Vec<String>>,
        /// Replaces the tasks blocking it with these pages in the same
        /// database (ADR 0028).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blocked_by: Option<Vec<String>>,
    },
    /// Moves the task to the trash.
    Delete {
        task: SourceRef,
    },
}

fn nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> std::result::Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

/// The outbox payload: the write, and who asked for it.
#[derive(Debug, Serialize, Deserialize)]
pub struct Queued {
    #[serde(flatten)]
    pub write: Write,
    /// The principal that queued the write (an API token's name, or `cli`).
    /// Copied into the audit record. Absent in entries queued before it was
    /// recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
}

/// What happened to one outbox entry when it was sent.
#[derive(Debug)]
pub enum Sent {
    Done(Box<Task>),
    /// Failed for now; the outbox retries it later.
    WillRetry(String),
    /// Failed permanently (bad payload, permanent error, out of attempts).
    GaveUp(String),
}

/// One entry processed by [`Hub::flush`].
#[derive(Debug)]
pub struct SendReport {
    pub outbox_id: i64,
    pub action: String,
    pub sent: Sent,
}

/// Result of [`Hub::flush`]: every entry that was processed, and the first
/// refusal (a write the hub must never send), if any.
#[derive(Debug, Default)]
pub struct Flush {
    pub reports: Vec<SendReport>,
    pub refused: Option<anyhow::Error>,
}

impl Flush {
    fn print(&self) {
        for r in &self.reports {
            match &r.sent {
                Sent::Done(task) => println!(
                    "sent outbox #{}: {} {:?} → {}",
                    r.outbox_id,
                    r.action,
                    task.title,
                    task.url.as_deref().unwrap_or(&task.source.external_id)
                ),
                Sent::WillRetry(e) => eprintln!("outbox #{} failed (will retry): {e}", r.outbox_id),
                Sent::GaveUp(e) => eprintln!("outbox #{} failed (gave up): {e}", r.outbox_id),
            }
        }
    }

    fn into_result(self) -> anyhow::Result<()> {
        self.print();
        self.refused.map_or(Ok(()), Err)
    }
}

pub struct Hub {
    config: Config,
    connector: NotionConnector,
    outbox: Outbox,
    /// One flush at a time, so a caller waiting for its own write sees the
    /// outcome instead of finding the entry claimed by another flush.
    flushing: tokio::sync::Mutex<()>,
    /// Where sent tasks are copied so reads see them before the next sync
    /// (the service sets it; the CLI has none).
    tasks: Option<crate::tasks::Cache>,
    /// Where finished writes are announced (the service sets it).
    events: Option<crate::events::Bus>,
}

/// Calendars link their entries to the series databases that fill them
/// (ADR 0039).
fn link_series(connector: &mut NotionConnector, config: &Config) {
    for s in config.calendars.iter().flat_map(|c| &c.series) {
        let (Some((account, cal)), Some((_, series))) = (
            atrium_core::config::parse_notion_ref(&s.calendar),
            atrium_core::config::parse_notion_ref(&s.database),
        ) else {
            continue;
        };
        let calendar = connector.container(account, cal);
        connector.link_series(&calendar, series);
    }
}

impl Hub {
    /// Builds the one connector instance for all accounts (the idempotency
    /// store requires a single instance per store).
    pub fn open(config: Config, config_path: &Path, db: Db) -> anyhow::Result<Self> {
        db.migrate(atrium_store::outbox::MIGRATIONS)?;
        db.migrate(MIGRATIONS)?;
        let options = NotionOptions {
            timezone: config.hub.timezone.clone(),
            ..NotionOptions::default()
        };
        let mut connector = NotionConnector::from_config(&config.notion, options)?
            .with_idempotency_store(Arc::new(SqliteIdempotencyStore::new(db.clone())));
        let base = config_path.parent().unwrap_or(Path::new("."));
        let mappings = base.join(&config.hub.config_dir).join("mappings");
        if mappings.is_dir() {
            let n = connector.load_mappings_dir(&mappings)?;
            tracing::info!(count = n, dir = %mappings.display(), "loaded mappings");
        }
        link_series(&mut connector, &config);
        Ok(Self {
            config,
            connector,
            outbox: Outbox::new(db),
            flushing: tokio::sync::Mutex::new(()),
            tasks: None,
            events: None,
        })
    }

    /// A hub around a prepared connector (tests point it at a mock server).
    #[cfg(test)]
    pub fn with_connector(
        config: Config,
        connector: NotionConnector,
        db: Db,
    ) -> anyhow::Result<Self> {
        db.migrate(atrium_store::outbox::MIGRATIONS)?;
        db.migrate(MIGRATIONS)?;
        let mut connector =
            connector.with_idempotency_store(Arc::new(SqliteIdempotencyStore::new(db.clone())));
        link_series(&mut connector, &config);
        Ok(Self {
            config,
            connector,
            outbox: Outbox::new(db),
            flushing: tokio::sync::Mutex::new(()),
            tasks: None,
            events: None,
        })
    }

    /// Copies every task this hub writes into `cache`.
    pub fn with_task_cache(mut self, cache: crate::tasks::Cache) -> Self {
        self.tasks = Some(cache);
        self
    }

    /// The cached copy of a task, if the hub has a cache and the task.
    async fn cached(&self, task: &SourceRef) -> Option<Task> {
        let (cache, task) = (self.tasks.clone()?, task.clone());
        db::blocking(move || cache.get(&task)).await.ok().flatten()
    }

    /// Announces every finished write on `events`.
    pub fn with_events(mut self, events: crate::events::Bus) -> Self {
        self.events = Some(events);
        self
    }

    /// The configured Notion accounts.
    pub fn accounts(&self) -> &[NotionAccount] {
        &self.config.notion
    }

    /// Whether `id` is a configured account with `writable: true`.
    pub fn is_writable(&self, id: &str) -> bool {
        self.require_writable(id).is_ok()
    }

    fn emit(&self, event: HubEvent) {
        if let Some(events) = &self.events {
            events.emit(event);
        }
    }

    fn finished(&self, outbox_id: i64, account: &str, task: Option<&SourceRef>) {
        if let Some(t) = task {
            self.emit(HubEvent::TaskChanged {
                account: account.to_owned(),
                database: database_ref(&t.container),
                task: Some(task_ref(t)),
            });
        }
        self.emit(HubEvent::WriteFinished {
            outbox_id,
            account: account.to_owned(),
            status: if task.is_some() {
                WriteStatus::Sent
            } else {
                WriteStatus::Failed
            },
            task: task.map(task_ref),
        });
    }

    pub fn connector(&self) -> &NotionConnector {
        &self.connector
    }

    pub fn outbox(&self) -> &Outbox {
        &self.outbox
    }

    fn account(&self, id: &str) -> anyhow::Result<&NotionAccount> {
        self.config
            .notion
            .iter()
            .find(|a| a.id == id)
            .with_context(|| format!("unknown notion account {id:?}"))
    }

    fn require_writable(&self, id: &str) -> anyhow::Result<()> {
        if !self.account(id)?.writable {
            bail!("notion account {id:?} is read-only (set `writable: true` to allow writes)");
        }
        Ok(())
    }

    pub async fn run(&self, cmd: NotionCommand) -> anyhow::Result<()> {
        match cmd {
            NotionCommand::Discover { account } => self.discover(&account).await,
            NotionCommand::DraftMapping {
                account,
                data_source_id,
                events,
            } => {
                self.account(&account)?;
                let ds = self
                    .connector
                    .client(&account)?
                    .retrieve_data_source(&data_source_id)
                    .await?;
                let schema = Schema::from_data_source(&ds);
                let calendar = events
                    || atrium_notion::discovery::classify(
                        &schema,
                        &[],
                        &atrium_notion::discovery::ClassifyOptions::default(),
                    )
                    .kind
                        == atrium_notion::discovery::ContainerKind::Calendar;
                let yaml = if calendar {
                    atrium_notion::draft::draft_event_mapping(
                        &account,
                        &schema,
                        self.config.hub.timezone.as_deref(),
                    )
                } else {
                    atrium_notion::draft::draft_mapping(&account, &schema)
                };
                print!("{yaml}");
                Ok(())
            }
            NotionCommand::Tasks {
                account,
                due_before,
                include_done,
            } => self.tasks(&account, due_before, include_done).await,
            NotionCommand::CreateTask {
                account,
                data_source,
                title,
                priority,
                status,
                due,
                body,
                key,
            } => {
                let draft = TaskDraft {
                    title,
                    target: Some(self.connector.container(&account, &data_source)),
                    status: status.as_deref().map(parse).transpose()?,
                    priority: priority.as_deref().map(parse).transpose()?,
                    due,
                    body,
                    ..TaskDraft::default()
                };
                self.queue_and_send(&account, "task.create", Write::Create { draft }, key)
                    .await
            }
            NotionCommand::UpdateTask {
                account,
                data_source,
                page,
                title,
                priority,
                status,
                due,
                key,
            } => {
                let write = Write::Update {
                    task: SourceRef {
                        container: self.connector.container(&account, &data_source),
                        external_id: page,
                    },
                    title,
                    status: status.as_deref().map(parse).transpose()?,
                    priority: priority.as_deref().map(parse).transpose()?,
                    due,
                    clear_due: false,
                    assignees: None,
                    status_option: None,
                    properties: Map::new(),
                    body: None,
                    project: None,
                    size: None,
                    parent: None,
                    subtasks: None,
                    blocked_by: None,
                };
                self.queue_and_send(&account, "task.update", write, key)
                    .await
            }
            NotionCommand::Flush => {
                let errors = self.flush_all(true).await;
                if errors > 0 {
                    bail!("{errors} account(s) had refused writes");
                }
                Ok(())
            }
        }
    }

    async fn discover(&self, account: &str) -> anyhow::Result<()> {
        self.account(account)?;
        let d = self.connector.discover(account).await?;
        for p in &d.projects {
            println!("project {:?}  page={}", p.title, p.page_id);
            for c in &p.containers {
                println!(
                    "  [{:?}] {}  data_source={}",
                    c.classification.kind, c.name, c.data_source_id
                );
            }
        }
        for c in &d.unattached {
            println!(
                "unattached [{:?}] {}  data_source={}",
                c.classification.kind, c.name, c.data_source_id
            );
        }
        Ok(())
    }

    async fn tasks(
        &self,
        account: &str,
        due_before: Option<NaiveDate>,
        include_done: bool,
    ) -> anyhow::Result<()> {
        self.account(account)?;
        let containers: Vec<_> = self
            .connector
            .task_containers()
            .await?
            .into_iter()
            .filter(|c| c.account == account)
            .collect();
        let mut tasks = Vec::new();
        for c in containers {
            // Unmapped data sources are skipped, not fatal.
            if let Err(e) = self.connector.mapper(&c).await {
                tracing::debug!(container = %c.container_id, error = %e, "skipping");
                continue;
            }
            let query = TaskQuery {
                containers: vec![c],
                due_on_or_before: due_before,
                include_done,
            };
            tasks.extend(self.connector.list_tasks(&query).await?);
        }
        tasks.sort_by(|a, b| a.due.cmp(&b.due).then(a.title.cmp(&b.title)));
        for t in &tasks {
            println!(
                "{}  {:<11}  {:<7}  {}  [{}]",
                t.due
                    .map(|d| d.to_string())
                    .unwrap_or_else(|| "—".repeat(10)),
                t.status
                    .as_ref()
                    .map(|s| format!("{s:?}"))
                    .unwrap_or_default(),
                t.priority.map(|p| format!("{p:?}")).unwrap_or_default(),
                t.title,
                t.source.external_id
            );
        }
        println!("{} tasks", tasks.len());
        Ok(())
    }

    /// Queues a write for a writable account on behalf of `actor`, which
    /// the audit record names. Idempotent on `key`.
    pub fn queue(
        &self,
        account: &str,
        action: &str,
        write: &Write,
        key: &str,
        actor: &str,
    ) -> anyhow::Result<Enqueued> {
        let queued = self.queue_with(account, action, write, key, actor, |_, _| Ok(true))?;
        Ok(queued.expect("kept unconditionally"))
    }

    /// [`Self::queue`], atomically with `then` (see
    /// [`Outbox::enqueue_with`]): `None` when `then` declined.
    pub fn queue_with(
        &self,
        account: &str,
        action: &str,
        write: &Write,
        key: &str,
        actor: &str,
        then: impl FnOnce(&rusqlite::Connection, i64) -> atrium_store::Result<bool>,
    ) -> anyhow::Result<Option<Enqueued>> {
        self.require_writable(account)?;
        let connector = format!("notion:{account}");
        // The flattened form of [`Queued`].
        let mut payload = serde_json::to_value(write)?;
        payload["actor"] = actor.into();
        let entry = NewEntry {
            idempotency_key: key,
            connector: &connector,
            action,
            payload: &payload,
        };
        Ok(self.outbox.enqueue_with(&entry, then)?)
    }

    async fn queue_and_send(
        &self,
        account: &str,
        action: &str,
        write: Write,
        key: Option<String>,
    ) -> anyhow::Result<()> {
        let key = key.unwrap_or_else(|| format!("cli:{}", uuid::Uuid::new_v4()));
        let queued = self.queue(account, action, &write, &key, CLI_ACTOR)?;
        println!("queued outbox #{} (key {key})", queued.id());
        self.flush(account).await.into_result()
    }

    /// Flushes every account, read-only ones too: their queued writes are
    /// failed permanently instead of waiting to be sent if the account is
    /// made writable again later. Returns how many accounts had refusals.
    pub async fn flush_all(&self, print: bool) -> usize {
        let mut errors = 0;
        for a in &self.config.notion {
            let flush = self.flush(&a.id).await;
            if print {
                flush.print();
            } else {
                for r in &flush.reports {
                    match &r.sent {
                        Sent::Done(_) => {
                            tracing::info!(outbox = r.outbox_id, action = %r.action, "sent")
                        }
                        Sent::WillRetry(e) => {
                            tracing::warn!(outbox = r.outbox_id, error = %e, "send failed, will retry")
                        }
                        Sent::GaveUp(e) => {
                            tracing::error!(outbox = r.outbox_id, error = %e, "send failed, gave up")
                        }
                    }
                }
            }
            if let Some(e) = flush.refused {
                if print {
                    eprintln!("{}: {e}", a.id);
                } else {
                    tracing::error!(account = %a.id, error = %e, "refused writes");
                }
                errors += 1;
            }
        }
        errors
    }

    /// Sends every due write queued for `account`, one claim at a time.
    /// Refused writes are failed permanently; the first refusal is reported
    /// after the rest of the queue has been processed.
    pub async fn flush(&self, account: &str) -> Flush {
        let _one_at_a_time = self.flushing.lock().await;
        let mut flush = Flush::default();
        if let Err(e) = self.flush_into(account, &mut flush).await {
            flush.refused.get_or_insert(e);
        }
        flush
    }

    async fn flush_into(&self, account: &str, flush: &mut Flush) -> anyhow::Result<()> {
        let connector = format!("notion:{account}");
        if self.require_writable(account).is_err() {
            // Fail everything queued, including writes still backing off,
            // so nothing is sent if the account is made writable again.
            let (outbox, c) = (self.outbox.clone(), connector.clone());
            let n = db::blocking(move || outbox.cancel_pending(&c, "notion account is read-only"))
                .await?;
            if n > 0 {
                bail!("failed {n} queued write(s) for read-only notion account {account:?}");
            }
            return Ok(());
        }
        loop {
            let (outbox, c) = (self.outbox.clone(), connector.clone());
            let claimed = db::blocking(move || outbox.claim(Some(&c), 1, LEASE)).await?;
            let Some(entry) = claimed.into_iter().next() else {
                break;
            };
            let (outbox_id, action) = (entry.id, entry.action.clone());
            match self.send(account, &connector, entry).await {
                Ok(sent) => flush.reports.push(SendReport {
                    outbox_id,
                    action,
                    sent,
                }),
                Err(e) => {
                    flush.refused.get_or_insert(e);
                }
            }
        }
        Ok(())
    }

    /// Fails a claimed entry, off the runtime ([`db::blocking`]).
    async fn fail(&self, claim: Claim, error: String, retry: Retry) -> anyhow::Result<Status> {
        let outbox = self.outbox.clone();
        Ok(db::blocking(move || outbox.fail(claim, &error, retry)).await?)
    }

    async fn send(&self, account: &str, connector: &str, entry: Entry) -> anyhow::Result<Sent> {
        let claim = entry.claim();
        let sent = self.send_entry(account, connector, entry).await;
        match &sent {
            Ok(Sent::Done(task)) => self.finished(claim.id(), account, Some(&task.source)),
            Ok(Sent::WillRetry(_)) => {}
            Ok(Sent::GaveUp(_)) | Err(_) => self.finished(claim.id(), account, None),
        }
        sent
    }

    async fn send_entry(
        &self,
        account: &str,
        connector: &str,
        entry: Entry,
    ) -> anyhow::Result<Sent> {
        let claim = entry.claim();
        if let Err(e) = self.require_writable(account) {
            self.fail(claim, e.to_string(), Retry::Never).await?;
            return Err(e);
        }
        let Queued { write, actor } = match serde_json::from_value(entry.payload.clone()) {
            Ok(q) => q,
            Err(e) => {
                let msg = format!("bad payload: {e}");
                self.fail(claim, msg.clone(), Retry::Never).await?;
                return Ok(Sent::GaveUp(msg));
            }
        };
        // The target must be in the same (writable) account the entry was
        // queued under; never trust the payload alone.
        let target = match &write {
            Write::Create { draft } => draft.target.as_ref(),
            Write::Update { task, .. } | Write::Delete { task } => Some(&task.container),
        };
        let target_ok = target.is_some_and(|t| t.connector == "notion" && t.account == account);
        if !target_ok {
            let msg = format!("write target {target:?} is not in notion account {account:?}");
            self.fail(claim, msg.clone(), Retry::Never).await?;
            bail!(msg);
        }
        let dispatch = async {
            match &write {
                Write::Create { draft } => {
                    self.connector
                        .create_task(draft, &entry.idempotency_key)
                        .await
                }
                Write::Update {
                    task,
                    title,
                    status,
                    priority,
                    due,
                    clear_due,
                    assignees,
                    status_option,
                    properties,
                    body,
                    project,
                    size,
                    parent,
                    subtasks,
                    blocked_by,
                } => {
                    let patch = TaskPatch {
                        title: title.clone(),
                        project: project.clone(),
                        size: *size,
                        parent: parent.clone(),
                        subtasks: subtasks.clone(),
                        blocked_by: blocked_by.clone(),
                        status: status.clone(),
                        status_option: status_option.clone(),
                        properties: properties.clone(),
                        body: body.clone(),
                        priority: *priority,
                        due: if *clear_due {
                            Some(None)
                        } else {
                            due.map(Some)
                        },
                        assignees: assignees.clone(),
                    };
                    self.connector.update_task(task, &patch).await
                }
                Write::Delete { task } => {
                    let gone = self.connector.delete_task(task).await?;
                    let cached = self.cached(task).await;
                    Ok(gone.or(cached).unwrap_or_else(|| deleted_stub(task)))
                }
            }
        };
        let result = tokio::time::timeout(DISPATCH_DEADLINE, dispatch)
            .await
            .unwrap_or_else(|_| {
                Err(atrium_core::Error::NeedsReconciliation(format!(
                    "write did not finish within {}s",
                    DISPATCH_DEADLINE.as_secs()
                )))
            });
        let deleted = matches!(write, Write::Delete { .. });
        match result {
            Ok(task) => {
                let detail = json!({ "title": task.title, "url": task.url, "actor": actor });
                let (outbox, cache) = (self.outbox.clone(), self.tasks.clone());
                let (connector, action) = (connector.to_owned(), entry.action.clone());
                let (task, relatives) = db::blocking(move || -> anyhow::Result<_> {
                    outbox.complete(
                        claim,
                        &AuditRecord {
                            connector: &connector,
                            action: &action,
                            target: Some(&task.source.external_id),
                            detail: Some(&detail),
                        },
                    )?;
                    // Its parent and subtasks change with it, as Notion's
                    // two-way relation does (ADR 0022).
                    let cached = match &cache {
                        Some(c) if deleted => c.remove_linked(&task.source),
                        Some(c) => c.upsert_linked(&task),
                        None => Ok(Vec::new()),
                    };
                    let relatives = cached.unwrap_or_else(|e| {
                        // The next sync picks it up anyway.
                        tracing::warn!(error = %e, "cannot cache the written task");
                        Vec::new()
                    });
                    Ok((task, relatives))
                })
                .await?;
                // Their progress, subtasks or parent changed: devices read
                // them again.
                for r in relatives {
                    self.emit(HubEvent::TaskChanged {
                        account: account.to_owned(),
                        database: database_ref(&r.container),
                        task: Some(task_ref(&r)),
                    });
                }
                Ok(Sent::Done(Box::new(task)))
            }
            Err(e) => {
                let retry = retry_for(&e);
                let status = self.fail(claim, e.to_string(), retry).await?;
                Ok(match status {
                    Status::Pending => Sent::WillRetry(e.to_string()),
                    _ => Sent::GaveUp(e.to_string()),
                })
            }
        }
    }
}

/// A deleted task the hub knew nothing more about: its ref, no title.
fn deleted_stub(task: &SourceRef) -> Task {
    Task {
        source: task.clone(),
        title: String::new(),
        status: None,
        status_option: None,
        priority: None,
        due: None,
        project: None,
        assignees: Vec::new(),
        size: None,
        parent: None,
        subtasks: Vec::new(),
        blocked_by: Vec::new(),
        blocking: Vec::new(),
        url: None,
        updated_at: chrono::Utc::now(),
        created_at: None,
        extra: Map::new(),
        properties: Map::new(),
    }
}

/// How the outbox should treat a connector error.
fn retry_for(e: &atrium_core::Error) -> Retry {
    use atrium_core::Error as E;
    match e {
        E::RateLimited(secs) => Retry::After(Duration::from_secs(*secs)),
        // The create may have landed; the connector looks for it on the next
        // attempt and keeps the key pending until it is found or resolved.
        E::NeedsReconciliation(_) => Retry::After(Duration::from_secs(60)),
        E::Unavailable(_) | E::Connector { .. } | E::Other(_) => Retry::Backoff,
        E::Config(_) | E::NotFound(_) | E::Mapping(_) | E::Conflict(_) => Retry::Never,
    }
}

/// Parses a canonical enum value such as `high` or `in_progress`.
fn parse<T: serde::de::DeserializeOwned>(s: &str) -> anyhow::Result<T> {
    serde_json::from_value(json!(s)).with_context(|| format!("invalid value {s:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_parent_clear_survives_round_trip() {
        for value in [serde_json::Value::Null, serde_json::json!("parent-page")] {
            let source = SourceRef {
                container: atrium_core::model::ContainerRef {
                    connector: "notion".into(),
                    account: "personal".into(),
                    container_id: "db".into(),
                },
                external_id: "child".into(),
            };
            let mut payload = serde_json::json!({"op": "update", "task": source, "title": null, "status": null, "priority": null, "due": null});
            payload["parent"] = value.clone();
            let write: Write = serde_json::from_value(payload).unwrap();
            let encoded = serde_json::to_value(&write).unwrap();
            assert_eq!(encoded["parent"], value);
            if let Write::Update { parent, .. } = write {
                assert!(parent.is_some());
            }
        }
    }

    fn store() -> SqliteIdempotencyStore {
        let db = Db::open_in_memory().unwrap();
        db.migrate(MIGRATIONS).unwrap();
        SqliteIdempotencyStore::new(db)
    }

    #[tokio::test]
    async fn store_round_trips_states() {
        let s = store();
        assert_eq!(s.get("k").await.unwrap(), None);
        let pending = KeyState::Pending {
            started_at: chrono::Utc::now(),
        };
        s.put("k", pending.clone()).await.unwrap();
        assert_eq!(s.get("k").await.unwrap(), Some(pending));
        let committed = KeyState::Committed {
            page_id: "p1".into(),
        };
        s.put("k", committed.clone()).await.unwrap();
        assert_eq!(s.get("k").await.unwrap(), Some(committed));
        s.remove("k").await.unwrap();
        assert_eq!(s.get("k").await.unwrap(), None);
    }

    #[test]
    fn retry_policy_by_error() {
        use atrium_core::Error as E;
        assert_eq!(
            retry_for(&E::RateLimited(7)),
            Retry::After(Duration::from_secs(7))
        );
        assert_eq!(retry_for(&E::Mapping("x".into())), Retry::Never);
        assert!(matches!(
            retry_for(&E::NeedsReconciliation("x".into())),
            Retry::After(_)
        ));
    }

    /// The example config, with tokens read from `PATH` (always set, never
    /// used: these tests make no network calls).
    fn config(writable: bool) -> Config {
        let mut c = Config::from_yaml(include_str!("../../../config/example.yaml")).unwrap();
        for a in &mut c.notion {
            a.writable = writable && a.id == "personal";
            a.token_env = "PATH".into();
        }
        c
    }

    #[tokio::test]
    async fn writes_to_read_only_accounts_are_refused_before_queueing() {
        let db = Db::open_in_memory().unwrap();
        let hub = Hub::open(config(true), Path::new("config/example.yaml"), db).unwrap();
        let err = hub
            .run(NotionCommand::CreateTask {
                account: "work".into(),
                data_source: "00000000-0000-0000-0000-000000000000".into(),
                title: "must not be written".into(),
                priority: None,
                status: None,
                due: None,
                body: None,
                key: Some("k1".into()),
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("read-only"), "{err}");
        assert!(hub.outbox.counts().unwrap().is_empty(), "nothing queued");
    }

    #[tokio::test]
    async fn a_payload_targeting_another_account_is_never_sent() {
        let db = Db::open_in_memory().unwrap();
        let hub = Hub::open(config(true), Path::new("config/example.yaml"), db).unwrap();
        // Queued under the writable account, but aimed at the read-only one.
        let payload = serde_json::to_value(Write::Create {
            draft: TaskDraft {
                title: "x".into(),
                target: Some(
                    hub.connector
                        .container("work", "00000000000000000000000000000000"),
                ),
                ..TaskDraft::default()
            },
        })
        .unwrap();
        hub.outbox
            .enqueue(&NewEntry {
                idempotency_key: "k3",
                connector: "notion:personal",
                action: "task.create",
                payload: &payload,
            })
            .unwrap();
        let err = hub.flush("personal").await.refused.unwrap();
        assert!(err.to_string().contains("not in notion account"), "{err}");
        assert_eq!(hub.outbox.counts().unwrap(), vec![(Status::Failed, 1)]);
    }

    #[tokio::test]
    async fn queued_writes_for_an_account_made_read_only_are_never_sent() {
        let db = Db::open_in_memory().unwrap();
        let hub = Hub::open(config(false), Path::new("config/example.yaml"), db).unwrap();
        // Queued while it was writable (simulated by enqueuing directly).
        let payload = serde_json::to_value(Write::Create {
            draft: TaskDraft {
                title: "x".into(),
                ..TaskDraft::default()
            },
        })
        .unwrap();
        hub.outbox
            .enqueue(&NewEntry {
                idempotency_key: "k2",
                connector: "notion:personal",
                action: "task.create",
                payload: &payload,
            })
            .unwrap();
        // The public `flush` command covers read-only accounts too.
        assert!(hub.run(NotionCommand::Flush).await.is_err());
        assert_eq!(hub.outbox.counts().unwrap(), vec![(Status::Failed, 1)]);
    }

    #[test]
    fn queued_payloads_carry_the_actor_and_old_ones_still_load() {
        let db = Db::open_in_memory().unwrap();
        let hub = Hub::open(config(true), Path::new("config/example.yaml"), db).unwrap();
        let write = Write::Create {
            draft: TaskDraft {
                title: "x".into(),
                due: NaiveDate::from_ymd_opt(2026, 11, 13),
                ..TaskDraft::default()
            },
        };
        let queued = hub
            .queue("personal", "task.create", &write, "k4", "hermes")
            .unwrap();
        let entry = hub.outbox.get(queued.id()).unwrap().unwrap();
        assert_eq!(entry.payload["op"], "create");
        let q: Queued = serde_json::from_value(entry.payload).unwrap();
        assert_eq!(q.actor.as_deref(), Some("hermes"));
        let Write::Create { draft } = q.write else {
            panic!("not a create")
        };
        assert_eq!(draft.due, NaiveDate::from_ymd_opt(2026, 11, 13));

        // Entries queued before the actor was recorded.
        let old: Queued = serde_json::from_value(serde_json::to_value(&write).unwrap()).unwrap();
        assert_eq!(old.actor, None);
        assert!(matches!(old.write, Write::Create { .. }));
    }
}
