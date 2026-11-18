//! The meeting operations (calendar entries, ADR 0016): one function per
//! operation, enforcing `meetings:read[:<account>]` and
//! `meetings:write:<account>`, like the task operations in the parent
//! module. Reads come from the meeting cache; writes go through the
//! calendar queues of the outbox ([`crate::calendar`]) with the principal
//! as the audited actor.
//!
//! Times: requests carry RFC 3339 timestamps with an offset (`start`,
//! `end`) or dates (`date`, `end_date`) for all-day entries. List windows
//! are dates in the hub's time zone; an entry is in the window when any of
//! the days it covers is.

use atrium_core::api::{
    CalendarInfo, CalendarStatus, CreateMeetingRequest, DeleteMeetingQuery, MeetingBody,
    MeetingItem, MeetingList, MeetingListQuery, MeetingWriteResult, UpdateMeetingRequest,
    WriteStatus, database_ref, parse_database_ref, parse_meeting_ref,
};
use atrium_core::model::{Event, EventDraft, EventPatch, EventTime, SourceRef};
use atrium_store::outbox::Enqueued;
use chrono::{DateTime, FixedOffset, NaiveDate, TimeDelta, TimeZone, Utc};

use super::{Error, MAX_TITLE, Result, bad, body_edit, body_view, source_error, write_key};
use crate::api::Api;
use crate::calendar::{CalendarWrite, Calendars};
use crate::db;
use crate::meetings::MeetingFilter;
use crate::tokens::{Forbidden, Principal, Scope};

/// Entries returned by [`list_meetings`] without a `limit`, and at most.
pub const DEFAULT_LIMIT: usize = 100;
pub const MAX_LIMIT: usize = 500;
/// The longest window [`list_meetings`] answers for.
pub const MAX_DAYS: i64 = 366;
const MAX_LOCATION: usize = 1_000;
const MAX_BODY: usize = 50_000;
/// A timed entry may last at most this long.
const MAX_LENGTH: TimeDelta = TimeDelta::days(60);

/// The accounts whose entries the caller may read; 403 without any
/// `meetings:read` scope.
fn readable(api: &Api, p: &Principal) -> Result<Vec<String>> {
    let any = p
        .scopes
        .iter()
        .any(|s| matches!(s, Scope::All | Scope::MeetingsRead(_)));
    if !any {
        return Err(Forbidden {
            principal: p.name.clone(),
            scope: Scope::MeetingsRead(None),
        }
        .into());
    }
    Ok(p.meeting_accounts(api.calendars.accounts()))
}

fn may_write_somewhere(p: &Principal) -> Result<()> {
    let any = p
        .scopes
        .iter()
        .any(|s| matches!(s, Scope::All | Scope::MeetingsWrite(_)));
    if any {
        Ok(())
    } else {
        Err(Forbidden {
            principal: p.name.clone(),
            scope: Scope::MeetingsWrite(None),
        }
        .into())
    }
}

pub(super) fn item(api: &Api, e: &Event) -> MeetingItem {
    let cals = &api.calendars;
    let name = cals.info(&e.source.container).map(|i| i.name);
    MeetingItem::new(e, name, cals.event_writable(e), &api.timezone)
}

/// Midnight starting `d` in the hub's time zone.
fn day_start(api: &Api, d: NaiveDate) -> DateTime<Utc> {
    let local = d.and_hms_opt(0, 0, 0).expect("midnight");
    api.timezone
        .from_local_datetime(&local)
        .earliest()
        .unwrap_or_else(|| local.and_utc().with_timezone(&api.timezone))
        .with_timezone(&Utc)
}

