//! Calendars (ADR 0016): Notion calendar databases and shown Google
//! calendars synced into the meeting cache ([`crate::meetings`]), writes to
//! either through the outbox, and the one-way projection of Notion entries
//! into a dedicated Google calendar.
//!
//! - **Reads.** Notion calendars sync like task databases: incremental by
//!   `last_edited_time` every [`SYNC_INTERVAL`], a full pass every
//!   [`FULL_RESYNC`] or when the people/project directory changed. Shown
//!   Google calendars are read whole (a window around today, recurring
//!   events expanded) every [`GOOGLE_INTERVAL`].
//! - **Writes** go through the outbox under `notion-calendar:<account>`
//!   (Notion entries; `notion:<account>` is the task queue) and
//!   `google:<account>` (Google entries and the projection), with the
//!   audit log, like every external write.
//! - **The projection** compares what the projection calendar should hold
//!   with what was sent (the `projection` table, a hash per body) and only
//!   queues changes. Every [`CHECK_INTERVAL`] it also lists the events
//!   Atrium owns there, re-sends missing or edited ones, deletes orphans
//!   and retries failures. A pass that would delete more than half of the
//!   projected events (and more than [`MASS_DELETE_MIN`]) is refused.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Context, bail};
use atrium_core::api::{HubEvent, WriteStatus, database_ref, meeting_ref};
use atrium_core::config::{Config, GoogleAccount as GoogleConfig, Projection};
use atrium_core::connector::EventChanges;
use atrium_core::model::{
    ContainerRef, Event, EventDraft, EventKind, EventPatch, PersonId, SourceRef,
};
use atrium_google::client::EventQuery;
use atrium_google::convert;
use atrium_google::{CalendarClient, GoogleError, ServiceAccountKey};
use atrium_store::audit::AuditRecord;
use atrium_store::outbox::{Claim, Enqueued, Entry, NewEntry, Outbox, Retry, Status};
use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::Tz;
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::db;
use crate::events::Bus;
use crate::meetings::{self, Cache, MeetingFilter, ProjectionRow, ProjectionState};
use crate::registry::Registry;

/// Pause between two passes over the Notion calendars.
pub const SYNC_INTERVAL: Duration = Duration::from_secs(60);
/// How often each Notion calendar gets a full sync (the only way removals
/// without an edit are seen).
pub const FULL_RESYNC: TimeDelta = TimeDelta::hours(1);
/// How often shown Google calendars are read.
pub const GOOGLE_INTERVAL: TimeDelta = TimeDelta::minutes(5);
/// The window shown Google calendars are read in, around today.
pub const GOOGLE_PAST: TimeDelta = TimeDelta::days(14);
pub const GOOGLE_FUTURE: TimeDelta = TimeDelta::days(120);
/// How often the projection calendar is checked for drift.
pub const CHECK_INTERVAL: TimeDelta = TimeDelta::hours(6);
/// Deleting more than this many projected events at once, and more than
/// half of them, needs `--allow-deletes`.
pub const MASS_DELETE_MIN: usize = 10;
/// Upper bound for one write, including the clients' own retries.
const DISPATCH_DEADLINE: Duration = Duration::from_secs(300);
const LEASE: Duration = Duration::from_secs(600);

/// Outbox connector of Notion calendar writes for `account`.
pub fn notion_queue(account: &str) -> String {
    format!("notion-calendar:{account}")
}

/// Outbox connector of Google writes for `account`.
pub fn google_queue(account: &str) -> String {
    format!("google:{account}")
}

/// What a queued calendar write does. Stored as the outbox payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CalendarWrite {
    Create {
        draft: EventDraft,
    },
    Update {
        event: SourceRef,
        patch: EventPatch,
    },
    Delete {
        event: SourceRef,
    },
    /// Adds a section to a Notion entry's page: a meeting note's summary
    /// under "AI Summary" (ADR 0030).
    AddSection {
        event: SourceRef,
        heading: String,
        markdown: String,
    },
    /// Writes the projected copy of a Notion entry.
    Project {
        calendar: String,
        id: String,
        source: String,
        body: Value,
    },
    /// Deletes a projected copy.
    Unproject {
        calendar: String,
        id: String,
        source: String,
    },
}

