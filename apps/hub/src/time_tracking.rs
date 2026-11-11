//! Time tracking (M7, ADR 0026): Toggl Track entries mirrored into three
//! Notion databases, the job Hermes used to run.
//!
//! - **Every [`INTERVAL`]** a run reads the Toggl entries changed since the
//!   last run (deletions included) and the ones that started in the last
//!   `window_days`; once a week it reads `weekly_days` back instead, which
//!   catches anything an earlier run missed.
//! - It reads the three Notion databases whole and works out the writes
//!   ([`plan`]): entry rows, project metadata, Day/Week/Month summaries.
//! - Writes go through the outbox under `notion-time:<account>` with the
//!   audit log, and are sent before the run ends. A write that fails is
//!   given up; the next run reads Notion again and plans it anew, so
//!   nothing is retried from a stale plan.
//! - The entries as they now stand are kept in `time_entries` for reads
//!   through the API.

mod plan;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use atrium_core::config::{Config, TimeTracking as TimeConfig};
use atrium_notion::NotionError;
use atrium_notion::api::Page;
use atrium_notion::client::{NotionClient, Query};
use atrium_store::audit::AuditRecord;
use atrium_store::outbox::{Entry, NewEntry, Outbox, Retry};
use atrium_store::{Db, Migration};
use atrium_toggl::TogglClient;
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use chrono_tz::Tz;
use clap::Subcommand;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{Mutex, OnceCell};

use crate::db;
use crate::notion::Hub;
pub use plan::{EntryRow, PlanCounts, Write};

/// Pause between two runs.
pub const INTERVAL: Duration = Duration::from_secs(30 * 60);
/// How long after the hub starts the first run waits.
const FIRST_RUN: Duration = Duration::from_secs(60);
/// How often a run reads `weekly_days` back.
const WEEKLY: TimeDelta = TimeDelta::days(7);
/// The cursor is moved back this far, so an entry changed while a run
/// read Toggl is read again.
const OVERLAP: TimeDelta = TimeDelta::minutes(10);
/// Where the cursor starts when there is none yet.
const FIRST_CURSOR: TimeDelta = TimeDelta::days(7);
/// Toggl serves entries of the last three months only.
const MAX_DAYS: u32 = 89;
const LEASE: Duration = Duration::from_secs(600);
/// Upper bound for one write, including the client's own retries.
const WRITE_DEADLINE: Duration = Duration::from_secs(120);

pub const MIGRATIONS: &[Migration] = &[Migration {
    name: "time/0001_init",
    sql: "CREATE TABLE time_entries (
              toggl_id INTEGER PRIMARY KEY,
              page_id TEXT,
              date TEXT,
              start TEXT,
              stop TEXT,
              seconds INTEGER NOT NULL,
              description TEXT NOT NULL,
              project TEXT NOT NULL,
              project_id INTEGER,
              client TEXT NOT NULL,
              billable INTEGER NOT NULL,
              tags TEXT NOT NULL
          );
          CREATE INDEX time_entries_date ON time_entries (date);
          CREATE TABLE time_state (
              key TEXT PRIMARY KEY,
              value TEXT NOT NULL
          );",
}];

/// Outbox connector of time-tracking writes to `account`.
pub fn queue(account: &str) -> String {
    format!("notion-time:{account}")
}

#[derive(Subcommand)]
pub enum TimeCommand {
    /// Run one sync now and print what it did.
    Sync {
        /// Print the writes it would send, and send nothing.
        #[arg(long)]
        dry_run: bool,
        /// Read entries that started this many days back (default: the
        /// config's window, or its weekly window when that is due).
        #[arg(long)]
        days: Option<u32>,
    },
    /// The last run and the cursor.
    Status,
}

/// What one run did, kept as the last run's status.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Report {
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    /// How many days back entries were read by start date.
    pub days: u32,
    pub dry_run: bool,
    pub counts: PlanCounts,
    pub sent: usize,
    pub failed: usize,
    pub error: Option<String>,
    /// With a dry run: the writes it would send.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writes: Vec<Write>,
}

/// A database's data source, and the ids of the properties a run reads.
#[derive(Debug, Clone)]
struct Source {
    id: String,
    props: Vec<String>,
}

/// The data sources of the three databases.
#[derive(Debug, Clone)]
struct Sources {
    entries: Source,
    projects: Source,
    summaries: Source,
}