/// Calendar entries overlapping `from`..=`to`.
pub fn list_meetings(api: &Api, p: &Principal, q: MeetingListQuery) -> Result<MeetingList> {
    let mut accounts = readable(api, p)?;
    if let Some(a) = &q.account {
        accounts.retain(|x| x == a);
    }
    let today = Utc::now().with_timezone(&api.timezone).date_naive();
    let from = q.from.unwrap_or(today);
    let to = q.to.unwrap_or(from + TimeDelta::days(7));
    if to < from {
        return bad("`to` is before `from`");
    }
    if (to - from).num_days() > MAX_DAYS {
        return bad(format!("ask for at most {MAX_DAYS} days at a time"));
    }
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let containers = match q
        .calendar
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        Some(c) => vec![parse_database_ref(c).ok_or_else(|| {
            Error::BadInput(format!("{c:?} is not a calendar ref (see calendar.status)"))
        })?],
        None => Vec::new(),
    };
    let project = q.project.filter(|p| !p.trim().is_empty());
    let hidden = super::hidden_projects(api, q.include_archived, project.as_deref())?;
    // All-day entries are stored as UTC dates, so look a day further each
    // way and keep the entries whose days overlap the window.
    let filter = MeetingFilter {
        accounts,
        ends_after: Some(day_start(api, from) - TimeDelta::days(1)),
        starts_before: Some(day_start(api, to + TimeDelta::days(1)) + TimeDelta::days(1)),
        containers,
        project,
        kind: q.kind,
        text: q.text.filter(|t| !t.trim().is_empty()),
        limit: None,
    };
    let (events, _) = api.calendars.cache().query(&filter)?;
    let mut meetings: Vec<MeetingItem> = events
        .iter()
        .filter(|e| {
            let (a, b) = e.days(&api.timezone);
            a <= to && b >= from && e.project.as_ref().is_none_or(|p| !hidden.contains(p))
        })
        .map(|e| item(api, e))
        .collect();
    meetings.sort_by(|a, b| {
        (a.start_date, !a.all_day, a.start, &a.title).cmp(&(
            b.start_date,
            !b.all_day,
            b.start,
            &b.title,
        ))
    });
    let truncated = meetings.len() > limit;
    meetings.truncate(limit);
    Ok(MeetingList {
        meetings,
        truncated,
        from,
        to,
        timezone: api.timezone.name().to_owned(),
    })
}

fn source_of(r: &str) -> Result<SourceRef> {
    parse_meeting_ref(r).ok_or_else(|| {
        Error::BadInput(format!(
            "{r:?} is not a meeting ref (`<connector>:<account>:<calendar>:<id>`)"
        ))
    })
}

fn cached(api: &Api, s: &SourceRef) -> Result<Event> {
    api.calendars.cache().get(s)?.ok_or_else(|| {
        Error::NotFound(format!(
            "no calendar entry {}",
            atrium_core::api::meeting_ref(s)
        ))
    })
}

pub fn get_meeting(api: &Api, p: &Principal, r: &str) -> Result<MeetingItem> {
    let source = source_of(r)?;
    let accounts = readable(api, p)?;
    if !accounts.contains(&source.container.account) {
        // As if it did not exist: the caller may not know the account.
        return Err(Error::NotFound(format!("no calendar entry {r}")));
    }
    Ok(item(api, &cached(api, &source)?))
}

/// Why an entry has no page body Atrium can read or change, if it has
/// none: only Notion entries are pages. A Google event's description is
/// not a page body (it may be HTML, and invitations are someone else's),
/// so it is neither shown nor written as one.
fn no_body(e: &Event) -> Option<String> {
    (e.source.container.connector != atrium_notion::client::CONNECTOR_ID).then(|| {
        format!(
            "{} is a {} calendar entry: only entries in Notion calendars have a page body",
            atrium_core::api::meeting_ref(&e.source),
            e.source.container.connector
        )
    })
}

/// A Notion entry's page body, read from Notion now (ADR 0041).
pub async fn get_meeting_body(api: &Api, p: &Principal, r: &str) -> Result<MeetingBody> {
    let source = source_of(r)?;
    let accounts = readable(api, p)?;
    if !accounts.contains(&source.container.account) {
        return Err(Error::NotFound(format!("no calendar entry {r}")));
    }
    let (cals, s) = (api.calendars.clone(), source.clone());
    let event = db::blocking(move || cals.cache().get(&s))
        .await?
        .ok_or_else(|| Error::NotFound(format!("no calendar entry {r}")))?;
    if let Some(why) = no_body(&event) {
        return bad(why);
    }
    let body = api
        .hub
        .connector()
        .event_body(&event.source)
        .await
        .map_err(source_error)?;
    let body = body_view(
        body,
        api.calendars.event_writable(&event),
        "the entry is read-only in Atrium",
    );
    Ok(MeetingBody {
        meeting_ref: atrium_core::api::meeting_ref(&event.source),
        markdown: body.markdown,
        editable: body.editable,
        reason: body.reason,
        version: body.version,
        truncated: body.truncated,
    })
}