impl CalendarWrite {
    pub fn action(&self) -> &'static str {
        match self {
            Self::Create { .. } => "meeting.create",
            Self::Update { .. } => "meeting.update",
            Self::Delete { .. } => "meeting.delete",
            Self::AddSection { .. } => "meeting.add_section",
            Self::Project { .. } => "calendar.upsert",
            Self::Unproject { .. } => "calendar.delete",
        }
    }

    /// The calendar the write lands in.
    fn target(&self, google_account: Option<&str>) -> Option<ContainerRef> {
        match self {
            Self::Create { draft } => draft.target.clone(),
            Self::Update { event, .. }
            | Self::Delete { event }
            | Self::AddSection { event, .. } => Some(event.container.clone()),
            Self::Project { calendar, .. } | Self::Unproject { calendar, .. } => google_account
                .map(|a| ContainerRef {
                    connector: atrium_google::CONNECTOR_ID.into(),
                    account: a.into(),
                    container_id: calendar.clone(),
                }),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Queued {
    #[serde(flatten)]
    write: CalendarWrite,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    actor: Option<String>,
}

/// What happened to one outbox entry when it was sent.
#[derive(Debug, Clone)]
pub enum Sent {
    /// Written; the entry as it is now (None after a delete).
    Done(Option<Box<Event>>),
    WillRetry(String),
    GaveUp(String),
}

#[derive(Debug)]
pub struct SendReport {
    pub outbox_id: i64,
    pub action: String,
    pub sent: Sent,
}

/// A calendar's name, time zone and what can be written there.
#[derive(Debug, Clone)]
pub struct CalInfo {
    pub name: String,
    pub tz: Tz,
    /// Entries can be created here (writable account and mapping/calendar).
    pub writable: bool,
    /// Optional fields entries here can have.
    pub fields: Vec<&'static str>,
}

struct Google {
    config: GoogleConfig,
    client: CalendarClient,
}

pub struct Calendars {
    notion: Arc<crate::notion::Hub>,
    google: Vec<Google>,
    cache: Cache,
    outbox: Outbox,
    events: Option<Bus>,
    registry: Arc<RwLock<Registry>>,
    timezone: Tz,
    info: RwLock<HashMap<ContainerRef, CalInfo>>,
    flushing: tokio::sync::Mutex<()>,
    planning: tokio::sync::Mutex<()>,
    /// Wakes the background loop to run the projection (after a write).
    wake: tokio::sync::Notify,
}

fn google_container(account: &str, calendar: &str) -> ContainerRef {
    ContainerRef {
        connector: atrium_google::CONNECTOR_ID.into(),
        account: account.into(),
        container_id: calendar.into(),
    }
}

/// How the outbox treats a failed calendar write.
fn retry_for(e: &anyhow::Error) -> Retry {
    if let Some(g) = e.downcast_ref::<GoogleError>() {
        return if g.is_transient() {
            Retry::Backoff
        } else {
            Retry::Never
        };
    }
    use atrium_core::Error as E;
    match e.downcast_ref::<E>() {
        Some(E::RateLimited(secs)) => Retry::After(Duration::from_secs(*secs)),
        Some(E::NeedsReconciliation(_)) => Retry::After(Duration::from_secs(60)),
        Some(E::Config(_) | E::NotFound(_) | E::Mapping(_)) => Retry::Never,
        _ => Retry::Backoff,
    }
}

impl Calendars {
    /// Builds the Google clients from the config (reading each key from
    /// its env var). Notion calendars come from `notion`'s mappings.
    pub fn open(
        config: &Config,
        notion: Arc<crate::notion::Hub>,
        cache: Cache,
        outbox: Outbox,
        registry: Arc<RwLock<Registry>>,
        timezone: Tz,
    ) -> anyhow::Result<Self> {
        let mut google = Vec::new();
        for a in &config.google {
            let text = atrium_core::config::secret(&a.credentials_env)?;
            let key = ServiceAccountKey::parse(&text)
                .with_context(|| format!("google account {:?}", a.id))?;
            google.push((a.clone(), CalendarClient::for_key(key, a.writable)));
        }
        Ok(Self::with_google(
            notion, google, cache, outbox, registry, timezone,
        ))
    }

    fn with_google(
        notion: Arc<crate::notion::Hub>,
        google: Vec<(GoogleConfig, CalendarClient)>,
        cache: Cache,
        outbox: Outbox,
        registry: Arc<RwLock<Registry>>,
        timezone: Tz,
    ) -> Self {
        Self {
            notion,
            google: google
                .into_iter()
                .map(|(config, client)| Google { config, client })
                .collect(),
            cache,
            outbox,
            events: None,
            registry,
            timezone,
            info: RwLock::new(HashMap::new()),
            flushing: tokio::sync::Mutex::new(()),
            planning: tokio::sync::Mutex::new(()),
            wake: tokio::sync::Notify::new(),
        }
    }

    /// A hub around prepared Google clients (tests).
    #[cfg(test)]
    pub fn for_tests(
        notion: Arc<crate::notion::Hub>,
        google: Vec<(GoogleConfig, CalendarClient)>,
        cache: Cache,
        outbox: Outbox,
        registry: Arc<RwLock<Registry>>,
        timezone: Tz,
    ) -> Self {
        Self::with_google(notion, google, cache, outbox, registry, timezone)
    }

    pub fn with_events(mut self, events: Bus) -> Self {
        self.events = Some(events);
        self
    }

    pub fn cache(&self) -> &Cache {
        &self.cache
    }

    pub fn outbox(&self) -> &Outbox {
        &self.outbox
    }

    fn emit(&self, e: HubEvent) {
        if let Some(b) = &self.events {
            b.emit(e);
        }
    }

    fn registry(&self) -> Registry {
        self.registry.read().expect("registry lock").clone()
    }

    fn google(&self, account: &str) -> Option<&Google> {
        self.google.iter().find(|g| g.config.id == account)
    }

    fn projection(&self) -> Option<(&Google, &Projection)> {
        self.google
            .iter()
            .find_map(|g| g.config.projection.as_ref().map(|p| (g, p)))
    }

    /// Every account calendar entries can belong to: Notion and Google ids.
    pub fn accounts(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .notion
            .accounts()
            .iter()
            .map(|a| a.id.clone())
            .collect();
        for g in &self.google {
            if !out.contains(&g.config.id) {
                out.push(g.config.id.clone());
            }
        }
        out
    }

    /// Every calendar: mapped Notion calendars and shown Google ones.
    pub fn containers(&self) -> Vec<ContainerRef> {
        let mut out = self.notion.connector().event_containers();
        for g in &self.google {
            for s in &g.config.show {
                out.push(google_container(&g.config.id, &s.calendar));
            }
        }
        out
    }

    /// What is known about a calendar (filled by sync passes); a default
    /// from the config until then.
    pub fn info(&self, c: &ContainerRef) -> Option<CalInfo> {
        if let Some(i) = self.info.read().expect("info lock").get(c) {
            return Some(i.clone());
        }
        if c.connector == atrium_google::CONNECTOR_ID {
            let g = self.google(&c.account)?;
            let s = g
                .config
                .show
                .iter()
                .find(|s| s.calendar == c.container_id)?;
            return Some(CalInfo {
                name: s.name.clone().unwrap_or_else(|| s.calendar.clone()),
                tz: self.timezone,
                writable: g.config.writable && s.writable,
                fields: vec!["location"],
            });
        }
        self.containers().contains(c).then(|| CalInfo {
            name: c.container_id.clone(),
            tz: self.timezone,
            writable: false,
            fields: Vec::new(),
        })
    }

    /// Calendar info, reading a Notion calendar's mapping when needed.
    pub async fn info_fresh(&self, c: &ContainerRef) -> Option<CalInfo> {
        if c.connector == atrium_notion::client::CONNECTOR_ID {
            self.refresh_notion_info(c).await.ok();
        }
        self.info(c)
    }

    async fn refresh_notion_info(&self, c: &ContainerRef) -> atrium_core::Result<CalInfo> {
        let m = self.notion.connector().event_mapper(c).await?;
        let info = CalInfo {
            name: m.schema().name.clone(),
            tz: m.timezone(),
            writable: self.notion.is_writable(&c.account) && m.can_write(),
            fields: m.fields(),
        };
        self.info
            .write()
            .expect("info lock")
            .insert(c.clone(), info.clone());
        Ok(info)
    }

    /// Whether the hub may change or delete `e`.
    pub fn event_writable(&self, e: &Event) -> bool {
        let c = &e.source.container;
        let Some(info) = self.info(c) else {
            return false;
        };
        if c.connector != atrium_google::CONNECTOR_ID {
            return info.writable;
        }
        let atrium = self.google(&c.account).map(|g| g.client.client_email());
        info.writable && convert::is_editable(e, &c.container_id, atrium)
    }

    /// The project a Notion calendar belongs to, if exactly one lists it.
    pub fn calendar_project(&self, c: &ContainerRef) -> Option<String> {
        let reg = self.registry();
        let mut owners = reg
            .projects
            .iter()
            .filter(|p| p.calendar_containers.iter().any(|x| x == c));
        match (owners.next(), owners.next()) {
            (Some(p), None) => Some(p.id.clone()),
            _ => None,
        }
    }

    // ---- Sync ----

    /// One pass over every Notion calendar. Returns the calendars whose
    /// entries changed and the errors, by calendar.
    pub async fn sync_notion(&self, now: DateTime<Utc>) -> PassReport {
        let mut report = PassReport::default();
        let containers = self.notion.connector().event_containers();
        let (cache, keep) = (self.cache.clone(), containers.clone());
        match db::blocking(move || cache.retain_containers("notion", &keep)).await {
            Ok(dropped) => report.changed.extend(dropped),
            Err(e) => report.errors.push((None, format!("{e:#}"))),
        }
        let directory = crate::sync::directory_fingerprint(&self.registry());
        for c in containers {
            match self.sync_notion_one(&c, &directory, now).await {
                Ok(true) => report.changed.push(c),
                Ok(false) => {}
                Err(e) => {
                    if matches!(
                        e.downcast_ref::<atrium_core::Error>(),
                        Some(atrium_core::Error::Mapping(_))
                    ) {
                        self.notion.connector().invalidate_schema(&c);
                    }
                    let (cache, cc, msg) = (self.cache.clone(), c.clone(), format!("{e:#}"));
                    let _ = db::blocking(move || cache.record_error(&cc, &msg, now)).await;
                    report.errors.push((Some(c), format!("{e:#}")));
                }
            }
        }
        report
    }

    async fn sync_notion_one(
        &self,
        c: &ContainerRef,
        directory: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<bool> {
        self.refresh_notion_info(c).await?;
        let (cache, cc) = (self.cache.clone(), c.clone());
        let (state, mark) =
            db::blocking(move || -> anyhow::Result<_> { Ok((cache.state(&cc)?, cache.mark()?)) })
                .await?;
        let cursor = state.as_ref().and_then(|s| s.cursor.clone());
        let full = cursor.is_none()
            || state.as_ref().is_none_or(|s| {
                s.directory.as_deref() != Some(directory)
                    || s.last_full_sync_at.is_none_or(|t| now - t >= FULL_RESYNC)
            });
        let mut changed = 0;
        let cache = &self.cache;
        let mut on_batch = |batch: EventChanges| {
            changed += db::in_place(|| cache.apply(c, &batch, mark))
                .map_err(|e| atrium_core::Error::Unavailable(format!("meeting cache: {e:#}")))?;
            Ok(())
        };
        let since = if full { None } else { cursor.as_ref() };
        self.notion
            .connector()
            .event_changes_paged(c, since, &mut on_batch)
            .await?;
        let (cache, cc, dir) = (self.cache.clone(), c.clone(), directory.to_owned());
        if full {
            changed += db::blocking(move || cache.finish_full(&cc, mark, &dir, now)).await?;
        } else {
            db::blocking(move || cache.finish_incremental(&cc, now)).await?;
        }
        Ok(changed > 0)
    }

    /// Reads every shown Google calendar.
    pub async fn sync_google(&self, now: DateTime<Utc>) -> PassReport {
        let mut report = PassReport::default();
        let keep = self
            .containers()
            .into_iter()
            .filter(|c| c.connector == atrium_google::CONNECTOR_ID)
            .collect::<Vec<_>>();
        let cache = self.cache.clone();
        match db::blocking(move || cache.retain_containers(atrium_google::CONNECTOR_ID, &keep))
            .await
        {
            Ok(dropped) => report.changed.extend(dropped),
            Err(e) => report.errors.push((None, format!("{e:#}"))),
        }
        let reg = self.registry();
        let person = |email: &str| -> Option<PersonId> {
            reg.people
                .iter()
                .find(|p| p.emails.iter().any(|e| e.eq_ignore_ascii_case(email)))
                .map(|p| p.id.clone())
        };
        for g in &self.google {
            for s in &g.config.show {
                let c = google_container(&g.config.id, &s.calendar);
                match self.sync_google_one(g, s, &c, &person, now).await {
                    Ok(true) => report.changed.push(c),
                    Ok(false) => {}
                    Err(e) => {
                        let (cache, cc, msg) = (self.cache.clone(), c.clone(), format!("{e:#}"));
                        let _ = db::blocking(move || cache.record_error(&cc, &msg, now)).await;
                        report.errors.push((Some(c), format!("{e:#}")));
                    }
                }
            }
        }
        report
    }

    async fn sync_google_one(
        &self,
        g: &Google,
        s: &atrium_core::config::ShownCalendar,
        c: &ContainerRef,
        person: &(dyn Fn(&str) -> Option<PersonId> + Sync),
        now: DateTime<Utc>,
    ) -> anyhow::Result<bool> {
        let known = self.info.read().expect("info lock").contains_key(c);
        if !known {
            let meta = g.client.calendar(&s.calendar).await?;
            let tz = meta
                .time_zone
                .as_deref()
                .and_then(|z| z.parse().ok())
                .unwrap_or(self.timezone);
            let name = s.name.clone().unwrap_or_else(|| {
                Some(meta.summary)
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| s.calendar.clone())
            });
            self.info.write().expect("info lock").insert(
                c.clone(),
                CalInfo {
                    name,
                    tz,
                    writable: g.config.writable && s.writable,
                    fields: vec!["location"],
                },
            );
        }
        let q = EventQuery {
            time_min: Some(now - GOOGLE_PAST),
            time_max: Some(now + GOOGLE_FUTURE),
            single_events: true,
            ..EventQuery::default()
        };
        let (items, role) = g.client.list_events_role(&s.calendar, &q).await?;
        // Google may share the calendar read-only though the config says
        // writable: then Atrium offers no edits it would refuse with a 403.
        if let Some(role) = role {
            let shared = atrium_google::client::can_write(&role);
            let mut info = self.info.write().expect("info lock");
            if let Some(i) = info.get_mut(c) {
                if i.writable && !shared {
                    tracing::warn!(
                        account = %c.account,
                        calendar = %s.calendar,
                        access = %role,
                        "google calendar is marked writable but shared read-only with the service account; share it with \"Make changes to events\""
                    );
                }
                i.writable = g.config.writable && s.writable && shared;
            }
        }
        let upserted: Vec<Event> = items
            .iter()
            .filter_map(|v| convert::to_event(c, v, person))
            .collect();
        let (cache, cc) = (self.cache.clone(), c.clone());
        db::blocking(move || -> anyhow::Result<bool> {
            let mark = cache.mark()?;
            let batch = EventChanges {
                upserted,
                removed: Vec::new(),
                cursor: meetings::ts(now),
            };
            let changed = cache.apply(&cc, &batch, mark)?;
            let gone = cache.finish_full(&cc, mark, "", now)?;
            Ok(changed + gone > 0)
        })
        .await
    }

    fn announce(&self, report: &PassReport) {
        for c in &report.changed {
            self.emit(HubEvent::MeetingsChanged {
                account: c.account.clone(),
                calendar: database_ref(c),
                meeting: None,
            });
        }
    }

    // ---- Writes ----

    /// The outbox connector a write to `target` goes to.
    pub fn queue_for(target: &ContainerRef) -> String {
        if target.connector == atrium_google::CONNECTOR_ID {
            google_queue(&target.account)
        } else {
            notion_queue(&target.account)
        }
    }

    /// Queues a write as `actor`. Idempotent on `key`.
    pub fn queue(&self, write: &CalendarWrite, key: &str, actor: &str) -> anyhow::Result<Enqueued> {
        let target = write
            .target(self.projection().map(|(g, _)| g.config.id.as_str()))
            .context("the write names no calendar")?;
        let connector = Self::queue_for(&target);
        let mut payload = serde_json::to_value(write)?;
        payload["actor"] = actor.into();
        Ok(self.outbox.enqueue(&NewEntry {
            idempotency_key: key,
            connector: &connector,
            action: write.action(),
            payload: &payload,
        })?)
    }

    /// Every queue the calendars write through.
    fn queues(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .notion
            .accounts()
            .iter()
            .map(|a| notion_queue(&a.id))
            .collect();
        out.extend(self.google.iter().map(|g| google_queue(&g.config.id)));
        out
    }

    /// Sends what is due in every calendar queue.
    pub async fn flush_all(&self) -> Vec<SendReport> {
        let mut out = Vec::new();
        for q in self.queues() {
            out.extend(self.flush(&q).await);
        }
        for r in &out {
            match &r.sent {
                Sent::Done(_) => {
                    tracing::info!(outbox = r.outbox_id, action = %r.action, "calendar write sent")
                }
                Sent::WillRetry(e) => {
                    tracing::warn!(outbox = r.outbox_id, error = %e, "calendar write failed, will retry")
                }
                Sent::GaveUp(e) => {
                    tracing::error!(outbox = r.outbox_id, error = %e, "calendar write failed, gave up")
                }
            }
        }
        out
    }

    /// Sends every due write queued under `queue`, one claim at a time.
    pub async fn flush(&self, queue: &str) -> Vec<SendReport> {
        let _one = self.flushing.lock().await;
        let mut out = Vec::new();
        let (kind, account) = queue.split_once(':').unwrap_or((queue, ""));
        let writable = match kind {
            "google" => self.google(account).is_some_and(|g| g.config.writable),
            _ => self.notion.is_writable(account),
        };
        if !writable {
            let (outbox, q) = (self.outbox.clone(), queue.to_owned());
            match db::blocking(move || outbox.cancel_pending(&q, "the account is read-only")).await
            {
                Ok(n) if n > 0 => {
                    tracing::error!(queue, n, "failed queued writes for a read-only account")
                }
                Ok(_) => {}
                Err(e) => tracing::error!(queue, error = %e, "cannot fail queued writes"),
            }
            return out;
        }
        loop {
            let (outbox, q) = (self.outbox.clone(), queue.to_owned());
            let claimed = match db::blocking(move || outbox.claim(Some(&q), 1, LEASE)).await {
                Ok(c) => c,
                Err(e) => {
                    tracing::error!(queue, error = %e, "cannot claim calendar writes");
                    break;
                }
            };
            let Some(entry) = claimed.into_iter().next() else {
                break;
            };
            let (outbox_id, action) = (entry.id, entry.action.clone());
            let sent = match self.send(queue, kind, account, entry).await {
                Ok(s) => s,
                Err(e) => Sent::GaveUp(format!("{e:#}")),
            };
            out.push(SendReport {
                outbox_id,
                action,
                sent,
            });
        }
        out
    }

    async fn fail(&self, claim: Claim, error: String, retry: Retry) -> anyhow::Result<Status> {
        let outbox = self.outbox.clone();
        Ok(db::blocking(move || outbox.fail(claim, &error, retry)).await?)
    }

    async fn send(
        &self,
        queue: &str,
        kind: &str,
        account: &str,
        entry: Entry,
    ) -> anyhow::Result<Sent> {
        let claim = entry.claim();
        let Queued { write, actor } = match serde_json::from_value(entry.payload.clone()) {
            Ok(q) => q,
            Err(e) => {
                let msg = format!("bad payload: {e}");
                self.fail(claim, msg.clone(), Retry::Never).await?;
                return Ok(Sent::GaveUp(msg));
            }
        };
        // The write must land in the account and system it was queued for.
        let projection_account = self.projection().map(|(g, _)| g.config.id.clone());
        let target = write.target(projection_account.as_deref());
        let expected = if kind == "google" {
            atrium_google::CONNECTOR_ID
        } else {
            atrium_notion::client::CONNECTOR_ID
        };
        if !target
            .as_ref()
            .is_some_and(|t| t.connector == expected && t.account == account)
        {
            let msg = format!("write target {target:?} is not in {queue}");
            self.fail(claim, msg.clone(), Retry::Never).await?;
            bail!(msg);
        }
        let target = target.expect("checked");
        let dispatch = self.dispatch(&write, &target, &entry.idempotency_key);
        let result = tokio::time::timeout(DISPATCH_DEADLINE, dispatch)
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("write did not finish in time")));
        let is_projection = matches!(
            write,
            CalendarWrite::Project { .. } | CalendarWrite::Unproject { .. }
        );
        let sent = match result {
            Ok(event) => {
                let title = match (&event, &write) {
                    (Some(e), _) => e.title.clone(),
                    (None, CalendarWrite::Project { body, .. }) => {
                        body["summary"].as_str().unwrap_or_default().to_owned()
                    }
                    _ => String::new(),
                };
                let ext = match &write {
                    CalendarWrite::Update { event, .. }
                    | CalendarWrite::Delete { event }
                    | CalendarWrite::AddSection { event, .. } => event.external_id.clone(),
                    CalendarWrite::Project { id, .. } | CalendarWrite::Unproject { id, .. } => {
                        id.clone()
                    }
                    CalendarWrite::Create { .. } => event
                        .as_ref()
                        .map(|e| e.source.external_id.clone())
                        .unwrap_or_default(),
                };
                let detail = json!({
                    "title": title, "calendar": target.container_id, "actor": actor,
                    "source": match &write {
                        CalendarWrite::Project { source, .. } | CalendarWrite::Unproject { source, .. } => Some(source.clone()),
                        _ => None,
                    },
                });
                let (outbox, cache, q, action) = (
                    self.outbox.clone(),
                    self.cache.clone(),
                    queue.to_owned(),
                    entry.action.clone(),
                );
                let (ev, w) = (event.clone(), write.clone());
                db::blocking(move || -> anyhow::Result<()> {
                    outbox.complete(
                        claim,
                        &AuditRecord {
                            connector: &q,
                            action: &action,
                            target: Some(&ext),
                            detail: Some(&detail),
                        },
                    )?;
                    let cached = match (&w, &ev) {
                        (CalendarWrite::Project { .. } | CalendarWrite::Unproject { .. }, _) => {
                            cache.projection_sent(claim.id(), true, None)
                        }
                        (CalendarWrite::Delete { event }, _) => cache.remove(event).map(|_| ()),
                        (_, Some(e)) => cache.upsert(e).map(|_| ()),
                        _ => Ok(()),
                    };
                    if let Err(e) = cached {
                        // The next sync fixes the cache anyway.
                        tracing::warn!(error = %e, "cannot cache a calendar write");
                    }
                    Ok(())
                })
                .await?;
                Sent::Done(event.map(Box::new))
            }
            Err(e) => {
                let msg = format!("{e:#}");
                let status = self.fail(claim, msg.clone(), retry_for(&e)).await?;
                if is_projection && status == Status::Failed {
                    let (cache, m) = (self.cache.clone(), msg.clone());
                    let _ =
                        db::blocking(move || cache.projection_sent(claim.id(), false, Some(&m)))
                            .await;
                }
                match status {
                    Status::Pending => Sent::WillRetry(msg),
                    _ => Sent::GaveUp(msg),
                }
            }
        };
        if !is_projection {
            let done = matches!(sent, Sent::Done(_));
            if !matches!(sent, Sent::WillRetry(_)) {
                self.emit(HubEvent::WriteFinished {
                    outbox_id: claim.id(),
                    account: account.to_owned(),
                    status: if done {
                        WriteStatus::Sent
                    } else {
                        WriteStatus::Failed
                    },
                    task: None,
                });
            }
            if done {
                let meeting = match &write {
                    CalendarWrite::Update { event, .. } | CalendarWrite::Delete { event } => {
                        Some(meeting_ref(event))
                    }
                    _ => match &sent {
                        Sent::Done(Some(e)) => Some(meeting_ref(&e.source)),
                        _ => None,
                    },
                };
                self.emit(HubEvent::MeetingsChanged {
                    account: account.to_owned(),
                    calendar: database_ref(&target),
                    meeting,
                });
                if target.connector == atrium_notion::client::CONNECTOR_ID {
                    // The projection carries it to Google.
                    self.wake.notify_one();
                }
            }
        }
        Ok(sent)
    }

    async fn dispatch(
        &self,
        write: &CalendarWrite,
        target: &ContainerRef,
        key: &str,
    ) -> anyhow::Result<Option<Event>> {
        let notion = self.notion.connector();
        if target.connector == atrium_notion::client::CONNECTOR_ID {
            return Ok(match write {
                CalendarWrite::Create { draft } => Some(notion.create_event(draft, key).await?),
                CalendarWrite::Update { event, patch } => {
                    Some(notion.update_event(event, patch).await?)
                }
                CalendarWrite::Delete { event } => {
                    notion.delete_event(event).await?;
                    None
                }
                CalendarWrite::AddSection {
                    event,
                    heading,
                    markdown,
                } => {
                    notion.add_section(event, heading, markdown).await?;
                    notion.get_event(event).await?
                }
                _ => bail!("not a notion write"),
            });
        }
        let g = self
            .google(&target.account)
            .with_context(|| format!("unknown google account {:?}", target.account))?;
        if !g.config.writable {
            bail!(atrium_core::Error::Config(format!(
                "google account {:?} is read-only",
                target.account
            )));
        }
        let cal = &target.container_id;
        let tz = self.info(target).map_or(self.timezone, |i| i.tz);
        let reg = self.registry();
        let person = |email: &str| -> Option<PersonId> {
            reg.people
                .iter()
                .find(|p| p.emails.iter().any(|e| e.eq_ignore_ascii_case(email)))
                .map(|p| p.id.clone())
        };
        let read = |v: Value| {
            convert::to_event(target, &v, &person)
                .context("Google answered with an event Atrium cannot read")
        };
        Ok(match write {
            CalendarWrite::Create { draft } => {
                let v = g
                    .client
                    .put_event(
                        cal,
                        &convert::created_id(key),
                        &convert::insert_body(draft, tz),
                    )
                    .await?;
                Some(read(v)?)
            }
            CalendarWrite::Update { event, patch } => {
                let v = g
                    .client
                    .patch_event(cal, &event.external_id, &convert::patch_body(patch, tz))
                    .await?;
                Some(read(v)?)
            }
            CalendarWrite::Delete { event } => {
                g.client.delete_event(cal, &event.external_id).await?;
                None
            }
            CalendarWrite::Project { id, body, .. } => {
                g.client.put_event(cal, id, body).await?;
                None
            }
            CalendarWrite::Unproject { id, .. } => {
                g.client.delete_event(cal, id).await?;
                None
            }
            CalendarWrite::AddSection { .. } => bail!("sections are added to Notion pages only"),
        })
    }

    /// Flushes `queue` and reports on `outbox_id`, waiting up to `timeout`.
    /// The flush runs as its own task, so a slow write carries on.
    pub async fn send_now(
        self: &Arc<Self>,
        queue: &str,
        outbox_id: i64,
        timeout: Duration,
    ) -> anyhow::Result<(WriteStatus, Option<Event>, Option<String>)> {
        let (me, q) = (self.clone(), queue.to_owned());
        let flush = tokio::spawn(async move { me.flush(&q).await });
        if let Ok(Ok(reports)) = tokio::time::timeout(timeout, flush).await
            && let Some(r) = reports.into_iter().find(|r| r.outbox_id == outbox_id)
        {
            return Ok(match r.sent {
                Sent::Done(e) => (WriteStatus::Sent, e.map(|e| *e), None),
                Sent::WillRetry(e) => (WriteStatus::Queued, None, Some(e)),
                Sent::GaveUp(e) => (WriteStatus::Failed, None, Some(e)),
            });
        }
        let outbox = self.outbox.clone();
        let entry = db::blocking(move || outbox.get(outbox_id)).await?;
        Ok(match entry {
            Some(e) if e.status == Status::Done => (WriteStatus::Sent, None, None),
            Some(e) if e.status == Status::Failed => (WriteStatus::Failed, None, e.last_error),
            Some(e) => (WriteStatus::Queued, None, e.last_error),
            None => (
                WriteStatus::Failed,
                None,
                Some("the write is not in the outbox".into()),
            ),
        })
    }

    // ---- The projection ----

    /// Plans the projection and queues what changed. With `check`, also
    /// compares the projection calendar itself (drift, orphans, failures).
    /// `allow_deletes` lifts the mass-delete guard.
    pub async fn project(
        &self,
        check: bool,
        allow_deletes: bool,
    ) -> anyhow::Result<ProjectionReport> {
        let _one = self.planning.lock().await;
        let Some((g, p)) = self.projection() else {
            return Ok(ProjectionReport::default());
        };
        let account = g.config.id.clone();
        let target = database_ref(&google_container(&account, &p.calendar));
        let now = Utc::now();
        let from = now - TimeDelta::days(i64::from(p.past_days));
        let to = now + TimeDelta::days(i64::from(p.future_days));

        // Each Notion calendar's time zone, for timed entries.
        let containers = self.notion.connector().event_containers();
        let mut zones: HashMap<ContainerRef, Tz> = HashMap::new();
        for c in &containers {
            let tz = match self.info(c) {
                Some(i) if self.info.read().expect("info lock").contains_key(c) => i.tz,
                _ => self
                    .refresh_notion_info(c)
                    .await
                    .map_or(self.timezone, |i| i.tz),
            };
            zones.insert(c.clone(), tz);
        }
        let owned = if check {
            let q = EventQuery {
                time_min: Some(from),
                private_property: Some(convert::OWNED.into()),
                show_deleted: true,
                ..EventQuery::default()
            };
            Some(g.client.list_events(&p.calendar, &q).await?)
        } else {
            None
        };

        let accounts: Vec<String> = if p.accounts.is_empty() {
            self.notion
                .accounts()
                .iter()
                .map(|a| a.id.clone())
                .collect()
        } else {
            p.accounts.clone()
        };
        let plan = Planner {
            account: account.clone(),
            calendar: p.calendar.clone(),
            kinds: p.kinds.clone(),
            accounts,
            containers,
            zones,
            default_tz: self.timezone,
            from,
            to,
            registry: self.registry(),
            owned,
            allow_deletes,
            now,
        };
        let (cache, outbox) = (self.cache.clone(), self.outbox.clone());
        let report = db::blocking(move || plan.run(&cache, &outbox, &target)).await?;
        if let Some(e) = &report.refused {
            tracing::error!("{e}");
        }
        Ok(report)
    }

    /// Projection status for `calendar.status`.
    pub fn projection_status(&self) -> anyhow::Result<Option<atrium_core::api::ProjectionInfo>> {
        let Some((g, p)) = self.projection() else {
            return Ok(None);
        };
        let rows = self.cache.projection_rows()?;
        let meta = self.cache.projection_meta()?;
        let count = |s: ProjectionState| rows.iter().filter(|r| r.state == s).count();
        let today = Utc::now().with_timezone(&self.timezone).date_naive();
        Ok(Some(atrium_core::api::ProjectionInfo {
            target: database_ref(&google_container(&g.config.id, &p.calendar)),
            kinds: p.kinds.clone(),
            accounts: p.accounts.clone(),
            from: today - TimeDelta::days(i64::from(p.past_days)),
            to: today + TimeDelta::days(i64::from(p.future_days)),
            sent: count(ProjectionState::Sent),
            queued: count(ProjectionState::Queued) + count(ProjectionState::Deleting),
            failed: count(ProjectionState::Failed),
            last_error: meta.last_error.or_else(|| {
                rows.iter()
                    .filter(|r| r.state == ProjectionState::Failed)
                    .find_map(|r| r.error.clone())
            }),
            checked_at: meta.checked_at,
        }))
    }

    /// The projection's account and the Notion accounts it reads (for
    /// deciding who may see its status).
    pub fn projection_accounts(&self) -> Option<Vec<String>> {
        let (g, p) = self.projection()?;
        let mut out = if p.accounts.is_empty() {
            self.notion
                .accounts()
                .iter()
                .map(|a| a.id.clone())
                .collect()
        } else {
            p.accounts.clone()
        };
        out.push(g.config.id.clone());
        Some(out)
    }

    /// Runs until aborted: Notion calendars every [`SYNC_INTERVAL`] (or
    /// sooner after a write), Google every [`GOOGLE_INTERVAL`], then the
    /// projection (checked every [`CHECK_INTERVAL`]) and the queues.
    pub async fn run(self: Arc<Self>) {
        let mut last_google: Option<DateTime<Utc>> = None;
        let mut last_check: Option<DateTime<Utc>> = None;
        let mut woken = false;
        loop {
            let now = Utc::now();
            if !woken {
                let r = self.sync_notion(now).await;
                r.log("notion calendar");
                self.announce(&r);
                if last_google.is_none_or(|t| now - t >= GOOGLE_INTERVAL) {
                    let r = self.sync_google(now).await;
                    r.log("google calendar");
                    self.announce(&r);
                    last_google = Some(now);
                }
            }
            let check = last_check.is_none_or(|t| now - t >= CHECK_INTERVAL);
            match self.project(check, false).await {
                Ok(r) => {
                    if check {
                        last_check = Some(now);
                    }
                    if r.queued() > 0 {
                        tracing::info!(
                            upserts = r.upserts,
                            deletes = r.deletes,
                            "projection queued"
                        );
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %format!("{e:#}"), "projection failed");
                    let (cache, msg) = (self.cache.clone(), format!("{e:#}"));
                    let _ =
                        db::blocking(move || cache.set_projection_status(None, Some(&msg))).await;
                }
            }
            self.flush_all().await;
            woken = tokio::select! {
                () = tokio::time::sleep(SYNC_INTERVAL) => false,
                () = self.wake.notified() => true,
            };
        }
    }
}

