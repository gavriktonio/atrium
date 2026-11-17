//! Connections (ADR 0039): outgoing calendars that receive Notion entries.
//! One is the config's projection (`config`, ADR 0016); the others are rows
//! of Calendar connections databases in Notion.
//!
//! - **Google** connections are planned like the projection was: what the
//!   calendar should hold is compared with what was sent
//!   (`connection_items`, a hash per body), and only changes are queued.
//!   A check every [`super::CHECK_INTERVAL`] lists the events the
//!   connection owns there, re-sends missing or edited ones (one-way),
//!   deletes orphans and retries failures. A pass that would delete more
//!   than half of a connection's events (and more than
//!   [`super::MASS_DELETE_MIN`]) is refused.
//! - **Two-way** Google connections look for changes in their calendar
//!   every [`super::GOOGLE_INTERVAL`] ([`Calendars::inbound`]): edits to
//!   Atrium's events go to Notion, deletes exclude the entry from that
//!   calendar only, and new events become Notion entries in the
//!   connection's home calendar.
//! - **Links** are ICS feeds rendered on request ([`super::feeds`]); here
//!   they only get their token and their link on the row.
//! - Each row gets its `Atrium` text: what the connection does, or what is
//!   wrong.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Context;
use atrium_core::api::{ConnectionInfo, database_ref, meeting_ref};
use atrium_core::config::parse_notion_ref;
use atrium_core::model::{
    ContainerRef, Event, EventDraft, EventKind, EventPatch, EventTime, PersonId, ProjectId,
    SourceRef,
};
use atrium_google::client::EventQuery;
use atrium_google::convert;
use atrium_notion::connections::{self as rows, ConnectionRow, Provider};
use atrium_store::outbox::{NewEntry, Outbox, Status};
use base64::Engine;
use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};

use super::writes::{Adopt, CalendarWrite};
use super::{Calendars, MASS_DELETE_MIN, google_container, google_queue};
use crate::db;
use crate::meetings::{self, Cache, ItemRow, ItemState, MeetingFilter};
use crate::registry::Registry;

/// The id of the config's projection.
pub const CONFIG: &str = "config";
/// Overlap when looking for changes in a two-way calendar.
const INBOUND_OVERLAP: TimeDelta = TimeDelta::minutes(2);

/// Where a connection sends entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Google {
        account: String,
        calendar: String,
    },
    /// A subscribe link.
    Link,
}

/// One outgoing calendar.
#[derive(Debug, Clone)]
pub struct Connection {
    /// [`CONFIG`], or the row's page id.
    pub id: String,
    pub name: String,
    /// The row, for connections defined in Notion.
    pub row: Option<ConnectionRow>,
    /// Notion accounts whose entries it sends.
    pub accounts: Vec<String>,
    /// Calendars it sends (empty = every calendar of `accounts`).
    pub calendars: Vec<ContainerRef>,
    pub kinds: Vec<EventKind>,
    pub projects: Vec<ProjectId>,
    pub people: Vec<PersonId>,
    pub past_days: u32,
    pub future_days: u32,
    /// None while the row has a problem.
    pub target: Option<Target>,
    pub two_way: bool,
    /// Where new events made in a two-way calendar go.
    pub home: Option<ContainerRef>,
    /// What is wrong with the row or the setup.
    pub problem: Option<String>,
}

impl Connection {
    /// Whether `e` belongs in this connection's calendar.
    pub fn wants(&self, e: &Event) -> bool {
        let c = &e.source.container;
        c.connector == atrium_notion::client::CONNECTOR_ID
            && self.accounts.contains(&c.account)
            && (self.calendars.is_empty() || self.calendars.contains(c))
            && self.kinds.contains(&e.kind.unwrap_or(EventKind::Meeting))
            && (self.projects.is_empty()
                || e.project
                    .as_ref()
                    .is_some_and(|p| self.projects.contains(p)))
            && (self.people.is_empty() || e.attendees.iter().any(|a| self.people.contains(a)))
    }

    /// The Google account and calendar, for Google connections.
    pub fn google(&self) -> Option<(&str, &str)> {
        match &self.target {
            Some(Target::Google { account, calendar }) => Some((account, calendar)),
            _ => None,
        }
    }

    fn marker(&self) -> Option<&str> {
        (self.id != CONFIG).then_some(self.id.as_str())
    }

    fn window(&self, now: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
        (
            now - TimeDelta::days(i64::from(self.past_days)),
            now + TimeDelta::days(i64::from(self.future_days)),
        )
    }

    pub fn account(&self) -> String {
        self.accounts.first().cloned().unwrap_or_default()
    }
}

/// The fields a two-way connection compares: what Atrium sent, or what the
/// calendar holds now.
#[derive(Debug, Clone, PartialEq)]
struct Fields {
    title: String,
    time: EventTime,
    location: Option<String>,
}

impl Fields {
    fn of(e: &Event) -> Self {
        Self {
            title: e.title.clone(),
            time: EventTime {
                start: e.start,
                end: e.end,
                all_day: e.all_day,
            },
            location: e.location.clone(),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "title": self.title, "start": self.time.start, "end": self.time.end,
            "all_day": self.time.all_day, "location": self.location,
        })
    }

    fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            title: v.get("title")?.as_str()?.to_owned(),
            time: EventTime {
                start: serde_json::from_value(v.get("start")?.clone()).ok()?,
                end: serde_json::from_value(v.get("end")?.clone()).ok()?,
                all_day: v.get("all_day")?.as_bool()?,
            },
            location: v.get("location").and_then(Value::as_str).map(str::to_owned),
        })
    }
}

