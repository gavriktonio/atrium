//! Calendars (ADR 0016, ADR 0039): Notion calendar databases and shown
//! Google calendars synced into the meeting cache ([`crate::meetings`]),
//! writes to either through the outbox, recurring series made into Notion
//! entries, and connections that send Notion entries to other calendars.
//!
//! - **Reads.** Notion calendars sync like task databases: incremental by
//!   `last_edited_time` every [`SYNC_INTERVAL`], a full pass every
//!   [`FULL_RESYNC`] or when the people/project directory changed. Shown
//!   Google calendars are read whole (a window around today, recurring
//!   events expanded) every [`GOOGLE_INTERVAL`].
//! - **Writes** ([`writes`]) go through the outbox under
//!   `notion-calendar:<account>` (Notion entries, series and the rows'
//!   texts; `notion:<account>` is the task queue) and `google:<account>`
//!   (Google entries and connections), with the audit log, like every
//!   external write.
//! - **Series** ([`series`]): rows of Recurring events databases in Notion
//!   become occurrence pages in their calendar, some weeks ahead.
//! - **Connections** ([`connections`]): the config's projection and the
//!   rows of Calendar connections databases send Notion entries to Google
//!   calendars (one-way or two-way) or as subscribe links ([`feeds`]).

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Context, bail};
use atrium_core::api::{HubEvent, SeriesInfo, database_ref, meeting_ref};
use atrium_core::config::{CalendarsConfig, Config, GoogleAccount as GoogleConfig, Projection};
use atrium_core::connector::EventChanges;
use atrium_core::model::{ContainerRef, Event, PersonId};
use atrium_google::client::EventQuery;
use atrium_google::convert;
use atrium_google::{CalendarClient, ServiceAccountKey};
use atrium_store::outbox::Outbox;
use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::Tz;
use clap::Subcommand;

use crate::db;
use crate::events::Bus;
use crate::meetings::{self, Cache, MeetingFilter};
use crate::registry::Registry;

pub mod connections;
pub mod feeds;
pub mod series;
mod writes;

pub use connections::Connection;
pub use writes::{CalendarWrite, SendReport, Sent};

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

/// Outbox connector of Notion calendar writes for `account`.
pub fn notion_queue(account: &str) -> String {
    format!("notion-calendar:{account}")
}