/// What a sync pass did.
#[derive(Debug, Default)]
pub struct PassReport {
    /// Calendars whose cached entries changed (or were dropped).
    pub changed: Vec<ContainerRef>,
    pub errors: Vec<(Option<ContainerRef>, String)>,
}

impl PassReport {
    fn log(&self, what: &str) {
        for c in &self.changed {
            tracing::info!(account = %c.account, calendar = %c.container_id, "{what} synced");
        }
        for (c, e) in &self.errors {
            match c {
                Some(c) => {
                    tracing::warn!(account = %c.account, calendar = %c.container_id, error = %e, "{what} sync failed")
                }
                None => tracing::warn!(error = %e, "{what} sync failed"),
            }
        }
    }

    pub fn print(&self, what: &str) {
        for c in &self.changed {
            println!("changed  {what} {}:{}", c.account, c.container_id);
        }
        for (c, e) in &self.errors {
            let name = c
                .as_ref()
                .map(|c| format!("{}:{}", c.account, c.container_id))
                .unwrap_or_default();
            println!("error    {what} {name}  {e}");
        }
    }
}

/// What one projection pass queued.
#[derive(Debug, Default)]
pub struct ProjectionReport {
    /// Entries that should be in the projection calendar.
    pub desired: usize,
    pub upserts: usize,
    pub deletes: usize,
    /// Rows forgotten: the entry moved into the past and stays in Google.
    pub forgotten: usize,
    /// Why deletes were held back, if they were.
    pub refused: Option<String>,
}