/// The change to make in Notion for an edit made in the calendar: each
/// field the calendar changed since Atrium sent it, unless Notion changed
/// it too and later.
fn inbound_patch(
    sent: &Fields,
    calendar: &Fields,
    calendar_updated: DateTime<Utc>,
    notion: &Fields,
    notion_updated: DateTime<Utc>,
) -> EventPatch {
    let take = |sent_eq_cal: bool, sent_eq_notion: bool| {
        !sent_eq_cal && (sent_eq_notion || calendar_updated > notion_updated)
    };
    let mut p = EventPatch::default();
    if take(sent.title == calendar.title, sent.title == notion.title)
        && calendar.title != notion.title
    {
        p.title = Some(calendar.title.clone());
    }
    if take(sent.time == calendar.time, sent.time == notion.time) && calendar.time != notion.time {
        p.time = Some(calendar.time);
    }
    if take(
        sent.location == calendar.location,
        sent.location == notion.location,
    ) && calendar.location != notion.location
    {
        p.location = Some(calendar.location.clone());
    }
    p
}

/// Records the entry made from an event in a two-way calendar: the
/// connection now sends the entry to that event.
pub(super) fn adopted(cache: &Cache, a: &Adopt, e: &Event) -> anyhow::Result<()> {
    cache.put_item(&ItemRow {
        connection: a.connection.clone(),
        source: meeting_ref(&e.source),
        target_id: a.target_id.clone(),
        // No hash matches: the next plan writes Atrium's copy over it.
        hash: String::new(),
        state: ItemState::Sent,
        sent: None,
        outbox_id: None,
        error: None,
    })
}