pub fn calendar_status(api: &Api, p: &Principal) -> Result<CalendarStatus> {
    let accounts = readable(api, p)?;
    let cals = &api.calendars;
    let states = cals.cache().states()?;
    let calendars = cals
        .containers()
        .into_iter()
        .filter(|c| accounts.contains(&c.account))
        .map(|c| {
            let info = cals.info(&c);
            let s = states.iter().find(|s| s.container == c);
            CalendarInfo {
                calendar_ref: database_ref(&c),
                name: info
                    .as_ref()
                    .map_or_else(|| c.container_id.clone(), |i| i.name.clone()),
                account: c.account.clone(),
                connector: c.connector.clone(),
                project: cals.calendar_project(&c),
                timezone: info
                    .as_ref()
                    .map_or(api.timezone, |i| i.tz)
                    .name()
                    .to_owned(),
                writable: info.as_ref().is_some_and(|i| i.writable)
                    && p.allows(&Scope::MeetingsWrite(Some(c.account.clone()))),
                fields: info
                    .map(|i| i.fields.iter().map(|f| (*f).to_owned()).collect())
                    .unwrap_or_default(),
                meetings: s.map_or(0, |s| s.meetings),
                last_success_at: s.and_then(|s| s.last_success_at),
                last_error: s.and_then(|s| s.last_error.clone()),
                last_error_at: s.and_then(|s| s.last_error_at),
            }
        })
        .collect();
    let sees_projection = cals.projection_accounts().is_some_and(|all| {
        all.iter()
            .all(|a| p.allows(&Scope::MeetingsRead(Some(a.clone()))))
    });
    Ok(CalendarStatus {
        calendars,
        projection: if sees_projection {
            cals.projection_status()?
        } else {
            None
        },
        connections: cals
            .connection_infos()?
            .into_iter()
            .filter(|c| accounts.contains(&c.account))
            .collect(),
        series: cals
            .series_infos()
            .into_iter()
            .filter(|s| accounts.contains(&s.account))
            .collect(),
        timezone: api.timezone.name().to_owned(),
    })
}

// ---- Writes ----

/// The time of an entry from a request's fields. `current` is the entry
/// being changed (None when creating). None when the request does not move
/// it.
fn when(
    start: Option<DateTime<FixedOffset>>,
    end: Option<DateTime<FixedOffset>>,
    date: Option<NaiveDate>,
    end_date: Option<NaiveDate>,
    current: Option<&Event>,
) -> Result<Option<EventTime>> {
    let midnight = |d: NaiveDate| d.and_hms_opt(0, 0, 0).expect("midnight").and_utc();
    let t = match (start, date) {
        (Some(_), Some(_)) => {
            return bad("give `start` for a timed entry or `date` for an all-day one, not both");
        }
        (Some(s), None) => {
            let s = s.with_timezone(&Utc);
            let e = match (end, current) {
                (Some(e), _) => e.with_timezone(&Utc),
                (None, Some(c)) if !c.all_day => s + (c.end - c.start),
                _ => s + TimeDelta::hours(1),
            };
            EventTime {
                start: s,
                end: e,
                all_day: false,
            }
        }
        (None, Some(d)) => {
            let last = match (end_date, current) {
                (Some(l), _) => l,
                (None, Some(c)) if c.all_day => d + ((c.end - c.start) - TimeDelta::days(1)),
                _ => d,
            };
            if last < d {
                return bad("`end_date` is before `date`");
            }
            EventTime {
                start: midnight(d),
                end: midnight(last + TimeDelta::days(1)),
                all_day: true,
            }
        }
        (None, None) => match (end, end_date, current) {
            (None, None, Some(_)) => return Ok(None),
            (Some(e), None, Some(c)) if !c.all_day => EventTime {
                start: c.start,
                end: e.with_timezone(&Utc),
                all_day: false,
            },
            (None, Some(l), Some(c)) if c.all_day => {
                if midnight(l) < c.start {
                    return bad("`end_date` is before the entry's first day");
                }
                EventTime {
                    start: c.start,
                    end: midnight(l + TimeDelta::days(1)),
                    all_day: true,
                }
            }
            (_, _, Some(_)) => {
                return bad("`end` goes with a timed entry, `end_date` with an all-day one");
            }
            (_, _, None) => return bad("give `start` (and `end`) or `date` (and `end_date`)"),
        },
    };
    if t.end <= t.start {
        return bad("an entry must end after it starts");
    }
    if !t.all_day && t.end - t.start > MAX_LENGTH {
        return bad("a timed entry may last at most 60 days; use dates for longer ones");
    }
    Ok(Some(t))
}