impl ProjectionReport {
    pub fn queued(&self) -> usize {
        self.upserts + self.deletes
    }
}

/// One projection pass, run against the database.
struct Planner {
    account: String,
    calendar: String,
    kinds: Vec<EventKind>,
    accounts: Vec<String>,
    containers: Vec<ContainerRef>,
    zones: HashMap<ContainerRef, Tz>,
    default_tz: Tz,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    registry: Registry,
    /// The events Atrium owns in the calendar, when checking.
    owned: Option<Vec<Value>>,
    allow_deletes: bool,
    now: DateTime<Utc>,
}

impl Planner {
    /// Description lines: the project and the attendees' names.
    fn details(&self, e: &Event) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(p) = &e.project {
            let name = self
                .registry
                .project(p)
                .map_or(p.as_str(), |p| p.name.as_str());
            out.push(format!("Project: {name}"));
        }
        if !e.attendees.is_empty() {
            let names: Vec<&str> = e
                .attendees
                .iter()
                .map(|a| {
                    self.registry
                        .person(a)
                        .map_or(a.as_str(), |p| p.name.as_str())
                })
                .collect();
            out.push(format!("With: {}", names.join(", ")));
        }
        out
    }

    fn run(self, cache: &Cache, outbox: &Outbox, target: &str) -> anyhow::Result<ProjectionReport> {
        if cache.set_projection_target(target)? {
            tracing::warn!(
                target,
                "projection target changed; starting over (the old calendar is left as it is)"
            );
        }
        let (events, _) = cache.query(&MeetingFilter {
            accounts: self.accounts.clone(),
            ends_after: Some(self.from),
            starts_before: Some(self.to),
            containers: self.containers.clone(),
            ..MeetingFilter::default()
        })?;
        let desired: BTreeMap<String, convert::Projected> = events
            .iter()
            .filter(|e| self.kinds.contains(&e.kind.unwrap_or(EventKind::Meeting)))
            .map(|e| {
                let source = meeting_ref(&e.source);
                let tz = self
                    .zones
                    .get(&e.source.container)
                    .copied()
                    .unwrap_or(self.default_tz);
                let p = convert::project(e, &source, tz, &self.details(e));
                (source, p)
            })
            .collect();
        let rows: BTreeMap<String, ProjectionRow> = cache
            .projection_rows()?
            .into_iter()
            .map(|r| (r.source.clone(), r))
            .collect();
        let owned: Option<HashMap<String, &Value>> = self.owned.as_ref().map(|items| {
            items
                .iter()
                .filter_map(|v| Some((v.get("id")?.as_str()?.to_owned(), v)))
                .collect()
        });
        let nonce = self.now.timestamp_millis();
        let mut report = ProjectionReport {
            desired: desired.len(),
            ..ProjectionReport::default()
        };

        // Upserts: new, changed, failed (when checking), drifted.
        let mut upserts: Vec<(ProjectionRow, CalendarWrite)> = Vec::new();
        for (source, p) in &desired {
            let row = rows.get(source);
            let due = match row {
                None => true,
                Some(r) if r.hash != p.hash => true,
                Some(r) => match (r.state, &owned) {
                    (ProjectionState::Failed, Some(_)) => true,
                    (ProjectionState::Sent, Some(owned)) => owned
                        .get(&p.id)
                        .is_none_or(|g| convert::drifted(g, &p.body)),
                    _ => false,
                },
            };
            if due {
                upserts.push((
                    ProjectionRow {
                        source: source.clone(),
                        google_id: p.id.clone(),
                        hash: p.hash.clone(),
                        state: ProjectionState::Queued,
                        outbox_id: None,
                        error: None,
                    },
                    CalendarWrite::Project {
                        calendar: self.calendar.clone(),
                        id: p.id.clone(),
                        source: source.clone(),
                        body: p.body.clone(),
                    },
                ));
            }
        }

        // Deletes: rows whose entry no longer qualifies (unless it moved into
        // the past), and owned events nobody accounts for.
        let mut deletes: Vec<(Option<ProjectionRow>, CalendarWrite)> = Vec::new();
        let mut forget: Vec<String> = Vec::new();
        for (source, r) in &rows {
            if desired.contains_key(source) || r.state == ProjectionState::Deleting {
                continue;
            }
            let past = atrium_core::api::parse_meeting_ref(source)
                .and_then(|s| cache.get(&s).ok().flatten())
                .is_some_and(|e| e.end <= self.from);
            if past {
                forget.push(source.clone());
                continue;
            }
            deletes.push((
                Some(ProjectionRow {
                    state: ProjectionState::Deleting,
                    outbox_id: None,
                    ..r.clone()
                }),
                CalendarWrite::Unproject {
                    calendar: self.calendar.clone(),
                    id: r.google_id.clone(),
                    source: source.clone(),
                },
            ));
        }
        if let Some(owned) = &owned {
            let known: HashSet<&str> = desired
                .values()
                .map(|p| p.id.as_str())
                .chain(rows.values().map(|r| r.google_id.as_str()))
                .collect();
            for (id, g) in owned {
                let cancelled = g.get("status").and_then(Value::as_str) == Some("cancelled");
                if !cancelled && !known.contains(id.as_str()) {
                    let source = convert::owned_source(g).map(|(s, _)| s).unwrap_or_default();
                    deletes.push((
                        None,
                        CalendarWrite::Unproject {
                            calendar: self.calendar.clone(),
                            id: id.clone(),
                            source,
                        },
                    ));
                }
            }
        }
        let projected = rows
            .values()
            .filter(|r| r.state != ProjectionState::Deleting)
            .count()
            .max(1);
        if !self.allow_deletes && deletes.len() > MASS_DELETE_MIN && deletes.len() * 2 > projected {
            report.refused = Some(format!(
                "projection: refused to delete {} of {projected} projected events in one pass; check the calendar mappings and the projection config, then run `atrium-hub calendar project --allow-deletes`",
                deletes.len()
            ));
            deletes.clear();
        }

        for source in &forget {
            cache.forget_projection(source)?;
            report.forgotten += 1;
        }
        let queue = google_queue(&self.account);
        let enqueue = |row: Option<ProjectionRow>, w: CalendarWrite| -> anyhow::Result<()> {
            let id = match &w {
                CalendarWrite::Project { id, .. } | CalendarWrite::Unproject { id, .. } => {
                    id.clone()
                }
                _ => unreachable!("projection writes only"),
            };
            let key = format!("projection:{}:{id}:{}:{nonce}", self.account, w.action());
            let mut payload = serde_json::to_value(&w)?;
            payload["actor"] = "projection".into();
            outbox.enqueue_with(
                &NewEntry {
                    idempotency_key: &key,
                    connector: &queue,
                    action: w.action(),
                    payload: &payload,
                },
                |conn, outbox_id| {
                    if let Some(mut r) = row {
                        r.outbox_id = Some(outbox_id);
                        meetings::put_projection_row(conn, &r)?;
                    }
                    Ok(true)
                },
            )?;
            Ok(())
        };
        report.upserts = upserts.len();
        for (row, w) in upserts {
            enqueue(Some(row), w)?;
        }
        report.deletes = deletes.len();
        for (row, w) in deletes {
            enqueue(row, w)?;
        }
        let checked = self.owned.is_some().then_some(self.now);
        cache.set_projection_status(checked, report.refused.as_deref())?;
        Ok(report)
    }
}