/// Outbox connector of Google writes for `account`.
pub fn google_queue(account: &str) -> String {
    format!("google:{account}")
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
    /// Series, connections and feeds (ADR 0039).
    calendars: Option<CalendarsConfig>,
    /// The connections, as last read (the config's projection until then).
    connections: RwLock<Vec<Connection>>,
    /// Whether the last read of the connections databases worked (None
    /// before the first).
    connections_read: RwLock<Option<bool>>,
    /// Each connection row's last queued `Atrium` text and its write, by
    /// row id.
    row_status_writes: std::sync::Mutex<HashMap<String, (String, i64)>>,
    /// The series, as last planned.
    series_infos: RwLock<Vec<SeriesInfo>>,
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
        Ok(
            Self::with_google(notion, google, cache, outbox, registry, timezone)
                .with_config(config.calendars.clone()),
        )
    }

    /// Series and connections controlled from Notion (ADR 0039).
    pub fn with_config(mut self, calendars: Option<CalendarsConfig>) -> Self {
        self.calendars = calendars;
        self
    }

    fn with_projection(self) -> Self {
        *self.connections.write().expect("connections lock") =
            self.config_connection().into_iter().collect();
        self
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
            calendars: None,
            connections: RwLock::new(Vec::new()),
            connections_read: RwLock::new(None),
            row_status_writes: std::sync::Mutex::new(HashMap::new()),
            series_infos: RwLock::new(Vec::new()),
            info: RwLock::new(HashMap::new()),
            flushing: tokio::sync::Mutex::new(()),
            planning: tokio::sync::Mutex::new(()),
            wake: tokio::sync::Notify::new(),
        }
        .with_projection()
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
            // Each page commits separately. Even if a later page fails, readers
            // need to hear about those changes: a retry may be a no-op.
            let mut changed = 0;
            let result = self
                .sync_notion_one(&c, &directory, now, &mut changed)
                .await;
            if changed > 0 {
                report.changed.push(c.clone());
            }
            if let Err(e) = result {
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
        report
    }

    async fn sync_notion_one(
        &self,
        c: &ContainerRef,
        directory: &str,
        now: DateTime<Utc>,
        changed: &mut usize,
    ) -> anyhow::Result<()> {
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
        let cache = &self.cache;
        let mut on_batch = |batch: EventChanges| {
            *changed += db::in_place(|| cache.apply(c, &batch, mark))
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
            *changed += db::blocking(move || cache.finish_full(&cc, mark, &dir, now)).await?;
        } else {
            db::blocking(move || cache.finish_incremental(&cc, now)).await?;
        }
        Ok(())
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
        // A write cached while the listing is in flight may be absent from
        // Google's snapshot. Only sweep rows that predate the request.
        let cache = self.cache.clone();
        let mark = db::blocking(move || cache.mark()).await?;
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

    /// One pass over the series and the connections' rows (ADR 0039).
    pub async fn control_pass(&self, now: DateTime<Utc>) {
        let r = self.plan_series(now).await;
        for e in &r.errors {
            tracing::warn!(error = %e, "series pass failed");
        }
        if let Some(e) = &r.refused {
            tracing::error!("{e}");
        }
        if r.queued() > 0 || r.removed > 0 {
            tracing::info!(
                creates = r.creates,
                updates = r.updates,
                drops = r.drops,
                removed = r.removed,
                "series planned"
            );
        }
        for e in self.refresh_connections().await {
            tracing::warn!(error = %e, "connections could not be read");
        }
    }

    /// Runs until aborted: Notion calendars every [`SYNC_INTERVAL`] (or
    /// sooner after a write), Google every [`GOOGLE_INTERVAL`], then the
    /// series, the connections (two-way calendars looked at every
    /// [`GOOGLE_INTERVAL`], all checked every [`CHECK_INTERVAL`]) and the
    /// queues.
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
                self.control_pass(now).await;
                if last_google.is_none_or(|t| now - t >= GOOGLE_INTERVAL) {
                    let r = self.sync_google(now).await;
                    r.log("google calendar");
                    self.announce(&r);
                    if let Ok(n) = self.inbound(now).await
                        && n > 0
                    {
                        tracing::info!(n, "two-way changes queued for Notion");
                    }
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
                            "connections queued"
                        );
                    }
                }
                Err(e) => tracing::warn!(error = %format!("{e:#}"), "connections failed"),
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

// ---- CLI ----

#[derive(Subcommand)]
pub enum CalendarCommand {
    /// Sync every Notion calendar and shown Google calendar once, then the
    /// series and the connections' rows.
    Sync,
    /// Calendars, their sync state, and the projection.
    Status,
    /// Cached entries for the next days.
    List {
        #[arg(long, default_value_t = 7)]
        days: i64,
    },
    /// Plan the connections (the projection and Notion's rows), send, and
    /// report.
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
            let s = cals.plan_series(now).await;
            println!(
                "series: {} read, queued {} creates, {} changes, {} drops; {} removed by someone",
                s.series, s.creates, s.updates, s.drops, s.removed
            );
            for e in s.errors.iter().chain(&s.refused) {
                eprintln!("{e}");
            }
            for e in cals.refresh_connections().await {
                eprintln!("{e}");
            }
            let reports = cals.flush_all().await;
            print_reports(&reports);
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
            if cals.calendars.is_some() {
                cals.control_pass(now).await;
            }
            for c in cals.connection_infos()? {
                println!(
                    "connection {:<28} {:<7} {}{}: {} sent, {} queued, {} failed, {} hidden by the owner{}",
                    c.name,
                    c.provider,
                    c.target.as_deref().unwrap_or("-"),
                    if c.two_way { " (two-way)" } else { "" },
                    c.sent,
                    c.queued,
                    c.failed,
                    c.excluded,
                    c.problem
                        .map(|p| format!("\n  problem: {p}"))
                        .unwrap_or_default()
                );
            }
            for s in cals.series_infos() {
                println!(
                    "series {:<32} {} upcoming, {} removed  {}{}",
                    s.title,
                    s.upcoming,
                    s.removed,
                    s.rule.as_deref().unwrap_or("-"),
                    s.problem
                        .map(|p| format!("\n  problem: {p}"))
                        .unwrap_or_default()
                );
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
            cals.refresh_connections().await;
            let r = cals.project(check, allow_deletes).await?;
            println!(
                "connections: {} entries, queued {} upserts and {} deletes, forgot {}",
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