pub struct TimeTracking {
    config: TimeConfig,
    toggl: TogglClient,
    hub: Arc<Hub>,
    db: Db,
    outbox: Outbox,
    tz: Tz,
    sources: OnceCell<Sources>,
    /// Read once per process: Toggl's free plan allows few calls an hour.
    workspace: OnceCell<atrium_toggl::Workspace>,
    running: Mutex<()>,
}

impl TimeTracking {
    /// The job, when the config has a `time_tracking` section.
    pub fn open(config: &Config, hub: Arc<Hub>, db: Db, tz: Tz) -> anyhow::Result<Option<Self>> {
        let Some(t) = &config.time_tracking else {
            return Ok(None);
        };
        let token = atrium_core::config::secret(&t.toggl_token_env)?;
        Ok(Some(Self::with_client(
            t.clone(),
            TogglClient::new(token.trim()),
            hub,
            db,
            tz,
        )))
    }

    fn with_client(config: TimeConfig, toggl: TogglClient, hub: Arc<Hub>, db: Db, tz: Tz) -> Self {
        Self {
            config,
            toggl,
            hub,
            outbox: Outbox::new(db.clone()),
            db,
            tz,
            sources: OnceCell::new(),
            workspace: OnceCell::new(),
            running: Mutex::new(()),
        }
    }

    fn account(&self) -> &str {
        &self.config.notion_account
    }

    fn notion(&self) -> anyhow::Result<&NotionClient> {
        Ok(self.hub.connector().client(self.account())?)
    }

    async fn sources(&self) -> anyhow::Result<&Sources> {
        self.sources
            .get_or_try_init(|| async {
                let client = self.notion()?;
                let resolve = async |id: &str, wanted: &[&str]| -> anyhow::Result<Source> {
                    let ds =
                        match client.retrieve_database(id).await {
                            Ok(db) => db.data_sources.first().map(|d| d.id.clone()).with_context(
                                || format!("notion database {id} has no data source"),
                            )?,
                            // Maybe it is a data source id already.
                            Err(_) => id.to_owned(),
                        };
                    let schema = client
                        .retrieve_data_source(&ds)
                        .await
                        .with_context(|| format!("notion database {id}"))?;
                    let props = wanted
                        .iter()
                        .filter_map(|name| schema.properties.values().find(|p| p.name == *name))
                        .map(|p| p.id.clone())
                        .collect();
                    Ok(Source {
                        id: schema.id,
                        props,
                    })
                };
                Ok(Sources {
                    entries: resolve(&self.config.entries, plan::ENTRY_PROPS).await?,
                    projects: resolve(&self.config.projects, plan::PROJECT_PROPS).await?,
                    summaries: resolve(&self.config.summaries, plan::SUMMARY_PROPS).await?,
                })
            })
            .await
    }

    /// The last run's report.
    pub fn last_report(&self) -> anyhow::Result<Option<Report>> {
        Ok(self
            .store()
            .get("last_run")?
            .and_then(|v| serde_json::from_str(&v).ok()))
    }

    /// Runs one sync. `days` overrides how far back entries are read by
    /// start date.
    pub async fn sync(&self, dry_run: bool, days: Option<u32>) -> Report {
        let _one = self.running.lock().await;
        let now = Utc::now();
        let mut report = Report {
            started_at: Some(now),
            dry_run,
            ..Report::default()
        };
        if let Err(e) = self.sync_into(now, dry_run, days, &mut report).await {
            report.error = Some(format!("{e:#}"));
        }
        report.finished_at = Some(Utc::now());
        if !dry_run {
            let saved = serde_json::to_string(&report).unwrap_or_default();
            let st = self.store();
            if let Err(e) = db::blocking(move || st.set("last_run", &saved)).await {
                tracing::warn!(error = %e, "cannot save the time-tracking report");
            }
        }
        report
    }

    /// The job's tables, for the blocking pool.
    fn store(&self) -> Store {
        Store(self.db.clone())
    }