// ---- CLI ----

#[derive(Subcommand)]
pub enum CalendarCommand {
    /// Sync every Notion calendar and shown Google calendar once.
    Sync,
    /// Calendars, their sync state, and the projection.
    Status,
    /// Cached entries for the next days.
    List {
        #[arg(long, default_value_t = 7)]
        days: i64,
    },
    /// Plan the projection to Google, send it, and report.
    Project {
        /// Also compare the projection calendar itself (drift, orphans).
        #[arg(long)]
        check: bool,
        /// Allow deleting more than half of the projected events.
        #[arg(long)]
        allow_deletes: bool,
    },
    /// Send queued calendar writes that are due (e.g. retries).
    Flush,
}

fn print_reports(reports: &[SendReport]) {
    for r in reports {
        match &r.sent {
            Sent::Done(e) => println!(
                "sent outbox #{}: {}{}",
                r.outbox_id,
                r.action,
                e.as_ref()
                    .map(|e| format!(" {:?}", e.title))
                    .unwrap_or_default()
            ),
            Sent::WillRetry(e) => eprintln!("outbox #{} failed (will retry): {e}", r.outbox_id),
            Sent::GaveUp(e) => eprintln!("outbox #{} failed (gave up): {e}", r.outbox_id),
        }
    }
}