fn check_text(name: &str, s: &Option<String>, max: usize) -> Result<()> {
    match s {
        Some(v) if v.chars().count() > max => bad(format!("{name} is over {max} characters")),
        _ => Ok(()),
    }
}

fn check_timezone(tz: &Option<String>) -> Result<()> {
    match tz {
        Some(z) if z.parse::<chrono_tz::Tz>().is_err() => {
            bad(format!("{z:?} is not an IANA time zone"))
        }
        _ => Ok(()),
    }
}

/// Fails unless the calendar has every field the request sets.
fn check_fields(fields: &[&str], set: &[(&str, bool)], calendar: &str) -> Result<()> {
    for (f, on) in set {
        if *on && !fields.contains(f) {
            return bad(format!("calendar {calendar} has no {f} field"));
        }
    }
    Ok(())
}

fn check_project(api: &Api, project: Option<&str>) -> Result<()> {
    match project {
        Some(p) if api.registry().project(p).is_none() => {
            bad(format!("unknown project {p:?} (see projects.list)"))
        }
        _ => Ok(()),
    }
}

/// Queues `w` as `p`, sends it, and waits up to `send_timeout` for the
/// outcome. A reused key must name the same kind of write.
async fn write(
    api: &Api,
    p: &Principal,
    w: CalendarWrite,
    key: String,
) -> Result<MeetingWriteResult> {
    let (cals, actor, action) = (api.calendars.clone(), p.name.clone(), w.action());
    let target = match &w {
        CalendarWrite::Create { draft, .. } => draft.target.clone(),
        CalendarWrite::Update { event, .. }
        | CalendarWrite::Delete { event }
        | CalendarWrite::AddSection { event, .. } => Some(event.container.clone()),
        _ => None,
    }
    .expect("meeting writes name their calendar");
    let queue = Calendars::queue_for(&target);
    let (w2, queue2) = (w.clone(), queue.clone());
    let outbox_id = db::blocking(move || -> Result<i64> {
        let queued = cals.queue(&w2, &key, &actor)?;
        if let Enqueued::Existing(id) = queued {
            let same = cals
                .outbox()
                .get(id)
                .map_err(anyhow::Error::from)?
                .is_some_and(|e| e.connector == queue2 && e.action == action);
            if !same {
                return Err(Error::Conflict(
                    "this idempotency key was already used for another write".into(),
                ));
            }
        }
        Ok(queued.id())
    })
    .await?;
    let (status, event, error) = api
        .calendars
        .send_now(&queue, outbox_id, api.send_timeout)
        .await?;
    let meeting = match (&event, &w, status) {
        (Some(e), _, _) => Some(item(api, e)),
        (None, CalendarWrite::Update { event, .. }, WriteStatus::Sent) => {
            let (cals, s) = (api.calendars.clone(), event.clone());
            db::blocking(move || cals.cache().get(&s))
                .await?
                .map(|e| item(api, &e))
        }
        _ => None,
    };
    Ok(MeetingWriteResult {
        status,
        meeting,
        outbox_id,
        error,
    })
}

pub async fn create_meeting(
    api: &Api,
    p: &Principal,
    req: CreateMeetingRequest,
) -> Result<MeetingWriteResult> {
    may_write_somewhere(p)?;
    let target = parse_database_ref(&req.calendar).ok_or_else(|| {
        Error::BadInput("give `calendar`: a writable calendar ref from calendar.status".into())
    })?;
    p.require(&Scope::MeetingsWrite(Some(target.account.clone())))?;
    let info = api
        .calendars
        .info_fresh(&target)
        .await
        .ok_or_else(|| Error::NotFound(format!("no calendar {}", req.calendar)))?;
    if !info.writable {
        return Err(Error::Conflict(format!(
            "calendar {} is read-only: the hub does not write to it",
            req.calendar
        )));
    }
    let title = req.title.trim().to_owned();
    if title.is_empty() {
        return bad("an entry needs a title");
    }
    check_text("the title", &Some(title.clone()), MAX_TITLE)?;
    check_text("the location", &req.location, MAX_LOCATION)?;
    check_text("the body", &req.body, MAX_BODY)?;
    check_timezone(&req.timezone)?;
    let project = req.project.filter(|p| !p.trim().is_empty());
    check_fields(
        &info.fields,
        &[
            ("kind", req.kind.is_some()),
            (
                "project",
                project.is_some() && api.calendars.calendar_project(&target) != project,
            ),
            ("attendees", !req.attendees.is_empty()),
            ("location", req.location.is_some()),
        ],
        &req.calendar,
    )?;
    check_project(api, project.as_deref())?;
    let Some(time) = when(req.start, req.end, req.date, req.end_date, None)? else {
        return bad("give `start` (and `end`) or `date` (and `end_date`)");
    };
    let draft = EventDraft {
        title,
        target: Some(target),
        start: time.start,
        end: time.end,
        all_day: time.all_day,
        timezone: req.timezone,
        kind: req.kind,
        project,
        attendees: req.attendees,
        location: req.location,
        body: req.body,
    };
    let key = write_key(p, req.idempotency_key.as_deref())?;
    write(api, p, CalendarWrite::Create { draft, adopt: None }, key).await
}