    async fn sync_into(
        &self,
        now: DateTime<Utc>,
        dry_run: bool,
        days: Option<u32>,
        report: &mut Report,
    ) -> anyhow::Result<()> {
        let st = self.store();
        let (cursor, last_wide) = db::blocking(move || -> anyhow::Result<_> {
            Ok((st.instant("cursor")?, st.instant("last_wide")?))
        })
        .await?;
        let oldest = now - TimeDelta::days(i64::from(MAX_DAYS));
        let cursor = cursor.unwrap_or(now - FIRST_CURSOR).max(oldest);
        let wide = days.is_none() && last_wide.is_none_or(|t| now - t >= WEEKLY);
        report.days = days
            .unwrap_or(if wide {
                self.config.weekly_days
            } else {
                self.config.window_days
            })
            .min(MAX_DAYS);

        // Toggl first: a failure here leaves Notion alone.
        let ws = self.config.workspace;
        let workspace = self
            .workspace
            .get_or_try_init(|| self.toggl.workspace(ws))
            .await?
            .clone();
        let projects = self.toggl.projects(ws).await?;
        let clients = self.toggl.clients(ws).await?;
        let changed = self.toggl.entries_since(cursor).await?;
        let from = now - TimeDelta::days(i64::from(report.days));
        let started = self
            .toggl
            .entries_between(from, now + TimeDelta::days(1))
            .await?;
        let newest = changed.iter().map(|e| e.at).max();
        let entries = plan::merge([changed, started]);
        let names = plan::TogglNames {
            workspace,
            projects: projects.into_iter().map(|p| (p.id, p)).collect(),
            clients: clients.into_iter().map(|c| (c.id, c)).collect(),
        };

        let sources = self.sources().await?.clone();
        let client = self.notion()?;
        let rows = plan::NotionRows {
            entries: read_all(client, &sources.entries).await?,
            projects: read_all(client, &sources.projects).await?,
            summaries: read_all(client, &sources.summaries).await?,
            entries_source: sources.entries.id.clone(),
            summaries_source: sources.summaries.id.clone(),
        };
        let plan = plan::plan(&entries, &names, &rows, self.tz, now);
        report.counts = plan.counts.clone();
        if dry_run {
            report.writes = plan.writes;
            return Ok(());
        }

        let (sent, failed) = self.send(&plan.writes, now).await?;
        report.sent = sent;
        report.failed = failed;
        let (st, mirror) = (self.store(), plan.entries);
        let next = newest.map_or(now, |t| t.max(cursor)) - OVERLAP;
        db::blocking(move || -> anyhow::Result<()> {
            st.save_mirror(&mirror)?;
            // A failed write is planned again by the next run only if
            // Toggl shows it again, so the cursor waits.
            if failed == 0 && next > cursor {
                st.set("cursor", &stamp(next))?;
            }
            if wide && failed == 0 {
                st.set("last_wide", &stamp(now))?;
            }
            Ok(())
        })
        .await?;
        Ok(())
    }

    /// Queues `writes` and sends them. Returns how many were sent and how
    /// many failed.
    async fn send(&self, writes: &[Write], now: DateTime<Utc>) -> anyhow::Result<(usize, usize)> {
        let q = queue(self.account());
        if !self.hub.is_writable(self.account()) {
            let (outbox, c) = (self.outbox.clone(), q.clone());
            db::blocking(move || outbox.cancel_pending(&c, "notion account is read-only")).await?;
            if writes.is_empty() {
                return Ok((0, 0));
            }
            bail!(
                "notion account {:?} is read-only; {} write(s) not sent",
                self.account(),
                writes.len()
            );
        }
        let (outbox, c, ws, run) = (self.outbox.clone(), q.clone(), writes.to_vec(), stamp(now));
        db::blocking(move || -> anyhow::Result<()> {
            // Whatever an earlier run left is planned again by this one.
            outbox.cancel_pending(&c, "superseded by a newer time-tracking run")?;
            for (i, w) in ws.iter().enumerate() {
                outbox.enqueue(&NewEntry {
                    idempotency_key: &format!("time:{run}:{i}"),
                    connector: &c,
                    action: w.action(),
                    payload: &serde_json::to_value(w)?,
                })?;
            }
            Ok(())
        })
        .await?;
        let (mut sent, mut failed) = (0, 0);
        loop {
            let (outbox, c) = (self.outbox.clone(), q.clone());
            let claimed = db::blocking(move || outbox.claim(Some(&c), 1, LEASE)).await?;
            let Some(entry) = claimed.into_iter().next() else {
                break;
            };
            if self.send_one(&q, entry).await {
                sent += 1;
            } else {
                failed += 1;
            }
        }
        Ok((sent, failed))
    }