pub(super) fn new_token() -> anyhow::Result<String> {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

/// What one projection pass queued (every connection together).
#[derive(Debug, Default)]
pub struct ProjectionReport {
    /// Entries that should be in the connections' calendars.
    pub desired: usize,
    pub upserts: usize,
    pub deletes: usize,
    /// Items forgotten: the entry moved into the past and stays.
    pub forgotten: usize,
    /// Why deletes were held back, if they were.
    pub refused: Option<String>,
}

impl ProjectionReport {
    pub fn queued(&self) -> usize {
        self.upserts + self.deletes
    }

    fn add(&mut self, o: ProjectionReport) {
        self.desired += o.desired;
        self.upserts += o.upserts;
        self.deletes += o.deletes;
        self.forgotten += o.forgotten;
        if let Some(r) = o.refused {
            self.refused = Some(match self.refused.take() {
                Some(a) => format!("{a}\n{r}"),
                None => r,
            });
        }
    }
}

impl Calendars {
    // ---- Which connections there are ----

    /// The config's projection as a connection.
    pub(super) fn config_connection(&self) -> Option<Connection> {
        let (g, p) = self.projection()?;
        let accounts = if p.accounts.is_empty() {
            self.notion
                .accounts()
                .iter()
                .map(|a| a.id.clone())
                .collect()
        } else {
            p.accounts.clone()
        };
        Some(Connection {
            id: CONFIG.into(),
            name: "Projection (config)".into(),
            row: None,
            accounts,
            calendars: Vec::new(),
            kinds: p.kinds.clone(),
            projects: Vec::new(),
            people: Vec::new(),
            past_days: p.past_days,
            future_days: p.future_days,
            target: Some(Target::Google {
                account: g.config.id.clone(),
                calendar: p.calendar.clone(),
            }),
            two_way: false,
            home: None,
            problem: None,
        })
    }

    /// Reads every Calendar connections database. Keeps the connections
    /// of a database that cannot be read as they were, so a failed read
    /// never deletes anything.
    pub async fn refresh_connections(&self) -> Vec<String> {
        let errors = self.read_connections().await;
        *self.connections_read.write().expect("connections lock") = Some(errors.is_empty());
        errors
    }

    async fn read_connections(&self) -> Vec<String> {
        let mut errors = Vec::new();
        let old = self.connections();
        let mut out: Vec<Connection> = self.config_connection().into_iter().collect();
        let Some(cfg) = &self.calendars else {
            *self.connections.write().expect("connections lock") = out;
            return errors;
        };
        let dir = self.notion.connector().directory();
        let all_calendars = self.notion.connector().event_containers();
        for db in &cfg.connections {
            let Some((account, id)) = parse_notion_ref(&db.database) else {
                continue;
            };
            let container = self.notion.connector().container(account, id);
            let calendars: Vec<ContainerRef> = if db.calendars.is_empty() {
                all_calendars
                    .iter()
                    .filter(|c| c.account == account)
                    .cloned()
                    .collect()
            } else {
                db.calendars
                    .iter()
                    .filter_map(|c| parse_notion_ref(c))
                    .map(|(a, i)| self.notion.connector().container(a, i))
                    .collect()
            };
            let (schema, pages) = match self.notion.connector().control_pages(&container).await {
                Ok(x) => x,
                Err(e) => {
                    errors.push(format!("connections {}: {e:#}", db.database));
                    out.extend(
                        old.iter()
                            .filter(|c| {
                                c.row
                                    .as_ref()
                                    .is_some_and(|r| r.source.container == container)
                            })
                            .cloned(),
                    );
                    continue;
                }
            };
            let google = db.google.clone().or_else(|| {
                self.google
                    .iter()
                    .find(|g| g.config.writable)
                    .map(|g| g.config.id.clone())
            });
            for page in &pages {
                let row = rows::read(page, &container, &schema, &dir);
                let mut problem = row.problem.clone();
                let target = match row.provider {
                    Some(Provider::Google) => match (&google, &row.calendar) {
                        (Some(g), Some(c)) => Some(Target::Google {
                            account: g.clone(),
                            calendar: c.clone(),
                        }),
                        (None, _) => {
                            problem.get_or_insert_with(|| {
                                "Google calendars are not set up on the hub.".into()
                            });
                            None
                        }
                        _ => None,
                    },
                    Some(Provider::Link) if cfg.feeds.is_none() => {
                        problem.get_or_insert_with(|| {
                            "Subscribe links are not set up on the hub yet.".into()
                        });
                        None
                    }
                    Some(Provider::Link) => Some(Target::Link),
                    None => None,
                };
                if let Some(Target::Google { calendar, .. }) = &target
                    && (self
                        .google
                        .iter()
                        .any(|g| g.config.show.iter().any(|s| &s.calendar == calendar))
                        || self
                            .projection()
                            .is_some_and(|(_, p)| &p.calendar == calendar))
                {
                    problem = Some("This calendar is already used by the hub; make a new one for this connection.".into());
                }
                let target = if problem.is_some() { None } else { target };
                out.push(Connection {
                    id: row.source.external_id.clone(),
                    name: row.name.clone(),
                    accounts: vec![account.to_owned()],
                    calendars: calendars.clone(),
                    kinds: row.kinds.clone(),
                    projects: row.projects.clone(),
                    people: row.people.clone(),
                    past_days: 7,
                    future_days: 120,
                    two_way: row.two_way && target.is_some(),
                    home: calendars.first().cloned(),
                    target,
                    problem,
                    row: Some(row),
                });
            }
        }
        // Two rows sending to one calendar would delete each other's events.
        let mut seen: HashMap<String, String> = HashMap::new();
        for c in &mut out {
            if let Some((a, cal)) = c.google() {
                let key = format!("{a}:{cal}");
                if let Some(first) = seen.get(&key) {
                    c.problem = Some(format!(
                        "Another connection ({first}) already fills this calendar."
                    ));
                    c.target = None;
                    c.two_way = false;
                } else {
                    seen.insert(key, c.name.clone());
                }
            }
        }
        *self.connections.write().expect("connections lock") = out;
        errors
    }

    pub fn connections(&self) -> Vec<Connection> {
        self.connections.read().expect("connections lock").clone()
    }

    pub(super) fn connection(&self, id: &str) -> Option<Connection> {
        self.connections().into_iter().find(|c| c.id == id)
    }

    // ---- Planning ----

    /// Plans every connection and queues what changed. With `check`, also
    /// compares the Google calendars themselves (drift, orphans,
    /// failures). `allow_deletes` lifts the mass-delete guard.
    pub async fn project(
        &self,
        check: bool,
        allow_deletes: bool,
    ) -> anyhow::Result<ProjectionReport> {
        let _one = self.planning.lock().await;
        let now = Utc::now();
        let zones = self.zones().await;
        let mut report = ProjectionReport::default();
        let mut errors = Vec::new();
        let connections = self.connections();
        for c in &connections {
            let Some((account, calendar)) = c.google() else {
                continue;
            };
            let Some(g) = self.google(account) else {
                continue;
            };
            let target = database_ref(&google_container(account, calendar));
            let (from, to) = c.window(now);
            let owned = if check {
                let q = EventQuery {
                    time_min: Some(from),
                    private_property: Some(match c.marker() {
                        Some(m) => format!("{}={m}", convert::CONNECTION),
                        None => convert::OWNED.into(),
                    }),
                    show_deleted: true,
                    ..EventQuery::default()
                };
                match g.client.list_events(calendar, &q).await {
                    Ok(items) => Some(
                        items
                            .into_iter()
                            // The config's projection owns only its own events.
                            .filter(|v| {
                                c.marker().is_some()
                                    || v.pointer(&format!(
                                        "/extendedProperties/private/{}",
                                        convert::CONNECTION
                                    ))
                                    .is_none()
                            })
                            .collect(),
                    ),
                    Err(e) => {
                        let msg = format!("{e:#}");
                        let (cache, id) = (self.cache.clone(), c.id.clone());
                        let m = msg.clone();
                        let _ =
                            db::blocking(move || cache.set_connection_status(&id, None, Some(&m)))
                                .await;
                        errors.push(format!("connection {}: {msg}", c.name));
                        continue;
                    }
                }
            } else {
                None
            };
            let plan = Planner {
                connection: c.clone(),
                account: account.to_owned(),
                calendar: calendar.to_owned(),
                zones: zones.clone(),
                default_tz: self.timezone,
                from,
                to,
                registry: self.registry(),
                owned,
                allow_deletes,
                now,
            };
            let (cache, outbox) = (self.cache.clone(), self.outbox.clone());
            match db::blocking(move || plan.run(&cache, &outbox, &target)).await {
                Ok(r) => {
                    if let Some(e) = &r.refused {
                        tracing::error!("{e}");
                    }
                    report.add(r);
                }
                Err(e) => errors.push(format!("connection {}: {e:#}", c.name)),
            }
        }
        // Only when every connections database was read: a row missing
        // from one that failed is not a row that is gone.
        let read = *self.connections_read.read().expect("connections lock");
        if read == Some(true)
            || self
                .calendars
                .as_ref()
                .is_none_or(|c| c.connections.is_empty())
        {
            report.add(
                self.forget_gone_connections(&connections, allow_deletes)
                    .await?,
            );
        }
        self.feeds_upkeep(&connections).await;
        self.row_statuses(&connections).await;
        if !errors.is_empty() && report.queued() == 0 {
            anyhow::bail!(errors.join("; "));
        }
        for e in errors {
            tracing::warn!("{e}");
        }
        Ok(report)
    }

    /// Each Notion calendar's time zone, for timed entries.
    async fn zones(&self) -> HashMap<ContainerRef, Tz> {
        let mut zones = HashMap::new();
        for c in self.notion.connector().event_containers() {
            let known = self.info.read().expect("info lock").get(&c).map(|i| i.tz);
            let tz = match known {
                Some(tz) => tz,
                None => self
                    .refresh_notion_info(&c)
                    .await
                    .map_or(self.timezone, |i| i.tz),
            };
            zones.insert(c, tz);
        }
        zones
    }

    /// Deletes the events of connections whose row is gone (trashed, or no
    /// longer in a configured database), then forgets them. Holds back
    /// when most connections vanish at once.
    async fn forget_gone_connections(
        &self,
        live: &[Connection],
        allow_deletes: bool,
    ) -> anyhow::Result<ProjectionReport> {
        let mut report = ProjectionReport::default();
        let cache = self.cache.clone();
        let known = db::blocking(move || cache.connection_ids()).await?;
        let live_ids: HashSet<&str> = live.iter().map(|c| c.id.as_str()).collect();
        let gone: Vec<String> = known
            .into_iter()
            .filter(|id| !live_ids.contains(id.as_str()))
            // Kept while the config's projection is set up again.
            .filter(|id| id != CONFIG || self.projection().is_none())
            .collect();
        if gone.is_empty() {
            return Ok(report);
        }
        let rows_known = live.iter().filter(|c| c.row.is_some()).count() + gone.len();
        if !allow_deletes && gone.len() > 2 && gone.len() * 2 > rows_known {
            report.refused = Some(format!(
                "connections: refused to remove {} of {rows_known} connections in one pass; check the Calendar connections databases, then run `atrium-hub calendar project --allow-deletes`",
                gone.len()
            ));
            return Ok(report);
        }
        for id in gone {
            let (cache, cid) = (self.cache.clone(), id.clone());
            let (meta, items) = db::blocking(move || -> anyhow::Result<_> {
                Ok((cache.connection_meta(&cid)?, cache.items(Some(&cid))?))
            })
            .await?;
            let target = meta
                .target
                .as_deref()
                .and_then(atrium_core::api::parse_database_ref);
            let pending: Vec<&ItemRow> = items
                .iter()
                .filter(|r| r.state != ItemState::Deleting)
                .collect();
            match target {
                Some(t) if t.connector == atrium_google::CONNECTOR_ID && !pending.is_empty() => {
                    for r in pending {
                        let w = CalendarWrite::Unproject {
                            calendar: t.container_id.clone(),
                            id: r.target_id.clone(),
                            source: r.source.clone(),
                            connection: Some(id.clone()),
                            account: Some(t.account.clone()),
                        };
                        let row = ItemRow {
                            state: ItemState::Deleting,
                            outbox_id: None,
                            ..r.clone()
                        };
                        let key = format!("connection:{id}:gone:{}", r.target_id);
                        enqueue(&self.outbox, &google_queue(&t.account), &key, w, Some(row))?;
                        report.deletes += 1;
                    }
                }
                Some(t)
                    if t.connector == atrium_google::CONNECTOR_ID
                        && items.iter().any(|r| r.state == ItemState::Deleting) => {}
                _ => {
                    let (cache, cid) = (self.cache.clone(), id.clone());
                    db::blocking(move || cache.drop_connection(&cid)).await?;
                    tracing::info!(connection = %id, "connection removed");
                }
            }
        }
        Ok(report)
    }

    /// Gives every link connection a subscribe link on its row. A link
    /// someone cleared or changed on the row is replaced by a new one (the
    /// old one stops working).
    async fn feeds_upkeep(&self, connections: &[Connection]) {
        let Some(feeds) = self.calendars.as_ref().and_then(|c| c.feeds.as_ref()) else {
            return;
        };
        for c in connections {
            let (Some(Target::Link), Some(row)) = (&c.target, &c.row) else {
                continue;
            };
            let Some(property) = &row.link_property else {
                continue;
            };
            let (cache, id) = (self.cache.clone(), c.id.clone());
            let state = db::blocking(move || -> anyhow::Result<_> {
                Ok((cache.has_feed(&id)?, cache.connection_meta(&id)?))
            })
            .await;
            let Ok((has_feed, meta)) = state else {
                continue;
            };
            let shown = row.link.as_deref().map(meetings::secret_hash);
            if has_feed && meta.link_hash.is_some() {
                if shown == meta.link_hash {
                    if !meta.link_seen {
                        let (cache, id) = (self.cache.clone(), c.id.clone());
                        let _ = db::blocking(move || cache.set_link_seen(&id)).await;
                    }
                    continue;
                }
                if !meta.link_seen {
                    continue; // written, not read back yet
                }
            }
            let write = CalendarWrite::FeedLink {
                row: row.source.clone(),
                connection: c.id.clone(),
                link: property.clone(),
                base_url: feeds.public_url.clone(),
                status: row
                    .status
                    .as_ref()
                    .map(|(p, _)| (p.clone(), link_status(c, &self.registry()))),
            };
            // Stable while this link is pending, new for the next one.
            let key = format!(
                "row-link:{}:{}:{}",
                row.source.external_id,
                meta.link_hash.as_deref().unwrap_or("first"),
                shown.as_deref().unwrap_or("none")
            );
            if let Err(e) = self.queue(&write, &key, "connections") {
                tracing::warn!(error = %e, "cannot queue a subscribe link");
            }
        }
    }

    /// Writes each row's `Atrium` text when it changed.
    async fn row_statuses(&self, connections: &[Connection]) {
        let email = |account: &str| {
            self.google(account)
                .map(|g| g.client.client_email().to_owned())
        };
        let reg = self.registry();
        for c in connections {
            let Some(row) = &c.row else { continue };
            let Some((property, current)) = &row.status else {
                continue;
            };
            let (cache, id) = (self.cache.clone(), c.id.clone());
            let Ok((meta, items)) = db::blocking(move || -> anyhow::Result<_> {
                Ok((cache.connection_meta(&id)?, cache.items(Some(&id))?))
            })
            .await
            else {
                continue;
            };
            let failed = items.iter().find(|r| r.state == ItemState::Failed);
            let text = match (&c.problem, &c.target) {
                (Some(p), _) => format!("⚠ {p}"),
                (None, Some(Target::Link)) if row.link_property.is_none() => {
                    "⚠ Add a URL property named Link: Atrium puts the subscribe link there.".into()
                }
                (None, Some(Target::Link)) => link_status(c, &reg),
                (None, Some(Target::Google { account, calendar })) => {
                    let share = || {
                        format!(
                            "⚠ Atrium cannot write to {calendar}. Share it with {} and give it \"Make changes to events\".",
                            email(account).unwrap_or_else(|| "Atrium's service account".into())
                        )
                    };
                    let error = failed.map(|r| r.error.as_deref().unwrap_or("the write failed"));
                    match (meta.last_error, failed, error) {
                        (Some(e), ..) if no_access(&e) => share(),
                        (Some(e), ..) => format!("⚠ {}", clip(&e)),
                        (None, _, Some(e)) if no_access(e) => share(),
                        // One event: which, and Google's reason.
                        (None, Some(r), Some(e)) => {
                            match r.sent.as_ref().and_then(Fields::from_json) {
                                Some(f) => format!(
                                    "⚠ Could not update \"{}\" in this calendar: {}",
                                    f.title,
                                    clip(google_reason(e))
                                ),
                                None => format!("⚠ {}", clip(e)),
                            }
                        }
                        _ => google_status(c, &reg, email(account).as_deref()),
                    }
                }
                (None, None) => continue,
            };
            if &text == current {
                continue;
            }
            let row_id = &row.source.external_id;
            // The rows may be older than the last status written: that one
            // counts unless it failed.
            let last = self
                .row_status_writes
                .lock()
                .expect("row status lock")
                .get(row_id)
                .filter(|(t, _)| *t == text)
                .map(|(_, id)| *id);
            if let Some(id) = last
                && self
                    .outbox
                    .get(id)
                    .ok()
                    .flatten()
                    .is_some_and(|e| e.status != Status::Failed)
            {
                continue;
            }
            let write = CalendarWrite::RowStatus {
                row: row.source.clone(),
                status: (property.clone(), text.clone()),
            };
            // A text the row had before (a problem that went away) is
            // written again, so the key is new each time.
            let digest = convert::projected_id(&text);
            let key = format!(
                "row-status:{row_id}:{digest}:{}",
                Utc::now().timestamp_millis()
            );
            match self.queue(&write, &key, "connections") {
                Ok(q) => {
                    self.row_status_writes
                        .lock()
                        .expect("row status lock")
                        .insert(row_id.clone(), (text, q.id()));
                }
                Err(e) => tracing::warn!(error = %e, "cannot queue a connection's status"),
            }
        }
    }

    // ---- Two-way ----

    /// Looks for changes in every two-way calendar since the last look:
    /// edits to Atrium's events go to Notion, deletes exclude the entry
    /// from that calendar, and new events become Notion entries. Returns
    /// how many writes were queued.
    pub async fn inbound(&self, now: DateTime<Utc>) -> anyhow::Result<usize> {
        let mut queued = 0;
        for c in self.connections().into_iter().filter(|c| c.two_way) {
            match self.inbound_one(&c, now).await {
                Ok(n) => queued += n,
                Err(e) => {
                    tracing::warn!(connection = %c.name, error = %format!("{e:#}"), "two-way check failed")
                }
            }
        }
        Ok(queued)
    }

    async fn inbound_one(&self, c: &Connection, now: DateTime<Utc>) -> anyhow::Result<usize> {
        let Some((account, calendar)) = c.google() else {
            return Ok(0);
        };
        let g = self.google(account).context("unknown google account")?;
        let (cache, id) = (self.cache.clone(), c.id.clone());
        let (meta, items) = db::blocking(move || -> anyhow::Result<_> {
            Ok((cache.connection_meta(&id)?, cache.items(Some(&id))?))
        })
        .await?;
        let target = database_ref(&google_container(account, calendar));
        if meta.target.as_deref() != Some(target.as_str()) {
            return Ok(0); // planned first
        }
        let (Some(since), Some(started)) = (meta.inbound_at, meta.started_at) else {
            // The first look only marks the start: events already in the
            // calendar are not taken into Notion.
            let (cache, id) = (self.cache.clone(), c.id.clone());
            db::blocking(move || cache.set_inbound_at(&id, now)).await?;
            return Ok(0);
        };
        let (from, _) = c.window(now);
        let q = EventQuery {
            time_min: Some(from),
            updated_min: Some(since - INBOUND_OVERLAP),
            show_deleted: true,
            ..EventQuery::default()
        };
        let changed = g.client.list_events(calendar, &q).await?;
        let by_target: HashMap<&str, &ItemRow> =
            items.iter().map(|r| (r.target_id.as_str(), r)).collect();
        let container = google_container(account, calendar);
        let mut queued = 0;
        for v in &changed {
            let Some(gid) = v.get("id").and_then(Value::as_str) else {
                continue;
            };
            let cancelled = v.get("status").and_then(Value::as_str) == Some("cancelled");
            let updated = v
                .get("updated")
                .and_then(Value::as_str)
                .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
                .map_or(now, |t| t.with_timezone(&Utc));
            if let Some(row) = by_target.get(gid) {
                if row.state != ItemState::Sent {
                    continue;
                }
                if cancelled {
                    let (cache, id, source) =
                        (self.cache.clone(), c.id.clone(), row.source.clone());
                    db::blocking(move || cache.exclude_item(&id, &source)).await?;
                    tracing::info!(connection = %c.name, entry = %row.source, "removed from one calendar by its owner");
                    continue;
                }
                let (Some(sent), Some(now_there)) = (
                    row.sent.as_ref().and_then(Fields::from_json),
                    convert::to_event(&container, v, &|_| None).map(|e| Fields::of(&e)),
                ) else {
                    continue;
                };
                if sent == now_there {
                    continue; // Atrium's own write
                }
                let Some(source) = atrium_core::api::parse_meeting_ref(&row.source) else {
                    continue;
                };
                let (cache, s) = (self.cache.clone(), source.clone());
                let Some(entry) = db::blocking(move || cache.get(&s)).await? else {
                    continue;
                };
                if !c.wants(&entry) {
                    // No longer this connection's (retagged, or its filters
                    // changed): the plan removes the copy; nothing goes back.
                    continue;
                }
                if !self.event_writable(&entry) {
                    // Not writable here: Atrium's copy goes back.
                    let (cache, mut r) = (self.cache.clone(), (*row).clone());
                    r.hash.clear();
                    db::blocking(move || cache.put_item(&r)).await?;
                    continue;
                }
                let patch = inbound_patch(
                    &sent,
                    &now_there,
                    updated,
                    &Fields::of(&entry),
                    entry.updated_at,
                );
                if patch.is_empty() {
                    continue;
                }
                let key = format!(
                    "connection:{}:edit:{gid}:{}",
                    c.id,
                    updated.timestamp_millis()
                );
                self.queue(
                    &CalendarWrite::Update {
                        event: source,
                        patch,
                    },
                    &key,
                    &format!("connection:{}", c.id),
                )?;
                queued += 1;
                continue;
            }
            // Someone made a new event in the calendar.
            let created = v
                .get("created")
                .and_then(Value::as_str)
                .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
                .map(|t| t.with_timezone(&Utc));
            let repeating = v.get("recurrence").is_some() || v.get("recurringEventId").is_some();
            let ours = v.pointer("/extendedProperties/private/atrium").is_some();
            if cancelled || repeating || ours || created.is_none_or(|t| t < started) {
                continue;
            }
            let Some(draft) = self.adoption_draft(c, &container, v) else {
                continue;
            };
            let key = format!("connection:{}:adopt:{gid}", c.id);
            self.queue(
                &CalendarWrite::Create {
                    draft,
                    adopt: Some(Adopt {
                        connection: c.id.clone(),
                        target_id: gid.to_owned(),
                    }),
                },
                &key,
                &format!("connection:{}", c.id),
            )?;
            queued += 1;
        }
        let (cache, id) = (self.cache.clone(), c.id.clone());
        db::blocking(move || cache.set_inbound_at(&id, now)).await?;
        Ok(queued)
    }

    /// The Notion entry for an event made in a two-way calendar: in the
    /// connection's home calendar, with what it needs to pass the
    /// connection's filters. None when the home calendar cannot hold that.
    fn adoption_draft(
        &self,
        c: &Connection,
        container: &ContainerRef,
        v: &Value,
    ) -> Option<EventDraft> {
        let home = c.home.clone()?;
        let info = self.info(&home).filter(|i| i.writable)?;
        let e = convert::to_event(container, v, &|_| None)?;
        let can = |f: &str| info.fields.contains(&f);
        let kind = c.kinds.first().copied().unwrap_or(EventKind::Meeting);
        let mut attendees: Vec<PersonId> =
            c.row.as_ref().map(|r| r.person.clone()).unwrap_or_default();
        if !c.people.is_empty() && !attendees.iter().any(|a| c.people.contains(a)) {
            attendees.push(c.people[0].clone());
        }
        let project = (c.projects.len() == 1).then(|| c.projects[0].clone());
        let draft = EventDraft {
            title: e.title.clone(),
            target: Some(home.clone()),
            start: e.start,
            end: e.end,
            all_day: e.all_day,
            timezone: None,
            kind: can("kind").then_some(kind),
            project: if can("project") { project } else { None },
            attendees: if can("attendees") {
                attendees
            } else {
                Vec::new()
            },
            location: if can("location") {
                e.location.clone()
            } else {
                None
            },
            body: None,
        };
        // It must come back to this calendar, or it would be deleted.
        let probe = Event {
            source: SourceRef {
                container: home,
                external_id: String::new(),
            },
            kind: draft.kind,
            project: draft
                .project
                .clone()
                .or_else(|| self.calendar_project(draft.target.as_ref()?)),
            attendees: draft.attendees.clone(),
            ..e
        };
        c.wants(&probe).then_some(draft)
    }

    // ---- Status ----

    /// The config's projection, for `calendar.status`.
    pub fn projection_status(&self) -> anyhow::Result<Option<atrium_core::api::ProjectionInfo>> {
        let Some((g, p)) = self.projection() else {
            return Ok(None);
        };
        let rows = self.cache.items(Some(CONFIG))?;
        let meta = self.cache.connection_meta(CONFIG)?;
        let count = |s: ItemState| rows.iter().filter(|r| r.state == s).count();
        let today = Utc::now().with_timezone(&self.timezone).date_naive();
        Ok(Some(atrium_core::api::ProjectionInfo {
            target: database_ref(&google_container(&g.config.id, &p.calendar)),
            kinds: p.kinds.clone(),
            accounts: p.accounts.clone(),
            from: today - TimeDelta::days(i64::from(p.past_days)),
            to: today + TimeDelta::days(i64::from(p.future_days)),
            sent: count(ItemState::Sent),
            queued: count(ItemState::Queued) + count(ItemState::Deleting),
            failed: count(ItemState::Failed),
            last_error: meta.last_error.or_else(|| {
                rows.iter()
                    .filter(|r| r.state == ItemState::Failed)
                    .find_map(|r| r.error.clone())
            }),
            checked_at: meta.checked_at,
        }))
    }

    /// The projection's account and the Notion accounts it reads (for
    /// deciding who may see its status).
    pub fn projection_accounts(&self) -> Option<Vec<String>> {
        let (g, _) = self.projection()?;
        let mut out = self.config_connection()?.accounts;
        out.push(g.config.id.clone());
        Some(out)
    }

    /// The Notion-defined connections, for `calendar.status`.
    pub fn connection_infos(&self) -> anyhow::Result<Vec<ConnectionInfo>> {
        let mut out = Vec::new();
        for c in self.connections().into_iter().filter(|c| c.row.is_some()) {
            let rows = self.cache.items(Some(&c.id))?;
            let meta = self.cache.connection_meta(&c.id)?;
            let count = |s: ItemState| rows.iter().filter(|r| r.state == s).count();
            let (provider, target) = match &c.target {
                Some(Target::Google { account, calendar }) => (
                    "google",
                    Some(database_ref(&google_container(account, calendar))),
                ),
                Some(Target::Link) => ("link", c.row.as_ref().and_then(|r| r.link.clone())),
                None => match c.row.as_ref().and_then(|r| r.provider) {
                    Some(Provider::Link) => ("link", None),
                    _ => ("google", None),
                },
            };
            out.push(ConnectionInfo {
                id: c
                    .row
                    .as_ref()
                    .map(|r| meeting_ref(&r.source))
                    .unwrap_or_default(),
                name: c.name.clone(),
                account: c.account(),
                provider: provider.into(),
                target,
                two_way: c.two_way,
                sent: count(ItemState::Sent),
                queued: count(ItemState::Queued) + count(ItemState::Deleting),
                failed: count(ItemState::Failed),
                excluded: count(ItemState::Excluded),
                problem: c.problem.clone().or(meta.last_error),
                checked_at: meta.checked_at,
            });
        }
        Ok(out)
    }
}

/// What the connection sends, in words.
fn scope(c: &Connection, reg: &Registry) -> String {
    let kinds: Vec<&str> = c
        .kinds
        .iter()
        .map(|k| match k {
            EventKind::Meeting => "meetings",
            EventKind::TimeOff => "time off",
            EventKind::Deadline => "deadlines",
            EventKind::Other => "other entries",
        })
        .collect();
    let mut s = kinds.join(", ");
    if !c.projects.is_empty() {
        let names: Vec<&str> = c
            .projects
            .iter()
            .map(|p| reg.project(p).map_or(p.as_str(), |p| p.name.as_str()))
            .collect();
        s.push_str(&format!(" of {}", names.join(", ")));
    }
    if !c.people.is_empty() {
        let names: Vec<&str> = c
            .people
            .iter()
            .map(|p| reg.person(p).map_or(p.as_str(), |p| p.name.as_str()))
            .collect();
        s.push_str(&format!(" with {}", names.join(", ")));
    }
    s
}

/// Whether Google's answer means the calendar is not shared with Atrium,
/// or not for making changes (not that one event was refused).
fn no_access(error: &str) -> bool {
    error.contains("404") || error.contains("Not Found") || error.contains("writer access")
}

/// Google's own message in a write's error ("google API 403: …").
fn google_reason(error: &str) -> &str {
    error
        .strip_prefix("google API ")
        .and_then(|e| e.split_once(": "))
        .map_or(error, |(_, m)| m)
}

fn clip(s: &str) -> String {
    s.chars().take(300).collect()
}

fn google_status(c: &Connection, reg: &Registry, email: Option<&str>) -> String {
    let way = if c.two_way {
        "Changes to the title, time or place there reach Notion; deleting an event there hides it from this calendar only; new events there become entries."
    } else {
        "Changes made there are undone; change entries in Notion."
    };
    format!(
        "✓ Sends {} to this Google calendar. {way}{}",
        scope(c, reg),
        email
            .map(|e| format!(" (Atrium writes as {e}.)"))
            .unwrap_or_default()
    )
}

fn link_status(c: &Connection, reg: &Registry) -> String {
    format!(
        "✓ Subscribe to Link in any calendar app (read-only): {}. Clear Link to get a new one.",
        scope(c, reg)
    )
}

/// Queues one connection write with its item row, in one transaction.
fn enqueue(
    outbox: &Outbox,
    queue: &str,
    key: &str,
    w: CalendarWrite,
    row: Option<ItemRow>,
) -> anyhow::Result<()> {
    let mut payload = serde_json::to_value(&w)?;
    payload["actor"] = "projection".into();
    outbox.enqueue_with(
        &NewEntry {
            idempotency_key: key,
            connector: queue,
            action: w.action(),
            payload: &payload,
        },
        |conn, outbox_id| {
            if let Some(mut r) = row {
                r.outbox_id = Some(outbox_id);
                meetings::put_item_row(conn, &r)?;
            }
            Ok(true)
        },
    )?;
    Ok(())
}

/// One connection's pass, run against the database.
struct Planner {
    connection: Connection,
    account: String,
    calendar: String,
    zones: HashMap<ContainerRef, Tz>,
    default_tz: Tz,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    registry: Registry,
    /// The events the connection owns in the calendar, when checking.
    owned: Option<Vec<Value>>,
    allow_deletes: bool,
    now: DateTime<Utc>,
}

/// Description lines: the project and the attendees' names.
pub(super) fn details(registry: &Registry, e: &Event) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(p) = &e.project {
        let name = registry.project(p).map_or(p.as_str(), |p| p.name.as_str());
        out.push(format!("Project: {name}"));
    }
    if !e.attendees.is_empty() {
        let names: Vec<&str> = e
            .attendees
            .iter()
            .map(|a| registry.person(a).map_or(a.as_str(), |p| p.name.as_str()))
            .collect();
        out.push(format!("With: {}", names.join(", ")));
    }
    out
}

