//! Calendar writes: what a queued write does ([`CalendarWrite`]), queueing
//! it under its account's outbox connector, and sending it, with the audit
//! log, like every external write.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use atrium_core::api::{HubEvent, WriteStatus, database_ref, meeting_ref};
use atrium_core::model::{ContainerRef, Event, EventDraft, EventPatch, PersonId, SourceRef};
use atrium_google::GoogleError;
use atrium_google::convert;
use atrium_notion::series::{self as notion_series, Parts};
use atrium_store::audit::AuditRecord;
use atrium_store::outbox::{Claim, Enqueued, Entry, NewEntry, Retry, Status};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{Calendars, google_container, google_queue, notion_queue, series};
use crate::db;

/// Upper bound for one write, including the clients' own retries.
const DISPATCH_DEADLINE: Duration = Duration::from_secs(300);
const LEASE: Duration = Duration::from_secs(600);

/// A new Notion entry made from an event someone created in a two-way
/// connection's calendar: the connection then sends the entry to that
/// event instead of making a copy (ADR 0039).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Adopt {
    pub connection: String,
    /// The event's id in the connection's calendar.
    pub target_id: String,
}

/// What a queued calendar write does. Stored as the outbox payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CalendarWrite {
    Create {
        draft: EventDraft,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        adopt: Option<Adopt>,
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
    /// Writes a connection's copy of a Notion entry into its Google
    /// calendar. Entries queued before ADR 0039 name no connection or
    /// account: they belong to the config's projection.
    Project {
        calendar: String,
        id: String,
        source: String,
        body: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connection: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
    },
    /// Deletes a connection's copy.
    Unproject {
        calendar: String,
        id: String,
        source: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connection: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
    },
    /// Makes one occurrence of a series (`page` None), or brings it to
    /// what the series wants, leaving parts changed by hand (ADR 0039).
    Occurrence {
        series: String,
        day: NaiveDate,
        calendar: ContainerRef,
        page: Option<String>,
        title: String,
        /// Each part's properties.
        writes: BTreeMap<String, Map<String, Value>>,
        /// Each part's normal form.
        parts: Parts,
        /// What Atrium last wrote (absent for a new page).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<Parts>,
    },
    /// Trashes an occurrence its series no longer has, unless someone
    /// changed it by hand.
    DropOccurrence {
        series: String,
        day: NaiveDate,
        calendar: ContainerRef,
        page: String,
        base: Parts,
    },
    /// Sets the text Atrium writes on a control row (`Atrium`): the
    /// property and its text.
    RowStatus {
        row: SourceRef,
        status: (String, String),
    },
    /// Gives a link connection a new subscribe link and writes it to the
    /// row's `link` property (and `status`). The token is made when the
    /// write is sent, so it is never stored, in the outbox or anywhere:
    /// the hub keeps only its hash.
    FeedLink {
        row: SourceRef,
        connection: String,
        link: String,
        /// The links' base, e.g. `https://91-92-109-86.sslip.io`.
        base_url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<(String, String)>,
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
            Self::Occurrence { page: None, .. } => "series.create",
            Self::Occurrence { .. } => "series.update",
            Self::DropOccurrence { .. } => "series.drop",
            Self::RowStatus { .. } => "calendar.row_status",
            Self::FeedLink { .. } => "calendar.feed_link",
        }
    }

    /// The calendar (or control database) the write lands in.
    /// `projection_account` is the Google account of the config's
    /// projection, for writes queued before connections named theirs.
    pub(super) fn target(&self, projection_account: Option<&str>) -> Option<ContainerRef> {
        match self {
            Self::Create { draft, .. } => draft.target.clone(),
            Self::Update { event, .. }
            | Self::Delete { event }
            | Self::AddSection { event, .. } => Some(event.container.clone()),
            Self::Project {
                calendar, account, ..
            }
            | Self::Unproject {
                calendar, account, ..
            } => account
                .as_deref()
                .or(projection_account)
                .map(|a| google_container(a, calendar)),
            Self::Occurrence { calendar, .. } | Self::DropOccurrence { calendar, .. } => {
                Some(calendar.clone())
            }
            Self::RowStatus { row, .. } | Self::FeedLink { row, .. } => Some(row.container.clone()),
        }
    }

    fn is_projection(&self) -> bool {
        matches!(self, Self::Project { .. } | Self::Unproject { .. })
    }

    /// Writes that are the hub's own upkeep, not someone's change.
    fn is_upkeep(&self) -> bool {
        self.is_projection()
            || matches!(
                self,
                Self::Occurrence { .. }
                    | Self::DropOccurrence { .. }
                    | Self::RowStatus { .. }
                    | Self::FeedLink { .. }
            )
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

/// What a dispatched write did, beyond the entry it left.
enum Outcome {
    Entry(Option<Event>),
    /// An occurrence was made or brought up to date; `base` is what Atrium
    /// has now written to it.
    Occurrence {
        event: Option<Event>,
        page: String,
        base: Parts,
    },
    /// The occurrence page is gone: someone removed it.
    OccurrenceGone,
    /// An occurrence the series no longer has: trashed, or kept because
    /// someone changed it.
    Dropped {
        trashed: bool,
    },
}

impl Outcome {
    fn event(&self) -> Option<&Event> {
        match self {
            Self::Entry(e) | Self::Occurrence { event: e, .. } => e.as_ref(),
            _ => None,
        }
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
    /// The outbox connector a write to `target` goes to.
    pub fn queue_for(target: &ContainerRef) -> String {
        if target.connector == atrium_google::CONNECTOR_ID {
            google_queue(&target.account)
        } else {
            notion_queue(&target.account)
        }
    }

    pub(super) fn projection_account(&self) -> Option<&str> {
        self.projection().map(|(g, _)| g.config.id.as_str())
    }

    /// Queues a write as `actor`. Idempotent on `key`.
    pub fn queue(&self, write: &CalendarWrite, key: &str, actor: &str) -> anyhow::Result<Enqueued> {
        let target = write
            .target(self.projection_account())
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
        let target = write.target(self.projection_account());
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
        let sent = match result {
            Ok(outcome) => {
                let event = outcome.event().cloned();
                let title = match (&event, &write) {
                    (Some(e), _) => e.title.clone(),
                    (None, CalendarWrite::Project { body, .. }) => {
                        body["summary"].as_str().unwrap_or_default().to_owned()
                    }
                    (None, CalendarWrite::Occurrence { title, .. }) => title.clone(),
                    _ => String::new(),
                };
                let ext = match &write {
                    CalendarWrite::Update { event, .. }
                    | CalendarWrite::Delete { event }
                    | CalendarWrite::AddSection { event, .. } => event.external_id.clone(),
                    CalendarWrite::Project { id, .. } | CalendarWrite::Unproject { id, .. } => {
                        id.clone()
                    }
                    CalendarWrite::DropOccurrence { page, .. } => page.clone(),
                    CalendarWrite::RowStatus { row, .. } | CalendarWrite::FeedLink { row, .. } => {
                        row.external_id.clone()
                    }
                    CalendarWrite::Create { .. } | CalendarWrite::Occurrence { .. } => event
                        .as_ref()
                        .map(|e| e.source.external_id.clone())
                        .unwrap_or_default(),
                };
                let detail = json!({
                    "title": title, "calendar": target.container_id, "actor": actor,
                    "source": match &write {
                        CalendarWrite::Project { source, .. } | CalendarWrite::Unproject { source, .. } => Some(source.clone()),
                        CalendarWrite::Occurrence { series, .. } | CalendarWrite::DropOccurrence { series, .. } => Some(series.clone()),
                        _ => None,
                    },
                    "connection": match &write {
                        CalendarWrite::Project { connection, .. } | CalendarWrite::Unproject { connection, .. } => connection.clone(),
                        _ => None,
                    },
                });
                let (outbox, cache, q, action) = (
                    self.outbox.clone(),
                    self.cache.clone(),
                    queue.to_owned(),
                    entry.action.clone(),
                );
                let w = write.clone();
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
                    if let Err(e) = after_write(&cache, claim.id(), &w, &outcome) {
                        // The next sync and plan fix the cache anyway.
                        tracing::warn!(error = %e, "cannot record a calendar write");
                    }
                    Ok(())
                })
                .await?;
                Sent::Done(event.map(Box::new))
            }
            Err(e) => {
                let msg = format!("{e:#}");
                let status = self.fail(claim, msg.clone(), retry_for(&e)).await?;
                if status == Status::Failed {
                    let (cache, m, w) = (self.cache.clone(), msg.clone(), write.clone());
                    let _ = db::blocking(move || -> anyhow::Result<()> {
                        if w.is_projection() {
                            cache.item_sent(claim.id(), false, Some(&m))?;
                        } else if matches!(
                            w,
                            CalendarWrite::Occurrence { .. } | CalendarWrite::DropOccurrence { .. }
                        ) {
                            series::write_failed(cache.db(), claim.id())?;
                        }
                        Ok(())
                    })
                    .await;
                }
                match status {
                    Status::Pending => Sent::WillRetry(msg),
                    _ => Sent::GaveUp(msg),
                }
            }
        };
        if !write.is_upkeep() {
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
        }
        let changes_entries = !write.is_projection()
            && !matches!(
                write,
                CalendarWrite::RowStatus { .. } | CalendarWrite::FeedLink { .. }
            );
        if changes_entries && matches!(sent, Sent::Done(_)) {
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
                // The connections carry it to the other calendars.
                self.wake.notify_one();
            }
        }
        Ok(sent)
    }

    async fn dispatch(
        &self,
        write: &CalendarWrite,
        target: &ContainerRef,
        key: &str,
    ) -> anyhow::Result<Outcome> {
        let notion = self.notion.connector();
        if target.connector == atrium_notion::client::CONNECTOR_ID {
            return Ok(match write {
                CalendarWrite::Create { draft, .. } => {
                    Outcome::Entry(Some(notion.create_event(draft, key).await?))
                }
                CalendarWrite::Update { event, patch } => {
                    Outcome::Entry(Some(notion.update_event(event, patch).await?))
                }
                CalendarWrite::Delete { event } => {
                    notion.delete_event(event).await?;
                    Outcome::Entry(None)
                }
                CalendarWrite::AddSection {
                    event,
                    heading,
                    markdown,
                } => {
                    notion.add_section(event, heading, markdown).await?;
                    Outcome::Entry(notion.get_event(event).await?)
                }
                CalendarWrite::Occurrence {
                    calendar,
                    page,
                    title,
                    writes,
                    parts,
                    base,
                    ..
                } => {
                    self.put_occurrence(
                        calendar,
                        page.as_deref(),
                        title,
                        writes,
                        parts,
                        base.as_ref(),
                        key,
                    )
                    .await?
                }
                CalendarWrite::DropOccurrence {
                    calendar,
                    page,
                    base,
                    ..
                } => self.drop_occurrence(calendar, page, base).await?,
                CalendarWrite::RowStatus {
                    row,
                    status: (name, text),
                } => {
                    let mut props = Map::new();
                    props.insert(
                        name.clone(),
                        json!({ "rich_text": atrium_notion::api::write::rich_text(text) }),
                    );
                    notion
                        .update_properties(&row.container.account, &row.external_id, &props)
                        .await?;
                    Outcome::Entry(None)
                }
                CalendarWrite::FeedLink {
                    row,
                    connection,
                    link,
                    base_url,
                    status,
                } => {
                    let token = super::connections::new_token()?;
                    let url = format!("{}/ics/{token}.ics", base_url.trim_end_matches('/'));
                    let mut props = Map::new();
                    props.insert(link.clone(), json!({ "url": url }));
                    if let Some((name, text)) = status {
                        props.insert(
                            name.clone(),
                            json!({ "rich_text": atrium_notion::api::write::rich_text(text) }),
                        );
                    }
                    notion
                        .update_properties(&row.container.account, &row.external_id, &props)
                        .await?;
                    // The row has the link now: only then does it work.
                    let (cache, c) = (self.cache.clone(), connection.clone());
                    db::blocking(move || -> anyhow::Result<()> {
                        cache.set_feed_token(&c, &token)?;
                        cache.set_link(&c, &url)
                    })
                    .await?;
                    Outcome::Entry(None)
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
        Ok(Outcome::Entry(match write {
            CalendarWrite::Create { draft, .. } => {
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
            CalendarWrite::Update { patch, .. } if patch.body.is_some() => {
                bail!(atrium_core::Error::Mapping(
                    "a Google event has no page body".into()
                ))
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
            CalendarWrite::Project { id, body, .. } if convert::is_created_here(id) => {
                g.client.put_event(cal, id, body).await?;
                None
            }
            CalendarWrite::Project { id, body, .. } => {
                // An adopted event (made in a two-way calendar) is patched:
                // a PUT would drop what Atrium does not send (guests, a
                // call link), and only its creator may set `source`.
                let mut body = body.clone();
                if let Some(o) = body.as_object_mut() {
                    o.remove("source");
                }
                g.client.patch_event(cal, id, &body).await?;
                None
            }
            CalendarWrite::Unproject { id, .. } => {
                g.client.delete_event(cal, id).await?;
                None
            }
            _ => bail!("not a google write"),
        }))
    }

    /// Makes an occurrence page, or writes the parts of one that are still
    /// as Atrium left them.
    #[allow(clippy::too_many_arguments)]
    async fn put_occurrence(
        &self,
        calendar: &ContainerRef,
        page: Option<&str>,
        title: &str,
        writes: &BTreeMap<String, Map<String, Value>>,
        parts: &Parts,
        base: Option<&Parts>,
        key: &str,
    ) -> anyhow::Result<Outcome> {
        let notion = self.notion.connector();
        let mapper = notion.event_mapper(calendar).await?;
        let dir = notion.directory();
        let Some(id) = page else {
            let all: Map<String, Value> = writes.values().flat_map(|m| m.clone()).collect();
            let created = notion.create_page_with(calendar, title, &all, key).await?;
            let event = mapper.to_event(&created, &dir)?;
            return Ok(Outcome::Occurrence {
                event,
                page: atrium_notion::schema::normalize_id(&created.id),
                base: parts.clone(),
            });
        };
        let Some(current) = notion.page(&calendar.account, id).await? else {
            return Ok(Outcome::OccurrenceGone);
        };
        let Some(event) = mapper.to_event(&current, &dir)? else {
            // The date was cleared: no longer an entry, as if removed.
            return Ok(Outcome::OccurrenceGone);
        };
        let now = notion_series::parts_of(&current, &event, parts.keys().cloned());
        let (write, next) =
            notion_series::changed_parts(base.unwrap_or(&Parts::new()), &now, parts);
        let mut props: Map<String, Value> = Map::new();
        for k in &write {
            props.extend(writes.get(k).cloned().unwrap_or_default());
        }
        // Link it to its series if the link was lost (or the calendar
        // gained the relation since).
        for (name, v) in writes.get("@series").into_iter().flatten() {
            let linked = current
                .properties
                .get(name)
                .is_some_and(|p| notion_series::normal(p) != json!([]));
            if !linked {
                props.insert(name.clone(), v.clone());
            }
        }
        let event = if props.is_empty() {
            Some(event)
        } else {
            let updated = notion
                .update_properties(&calendar.account, id, &props)
                .await?;
            mapper.to_event(&updated, &dir)?
        };
        Ok(Outcome::Occurrence {
            event,
            page: id.to_owned(),
            base: next,
        })
    }

    /// Trashes an occurrence page that is still as Atrium left it.
    async fn drop_occurrence(
        &self,
        calendar: &ContainerRef,
        page: &str,
        base: &Parts,
    ) -> anyhow::Result<Outcome> {
        let notion = self.notion.connector();
        let mapper = notion.event_mapper(calendar).await?;
        let Some(current) = notion.page(&calendar.account, page).await? else {
            return Ok(Outcome::Dropped { trashed: true });
        };
        let Some(event) = mapper.to_event(&current, &notion.directory())? else {
            return Ok(Outcome::Dropped { trashed: false });
        };
        let now = notion_series::parts_of(&current, &event, base.keys().cloned());
        if !notion_series::untouched(base, &now) {
            return Ok(Outcome::Dropped { trashed: false });
        }
        notion.trash_page(&calendar.account, page).await?;
        Ok(Outcome::Dropped { trashed: true })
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
}

/// Records a finished write in the cache and the calendar jobs' tables.
fn after_write(
    cache: &crate::meetings::Cache,
    outbox_id: i64,
    write: &CalendarWrite,
    outcome: &Outcome,
) -> anyhow::Result<()> {
    match (write, outcome) {
        (CalendarWrite::Project { .. } | CalendarWrite::Unproject { .. }, _) => {
            cache.item_sent(outbox_id, true, None)
        }
        (CalendarWrite::Delete { event }, _) => cache.remove(event).map(|_| ()),
        (CalendarWrite::Create { adopt: Some(a), .. }, Outcome::Entry(Some(e))) => {
            cache.upsert(e)?;
            super::connections::adopted(cache, a, e)
        }
        (CalendarWrite::Occurrence { parts, .. }, Outcome::Occurrence { event, page, base }) => {
            if let Some(e) = event {
                cache.upsert(e)?;
            }
            series::occurrence_written(cache.db(), outbox_id, page, base, parts)
        }
        (CalendarWrite::Occurrence { .. }, Outcome::OccurrenceGone) => {
            series::occurrence_removed(cache.db(), outbox_id)
        }
        (CalendarWrite::DropOccurrence { calendar, page, .. }, Outcome::Dropped { trashed }) => {
            if *trashed {
                cache.remove(&SourceRef {
                    container: calendar.clone(),
                    external_id: page.clone(),
                })?;
            }
            series::occurrence_dropped(cache.db(), outbox_id, *trashed)
        }
        (_, o) => match o.event() {
            Some(e) => cache.upsert(e).map(|_| ()),
            None => Ok(()),
        },
    }
}