    async fn send_one(&self, queue: &str, entry: Entry) -> bool {
        let claim = entry.claim();
        let result = match serde_json::from_value::<Write>(entry.payload.clone()) {
            Ok(w) => tokio::time::timeout(WRITE_DEADLINE, self.dispatch(&w))
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("write did not finish in time")))
                .map(|page| (w, page)),
            Err(e) => Err(anyhow::anyhow!("bad payload: {e}")),
        };
        let outbox = self.outbox.clone();
        let (q, action) = (queue.to_owned(), entry.action.clone());
        match result {
            Ok((w, page)) => {
                let detail = json!({ "label": w.label, "changed": w.changed });
                let done = db::blocking(move || {
                    outbox.complete(
                        claim,
                        &AuditRecord {
                            connector: &q,
                            action: &action,
                            target: Some(&page),
                            detail: Some(&detail),
                        },
                    )
                })
                .await;
                if let Err(e) = done {
                    tracing::error!(error = %e, "cannot complete a time-tracking write");
                }
                true
            }
            Err(e) => {
                let msg = format!("{e:#}");
                tracing::warn!(outbox = claim.id(), error = %msg, "time-tracking write failed; the next run plans it again");
                let _ = db::blocking(move || outbox.fail(claim, &msg, Retry::Never)).await;
                false
            }
        }
    }

    /// Sends one write; returns the page written.
    async fn dispatch(&self, w: &Write) -> anyhow::Result<String> {
        let client = self.notion()?;
        match &w.op {
            plan::Op::Update { page } => {
                client
                    .update_page(page, &json!({ "properties": w.properties }))
                    .await?;
                Ok(page.clone())
            }
            plan::Op::Archive { page } => {
                client
                    .update_page(page, &json!({ "in_trash": true }))
                    .await?;
                Ok(page.clone())
            }
            plan::Op::Create {
                data_source,
                lookup,
            } => {
                let s = self.sources().await?;
                let props = [&s.entries, &s.projects, &s.summaries]
                    .into_iter()
                    .find(|s| s.id == *data_source)
                    .map(|s| s.props.clone())
                    .unwrap_or_default();
                let query = Query {
                    filter: Some(lookup.clone()),
                    page_size: Some(1),
                    filter_properties: props,
                    ..Query::default()
                };
                let found = client.query_data_source(data_source, &query, None).await?;
                if let Some(p) = found.results.first() {
                    client
                        .update_page(&p.id, &json!({ "properties": w.properties }))
                        .await?;
                    return Ok(p.id.clone());
                }
                let body = json!({
                    "parent": { "type": "data_source_id", "data_source_id": data_source },
                    "properties": w.properties,
                });
                match client.create_page(&body).await {
                    Ok(p) => Ok(p.id),
                    Err(e @ NotionError::Api { .. } | e @ NotionError::Decode { .. })
                        if e.committed_id().is_some() =>
                    {
                        Ok(e.committed_id().expect("checked").to_owned())
                    }
                    Err(e) => Err(e.into()),
                }
            }
        }
    }

    /// Runs every [`INTERVAL`], the first time shortly after the hub starts.
    pub async fn run(self: Arc<Self>) {
        tokio::time::sleep(FIRST_RUN).await;
        loop {
            let r = self.sync(false, None).await;
            match &r.error {
                Some(e) => tracing::warn!(error = %e, "time tracking sync failed"),
                None => tracing::info!(
                    days = r.days,
                    seen = r.counts.seen,
                    created = r.counts.entries.created,
                    updated = r.counts.entries.updated,
                    archived = r.counts.entries.archived,
                    projects = r.counts.projects.updated,
                    summaries = r.counts.summaries.created + r.counts.summaries.updated,
                    sent = r.sent,
                    failed = r.failed,
                    "time tracking synced"
                ),
            }
            if !r.counts.projects_without_page.is_empty() {
                tracing::warn!(projects = ?r.counts.projects_without_page, "Toggl projects without a row in the projects database");
            }
            tokio::time::sleep(INTERVAL).await;
        }
    }
}

/// Every row of a data source, a batch at a time, with only the properties
/// the plan reads and without their raw JSON: the hub runs under a tight
/// memory limit.
async fn read_all(client: &NotionClient, source: &Source) -> anyhow::Result<Vec<Page>> {
    let query = Query {
        page_size: Some(100),
        filter_properties: source.props.clone(),
        ..Query::default()
    };
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let batch = client
            .query_data_source(&source.id, &query, cursor.as_deref())
            .await?;
        out.extend(batch.results.into_iter().map(|mut p| {
            p.raw_properties = Default::default();
            p.property_ids = Default::default();
            p
        }));
        match (batch.has_more, batch.next_cursor) {
            (true, Some(c)) => cursor = Some(c),
            _ => break,
        }
    }
    out.shrink_to_fit();
    Ok(out)
}