pub async fn run(cmd: CalendarCommand, cals: Arc<Calendars>) -> anyhow::Result<()> {
    let now = Utc::now();
    match cmd {
        CalendarCommand::Sync => {
            let r = cals.sync_notion(now).await;
            r.print("notion");
            let g = cals.sync_google(now).await;
            g.print("google");
            if !r.errors.is_empty() || !g.errors.is_empty() {
                bail!("some calendars failed to sync");
            }
        }
        CalendarCommand::Status => {
            let states = cals.cache.states()?;
            for c in cals.containers() {
                let info = cals.info_fresh(&c).await;
                let s = states.iter().find(|s| s.container == c);
                println!(
                    "{:<8} {:<40} {:<24} {:>4} entries  {}{}",
                    c.connector,
                    format!("{}:{}", c.account, c.container_id),
                    info.as_ref().map_or("?", |i| i.name.as_str()),
                    s.map_or(0, |s| s.meetings),
                    if info.as_ref().is_some_and(|i| i.writable) {
                        "writable  "
                    } else {
                        "read-only  "
                    },
                    s.and_then(|s| s.last_error.clone())
                        .map(|e| format!("error: {e}"))
                        .or_else(|| s
                            .and_then(|s| s.last_success_at)
                            .map(|t| format!("synced {t}")))
                        .unwrap_or_else(|| "never synced".into()),
                );
            }
            match cals.projection_status()? {
                Some(p) => println!(
                    "projection → {}: {} sent, {} queued, {} failed (window {}..{}){}",
                    p.target,
                    p.sent,
                    p.queued,
                    p.failed,
                    p.from,
                    p.to,
                    p.last_error
                        .map(|e| format!("\n  last error: {e}"))
                        .unwrap_or_default()
                ),
                None => println!("projection: not configured"),
            }
        }
        CalendarCommand::List { days } => {
            let (events, _) = cals.cache.query(&MeetingFilter {
                accounts: cals.accounts(),
                ends_after: Some(now),
                starts_before: Some(now + TimeDelta::days(days)),
                ..MeetingFilter::default()
            })?;
            for e in &events {
                let when = if e.all_day {
                    let (a, b) = e.days(&cals.timezone);
                    if a == b {
                        a.to_string()
                    } else {
                        format!("{a} – {b}")
                    }
                } else {
                    let s = e.start.with_timezone(&cals.timezone);
                    let t = e.end.with_timezone(&cals.timezone);
                    format!(
                        "{} {}–{}",
                        s.date_naive(),
                        s.format("%H:%M"),
                        t.format("%H:%M")
                    )
                };
                println!("{when:<28} {:<40} [{}]", e.title, meeting_ref(&e.source));
            }
            println!("{} entries", events.len());
        }
        CalendarCommand::Project {
            check,
            allow_deletes,
        } => {
            let r = cals.project(check, allow_deletes).await?;
            println!(
                "projection: {} entries, queued {} upserts and {} deletes, forgot {}",
                r.desired, r.upserts, r.deletes, r.forgotten
            );
            if let Some(e) = &r.refused {
                eprintln!("{e}");
            }
            let reports = cals.flush_all().await;
            print_reports(&reports);
        }
        CalendarCommand::Flush => {
            let reports = cals.flush_all().await;
            print_reports(&reports);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