/// The entry `r` names, if the caller may change it.
async fn writable_entry(api: &Api, p: &Principal, r: &str) -> Result<Event> {
    may_write_somewhere(p)?;
    let source = source_of(r)?;
    p.require(&Scope::MeetingsWrite(Some(
        source.container.account.clone(),
    )))?;
    api.calendars.info_fresh(&source.container).await;
    let (cals, s) = (api.calendars.clone(), source.clone());
    let current = db::blocking(move || cals.cache().get(&s))
        .await?
        .ok_or_else(|| Error::NotFound(format!("no calendar entry {r}")))?;
    if !api.calendars.event_writable(&current) {
        return Err(Error::Conflict(
            "this entry cannot be changed from Atrium: its calendar is read-only, or someone else organises it".into(),
        ));
    }
    Ok(current)
}

/// Calendar entries the caller may read that overlap `from`..`to`.
pub(super) fn entries_between(
    api: &Api,
    p: &Principal,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<MeetingItem>> {
    let accounts = p.meeting_accounts(api.calendars.accounts());
    if accounts.is_empty() {
        return Ok(Vec::new());
    }
    let filter = MeetingFilter {
        accounts,
        ends_after: Some(from),
        starts_before: Some(to),
        containers: Vec::new(),
        project: None,
        kind: None,
        text: None,
        limit: None,
    };
    let (events, _) = api.calendars.cache().query(&filter)?;
    Ok(events.iter().map(|e| item(api, e)).collect())
}

/// Adds a section under `heading` to a Notion entry's page (a meeting
/// note's summary), through the outbox like any write.
pub(super) async fn add_section(
    api: &Api,
    p: &Principal,
    r: &str,
    heading: &str,
    markdown: &str,
    key: &str,
) -> Result<MeetingWriteResult> {
    let current = writable_entry(api, p, r).await?;
    if current.source.container.connector != atrium_notion::client::CONNECTOR_ID {
        return bad("the summary goes to a Notion page: choose an entry from a Notion calendar");
    }
    check_text("the summary", &Some(markdown.to_owned()), MAX_BODY)?;
    write(
        api,
        p,
        CalendarWrite::AddSection {
            event: current.source,
            heading: heading.to_owned(),
            markdown: markdown.to_owned(),
        },
        write_key(p, Some(key))?,
    )
    .await
}

pub async fn update_meeting(
    api: &Api,
    p: &Principal,
    r: &str,
    req: UpdateMeetingRequest,
) -> Result<MeetingWriteResult> {
    let current = writable_entry(api, p, r).await?;
    let c = &current.source.container;
    let fields = api.calendars.info(c).map(|i| i.fields).unwrap_or_default();
    if req.clear_project && req.project.is_some() {
        return bad("give `project` or `clear_project`, not both");
    }
    if req.clear_location && req.location.is_some() {
        return bad("give `location` or `clear_location`, not both");
    }
    let title = req.title.map(|t| t.trim().to_owned());
    if title.as_deref() == Some("") {
        return bad("an entry needs a title");
    }
    check_text("the title", &title, MAX_TITLE)?;
    check_text("the location", &req.location, MAX_LOCATION)?;
    check_timezone(&req.timezone)?;
    check_fields(
        &fields,
        &[
            ("kind", req.kind.is_some()),
            ("project", req.project.is_some() || req.clear_project),
            ("attendees", req.attendees.is_some()),
            ("location", req.location.is_some() || req.clear_location),
        ],
        &database_ref(c),
    )?;
    check_project(api, req.project.as_deref())?;
    let body = body_edit(
        req.body,
        req.body_version,
        req.append_body,
        req.append_under,
    )?;
    if body.is_some()
        && let Some(why) = no_body(&current)
    {
        return bad(why);
    }
    let patch = EventPatch {
        body,
        title,
        time: when(req.start, req.end, req.date, req.end_date, Some(&current))?,
        timezone: req.timezone,
        kind: req.kind,
        project: if req.clear_project {
            Some(None)
        } else {
            req.project.map(Some)
        },
        attendees: req.attendees,
        location: if req.clear_location {
            Some(None)
        } else {
            req.location.map(Some)
        },
    };
    // A time zone alone changes nothing: it only says how to write a time.
    let probe = EventPatch {
        timezone: None,
        ..patch.clone()
    };
    if probe.is_empty() {
        return bad("nothing to change");
    }
    let key = write_key(p, req.idempotency_key.as_deref())?;
    write(
        api,
        p,
        CalendarWrite::Update {
            event: current.source,
            patch,
        },
        key,
    )
    .await
}

pub async fn delete_meeting(
    api: &Api,
    p: &Principal,
    r: &str,
    q: DeleteMeetingQuery,
) -> Result<MeetingWriteResult> {
    let current = writable_entry(api, p, r).await?;
    let key = write_key(p, q.idempotency_key.as_deref())?;
    write(
        api,
        p,
        CalendarWrite::Delete {
            event: current.source,
        },
        key,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }

    fn d(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    fn entry(start: &str, end: &str, all_day: bool) -> Event {
        let mut e = crate::meetings::tests::event(
            &crate::meetings::tests::container("notion", "work", "cal"),
            "a",
            "x",
            start,
            end,
        );
        e.all_day = all_day;
        e
    }

    #[test]
    fn times_from_requests() {
        let utc = |s: &str| at(s).with_timezone(&Utc);
        // Timed, default an hour.
        let t = when(
            Some(at("2026-11-12T10:00:00+01:00")),
            None,
            None,
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            (t.start, t.end, t.all_day),
            (
                utc("2026-11-12T09:00:00Z"),
                utc("2026-11-12T10:00:00Z"),
                false
            )
        );
        // All-day range.
        let t = when(
            None,
            None,
            Some(d("2026-12-24")),
            Some(d("2026-12-26")),
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            (t.start, t.end, t.all_day),
            (
                utc("2026-12-24T00:00:00Z"),
                utc("2026-12-27T00:00:00Z"),
                true
            )
        );
        // Moving keeps the length; changing the end keeps the start.
        let cur = entry("2026-11-12T09:00:00Z", "2026-11-12T09:30:00Z", false);
        let t = when(
            Some(at("2026-11-13T15:00:00Z")),
            None,
            None,
            None,
            Some(&cur),
        )
        .unwrap()
        .unwrap();
        assert_eq!(t.end, utc("2026-11-13T15:30:00Z"));
        let t = when(
            None,
            Some(at("2026-11-12T11:00:00Z")),
            None,
            None,
            Some(&cur),
        )
        .unwrap()
        .unwrap();
        assert_eq!((t.start, t.end), (cur.start, utc("2026-11-12T11:00:00Z")));
        assert!(when(None, None, None, None, Some(&cur)).unwrap().is_none());
        let days = entry("2026-12-24T00:00:00Z", "2026-12-27T00:00:00Z", true);
        let t = when(None, None, Some(d("2027-01-04")), None, Some(&days))
            .unwrap()
            .unwrap();
        assert_eq!(t.end, utc("2027-01-07T00:00:00Z"), "keeps three days");
        // Refusals.
        for bad in [
            when(
                Some(at("2026-11-12T10:00:00Z")),
                None,
                Some(d("2026-11-12")),
                None,
                None,
            ),
            when(
                Some(at("2026-11-12T10:00:00Z")),
                Some(at("2026-11-12T09:00:00Z")),
                None,
                None,
                None,
            ),
            when(
                None,
                None,
                Some(d("2026-11-12")),
                Some(d("2026-11-11")),
                None,
            ),
            when(None, None, None, None, None),
            when(
                None,
                Some(at("2026-11-12T10:00:00Z")),
                None,
                None,
                Some(&days),
            ),
            when(
                Some(at("2026-01-01T00:00:00Z")),
                Some(at("2026-06-01T00:00:00Z")),
                None,
                None,
                None,
            ),
        ] {
            assert!(bad.is_err());
        }
    }
}