fn stamp(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// The job's own tables.
struct Store(Db);

impl Store {
    fn get(&self, key: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .0
            .conn()?
            .query_row("SELECT value FROM time_state WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    fn set(&self, key: &str, value: &str) -> anyhow::Result<()> {
        self.0.conn()?.execute(
            "INSERT INTO time_state (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    fn instant(&self, key: &str) -> anyhow::Result<Option<DateTime<Utc>>> {
        Ok(self
            .get(key)?
            .and_then(|v| DateTime::parse_from_rfc3339(&v).ok())
            .map(|t| t.with_timezone(&Utc)))
    }

    /// Replaces the mirror with `rows` (those with a Toggl id).
    fn save_mirror(&self, rows: &[EntryRow]) -> anyhow::Result<()> {
        let mut conn = self.0.conn()?;
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM time_entries", [])?;
        {
            let mut ins = tx.prepare(
                "INSERT OR REPLACE INTO time_entries (toggl_id, page_id, date, start, stop, seconds,
                     description, project, project_id, client, billable, tags)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            )?;
            for r in rows {
                let Some(id) = r.toggl_id else { continue };
                ins.execute(params![
                    id,
                    r.page,
                    r.date.map(|d| d.to_string()),
                    r.start.map(stamp),
                    r.stop.map(stamp),
                    r.seconds,
                    r.description,
                    r.project,
                    r.project_id,
                    r.client,
                    r.billable,
                    serde_json::to_string(&r.tags)?,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

/// How many entries the mirror holds per project, for `status`.
fn mirror_counts(db: &Db) -> anyhow::Result<HashMap<String, (i64, i64)>> {
    let conn = db.conn()?;
    let mut st =
        conn.prepare("SELECT project, COUNT(*), SUM(seconds) FROM time_entries GROUP BY project")?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?))))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn print_report(r: &Report) {
    let c = &r.counts;
    println!(
        "{}read {} Toggl entries ({} days back); entries: {} created, {} updated, {} archived, {} unchanged, {} running, {} deleted before they reached Notion",
        if r.dry_run { "dry run: " } else { "" },
        c.seen,
        r.days,
        c.entries.created,
        c.entries.updated,
        c.entries.archived,
        c.entries.unchanged,
        c.running,
        c.deleted_unknown,
    );
    println!(
        "projects: {} updated, {} unchanged; summaries: {} created, {} updated, {} unchanged",
        c.projects.updated,
        c.projects.unchanged,
        c.summaries.created,
        c.summaries.updated,
        c.summaries.unchanged,
    );
    if !c.projects_without_page.is_empty() {
        println!(
            "Toggl projects without a row in the projects database: {}",
            c.projects_without_page
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    for w in &r.writes {
        println!(
            "  {:<20} {}  [{}]",
            w.action(),
            w.label,
            w.changed.join(", ")
        );
    }
    if !r.dry_run {
        println!("sent {}, failed {}", r.sent, r.failed);
    }
    if let Some(e) = &r.error {
        println!("error: {e}");
    }
}

pub async fn run(cmd: TimeCommand, tt: Arc<TimeTracking>) -> anyhow::Result<()> {
    match cmd {
        TimeCommand::Sync { dry_run, days } => {
            let r = tt.sync(dry_run, days).await;
            print_report(&r);
            if r.error.is_some() || r.failed > 0 {
                bail!("the sync did not finish cleanly");
            }
        }
        TimeCommand::Status => {
            match tt.last_report()? {
                Some(r) => {
                    println!(
                        "last run: {} → {}",
                        r.started_at.map(stamp).unwrap_or_default(),
                        r.finished_at.map(stamp).unwrap_or_default()
                    );
                    print_report(&r);
                }
                None => println!("no run yet"),
            }
            for (k, label) in [
                ("cursor", "changes read up to"),
                ("last_wide", "last weekly run"),
            ] {
                if let Some(t) = tt.store().instant(k)? {
                    println!("{label}: {}", stamp(t));
                }
            }
            let mut counts: Vec<_> = mirror_counts(&tt.db)?.into_iter().collect();
            counts.sort();
            for (project, (n, secs)) in counts {
                println!(
                    "  {project:<24} {n:>5} entries  {:>8.1} h",
                    secs as f64 / 3600.0
                );
            }
        }
    }
    Ok(())
}