impl Planner {
    fn run(self, cache: &Cache, outbox: &Outbox, target: &str) -> anyhow::Result<ProjectionReport> {
        let c = &self.connection;
        if cache.set_connection_target(&c.id, target)? {
            tracing::warn!(
                connection = %c.name,
                target,
                "connection target changed; starting over (the old calendar is left as it is)"
            );
        }
        let (events, _) = cache.query(&MeetingFilter {
            accounts: c.accounts.clone(),
            ends_after: Some(self.from),
            starts_before: Some(self.to),
            containers: if c.calendars.is_empty() {
                self.zones.keys().cloned().collect()
            } else {
                c.calendars.clone()
            },
            ..MeetingFilter::default()
        })?;
        let footer = if c.two_way {
            convert::TWO_WAY
        } else {
            convert::ONE_WAY
        };
        let desired: BTreeMap<String, (convert::Projected, &Event)> = events
            .iter()
            .filter(|e| c.wants(e))
            .map(|e| {
                let source = meeting_ref(&e.source);
                let tz = self
                    .zones
                    .get(&e.source.container)
                    .copied()
                    .unwrap_or(self.default_tz);
                let p = convert::project_for(
                    e,
                    &source,
                    tz,
                    &details(&self.registry, e),
                    c.marker(),
                    footer,
                );
                (source, (p, e))
            })
            .collect();
        let rows: BTreeMap<String, ItemRow> = cache
            .items(Some(&c.id))?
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
        let mut upserts: Vec<(ItemRow, CalendarWrite)> = Vec::new();
        let mut exclude: Vec<String> = Vec::new();
        for (source, (p, e)) in &desired {
            let row = rows.get(source);
            // An adopted event keeps its id.
            let id = row.map_or(p.id.clone(), |r| r.target_id.clone());
            let there = owned.as_ref().and_then(|o| o.get(&id));
            let due = match row {
                None => true,
                Some(r) if r.state == ItemState::Excluded => false,
                Some(r) if r.hash != p.hash => true,
                Some(r) => match (r.state, &owned) {
                    (ItemState::Failed, Some(_)) => true,
                    (ItemState::Sent, Some(_)) if c.two_way => {
                        // Edits there are taken in, not undone; a delete
                        // there excludes the entry from this calendar.
                        if there.is_some_and(|g| {
                            g.get("status").and_then(Value::as_str) == Some("cancelled")
                        }) {
                            exclude.push(source.clone());
                            false
                        } else {
                            there.is_none()
                        }
                    }
                    (ItemState::Sent, Some(_)) => {
                        there.is_none_or(|g| convert::drifted(g, &p.body))
                    }
                    _ => false,
                },
            };
            if due {
                upserts.push((
                    ItemRow {
                        connection: c.id.clone(),
                        source: source.clone(),
                        target_id: id.clone(),
                        hash: p.hash.clone(),
                        state: ItemState::Queued,
                        sent: Some(Fields::of(e).to_json()),
                        outbox_id: None,
                        error: None,
                    },
                    CalendarWrite::Project {
                        calendar: self.calendar.clone(),
                        id,
                        source: source.clone(),
                        body: p.body.clone(),
                        connection: c.marker().map(str::to_owned),
                        account: Some(self.account.clone()),
                    },
                ));
            }
        }

        // Deletes: items whose entry no longer qualifies (unless it moved
        // into the past), and owned events nobody accounts for.
        let mut deletes: Vec<(Option<ItemRow>, CalendarWrite)> = Vec::new();
        let mut forget: Vec<String> = Vec::new();
        for (source, r) in &rows {
            if desired.contains_key(source) || r.state == ItemState::Deleting {
                continue;
            }
            let entry = atrium_core::api::parse_meeting_ref(source)
                .and_then(|s| cache.get(&s).ok().flatten());
            let past = entry.as_ref().is_some_and(|e| e.end <= self.from);
            // Still wanted but further ahead than the window: left as it is
            // until it comes back into the window (an adopted event is
            // someone's own, and must not be deleted for being far ahead).
            let ahead = entry
                .as_ref()
                .is_some_and(|e| e.start >= self.to && c.wants(e));
            if past || (r.state == ItemState::Excluded && entry.is_none()) {
                forget.push(source.clone());
                continue;
            }
            if ahead || r.state == ItemState::Excluded {
                continue;
            }
            deletes.push((
                Some(ItemRow {
                    state: ItemState::Deleting,
                    outbox_id: None,
                    ..r.clone()
                }),
                CalendarWrite::Unproject {
                    calendar: self.calendar.clone(),
                    id: r.target_id.clone(),
                    source: source.clone(),
                    connection: c.marker().map(str::to_owned),
                    account: Some(self.account.clone()),
                },
            ));
        }
        if let Some(owned) = &owned {
            let known: HashSet<&str> = desired
                .values()
                .map(|(p, _)| p.id.as_str())
                .chain(rows.values().map(|r| r.target_id.as_str()))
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
                            connection: c.marker().map(str::to_owned),
                            account: Some(self.account.clone()),
                        },
                    ));
                }
            }
        }
        let projected = rows
            .values()
            .filter(|r| r.state != ItemState::Deleting && r.state != ItemState::Excluded)
            .count()
            .max(1);
        if !self.allow_deletes && deletes.len() > MASS_DELETE_MIN && deletes.len() * 2 > projected {
            report.refused = Some(format!(
                "{}: refused to delete {} of {projected} events in one pass; check the calendar mappings and the connection, then run `atrium-hub calendar project --allow-deletes`",
                if c.id == CONFIG {
                    "projection".to_owned()
                } else {
                    format!("connection {:?}", c.name)
                },
                deletes.len()
            ));
            deletes.clear();
        }

        for source in &forget {
            cache.forget_item(&c.id, source)?;
            report.forgotten += 1;
        }
        for source in &exclude {
            cache.exclude_item(&c.id, source)?;
        }
        let queue = google_queue(&self.account);
        let key = |w: &CalendarWrite| {
            let id = match w {
                CalendarWrite::Project { id, .. } | CalendarWrite::Unproject { id, .. } => {
                    id.clone()
                }
                _ => unreachable!("connection writes only"),
            };
            match c.marker() {
                None => format!("projection:{}:{id}:{}:{nonce}", self.account, w.action()),
                Some(m) => format!("connection:{m}:{id}:{}:{nonce}", w.action()),
            }
        };
        report.upserts = upserts.len();
        for (row, w) in upserts {
            enqueue(outbox, &queue, &key(&w), w, Some(row))?;
        }
        report.deletes = deletes.len();
        for (row, w) in deletes {
            enqueue(outbox, &queue, &key(&w), w, row)?;
        }
        let checked = self.owned.is_some().then_some(self.now);
        cache.set_connection_status(&c.id, checked, report.refused.as_deref())?;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn fields(title: &str, start: &str) -> Fields {
        Fields {
            title: title.into(),
            time: EventTime {
                start: t(start),
                end: t(start) + TimeDelta::hours(1),
                all_day: false,
            },
            location: None,
        }
    }

    #[test]
    fn calendar_edits_merge_field_by_field() {
        let sent = fields("Tech", "2026-11-23T12:30:00Z");
        let early = t("2026-11-20T10:00:00Z");
        let late = t("2026-11-21T10:00:00Z");
        // Moved in the calendar only: the time goes to Notion.
        let cal = fields("Tech", "2026-11-23T13:00:00Z");
        let p = inbound_patch(&sent, &cal, late, &sent, early);
        assert_eq!(p.time, Some(cal.time));
        assert_eq!(p.title, None);
        // Renamed in Notion, moved in the calendar: both stay.
        let notion = fields("Tech sync", "2026-11-23T12:30:00Z");
        let p = inbound_patch(&sent, &cal, early, &notion, late);
        assert_eq!((p.title, p.time), (None, Some(cal.time)));
        // Both moved it: the later edit wins.
        let notion = fields("Tech", "2026-11-23T14:00:00Z");
        assert!(inbound_patch(&sent, &cal, early, &notion, late).is_empty());
        assert_eq!(
            inbound_patch(&sent, &cal, late, &notion, early).time,
            Some(cal.time)
        );
        // Fields round-trip through the item row.
        assert_eq!(Fields::from_json(&sent.to_json()), Some(sent));
    }
}
