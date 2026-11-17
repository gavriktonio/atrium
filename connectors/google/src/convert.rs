//! Google event JSON ↔ canonical [`Event`]s, and the bodies Atrium writes.
//!
//! - Reading: cancelled events and working-location entries are not
//!   calendar entries. All-day events keep Google's exclusive end date,
//!   which is the canonical form too. Attendees resolve to people by email;
//!   others read as `email:<address>`. The organizer and whether the event
//!   repeats go into `extra`, so the hub can tell which events it may edit
//!   ([`is_editable`]).
//! - Writing: events created from Atrium get an id derived from the
//!   idempotency key ([`created_id`]), and projected Notion entries one
//!   derived from their ref ([`projected_id`]), so a retry never makes a
//!   second event. Projected events carry private extended properties
//!   naming their source and a hash of their body ([`project`]).

use atrium_core::model::{
    ContainerRef, Event, EventDraft, EventKind, EventPatch, PersonId, SourceRef,
};
use aws_lc_rs::digest::{SHA256, digest};
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use serde_json::{Map, Value, json};

/// Prefix for attendees that are not in the people directory.
pub const EMAIL_PREFIX: &str = "email:";
/// The private extended property every projected event carries.
pub const OWNED: &str = "atrium=1";
const DESCRIPTION_LIMIT: usize = 2_000;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha(text: &str) -> String {
    hex(digest(&SHA256, text.as_bytes()).as_ref())
}

/// The id of an event created from Atrium with `idempotency_key`. Event ids
/// may only use `a`–`v` and digits (base32hex); hex is a subset.
pub fn created_id(idempotency_key: &str) -> String {
    format!("atrium{}", &sha(&format!("create:{idempotency_key}"))[..40])
}

/// Whether Atrium chose the event id `id` ([`created_id`],
/// [`projected_id`], [`connection_id`]), rather than Google.
pub fn is_created_here(id: &str) -> bool {
    id.starts_with("atrium")
}

/// The id of the projected copy of the entry with ref `source`.
pub fn projected_id(source: &str) -> String {
    format!("atrium{}", &sha(&format!("projection:{source}"))[..40])
}

fn midnight(d: NaiveDate) -> DateTime<Utc> {
    d.and_hms_opt(0, 0, 0).expect("midnight").and_utc()
}

/// (instant, all-day) of a Google `start`/`end` object.
fn read_time(v: &Value) -> Option<(DateTime<Utc>, bool)> {
    if let Some(d) = v.get("date").and_then(Value::as_str) {
        return NaiveDate::parse_from_str(d, "%Y-%m-%d")
            .ok()
            .map(|d| (midnight(d), true));
    }
    let t = v.get("dateTime").and_then(Value::as_str)?;
    DateTime::parse_from_rfc3339(t)
        .ok()
        .map(|t| (t.with_timezone(&Utc), false))
}

/// A Google event as a canonical entry; None for cancelled events and
/// entries that are not on the calendar (working location). `person` maps
/// an email address to a person id.
pub fn to_event(
    container: &ContainerRef,
    v: &Value,
    person: &dyn Fn(&str) -> Option<PersonId>,
) -> Option<Event> {
    let s = |k: &str| v.get(k).and_then(Value::as_str);
    if s("status") == Some("cancelled") || s("eventType") == Some("workingLocation") {
        return None;
    }
    let id = s("id")?;
    let (start, all_day) = read_time(v.get("start")?)?;
    let end = v
        .get("end")
        .and_then(read_time)
        .map(|(t, _)| t)
        .filter(|e| *e > start)
        .unwrap_or_else(|| {
            start
                + if all_day {
                    chrono::TimeDelta::days(1)
                } else {
                    chrono::TimeDelta::hours(1)
                }
        });
    let attendees: Vec<PersonId> = v
        .get("attendees")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|x| x.get("resource").and_then(Value::as_bool) != Some(true))
                .filter_map(|x| x.get("email").and_then(Value::as_str))
                .map(|e| person(e).unwrap_or_else(|| format!("{EMAIL_PREFIX}{e}")))
                .collect()
        })
        .unwrap_or_default();
    let kind = match s("eventType") {
        Some("outOfOffice") => EventKind::TimeOff,
        Some("focusTime") => EventKind::Other,
        _ if attendees.len() > 1 || v.get("conferenceData").is_some() => EventKind::Meeting,
        _ => EventKind::Other,
    };
    let mut extra = Map::new();
    if let Some(o) = v
        .get("organizer")
        .and_then(|o| o.get("email"))
        .and_then(Value::as_str)
    {
        extra.insert("organizer".into(), o.into());
    }
    if let Some(c) = v
        .get("creator")
        .and_then(|c| c.get("email"))
        .and_then(Value::as_str)
    {
        extra.insert("creator".into(), c.into());
    }
    if v.get("recurringEventId").is_some() || v.get("recurrence").is_some() {
        extra.insert("recurring".into(), true.into());
    }
    // One occurrence of a series: it can be changed on its own.
    if let Some(r) = s("recurringEventId") {
        extra.insert("series".into(), r.into());
    }
    if let Some(d) = s("description").filter(|d| !d.is_empty()) {
        extra.insert(
            "description".into(),
            d.chars().take(DESCRIPTION_LIMIT).collect::<String>().into(),
        );
    }
    if let Some(p) = v.pointer("/extendedProperties/private/atrium_source") {
        extra.insert("atrium_source".into(), p.clone());
    }
    let updated = s("updated")
        .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
        .map_or(start, |t| t.with_timezone(&Utc));
    Some(Event {
        source: SourceRef {
            container: container.clone(),
            external_id: id.to_owned(),
        },
        title: s("summary")
            .filter(|t| !t.is_empty())
            .unwrap_or("(no title)")
            .to_owned(),
        start,
        end,
        all_day,
        kind: Some(kind),
        project: None,
        attendees,
        location: s("location").filter(|l| !l.is_empty()).map(str::to_owned),
        url: s("htmlLink").map(str::to_owned),
        updated_at: updated,
        series: None,
        extra,
    })
}

/// Whether Atrium may change `e`, an event of `calendar`: it is not a
/// series' master (one occurrence is fine: Google keeps a change to it as
/// an exception), and the calendar's owner organises it (or Atrium, as the
/// service account `atrium`, made it).
pub fn is_editable(e: &Event, calendar: &str, atrium: Option<&str>) -> bool {
    let text = |k: &str| e.extra.get(k).and_then(Value::as_str);
    let master = is_recurring(e) && text("series").is_none();
    let ours = |who: Option<&str>| {
        who.is_some_and(|w| {
            w.eq_ignore_ascii_case(calendar) || atrium.is_some_and(|a| w.eq_ignore_ascii_case(a))
        })
    };
    !master && (text("organizer").is_none() || ours(text("organizer")) || ours(text("creator")))
}

/// Whether `e` repeats (a series or one of its occurrences).
pub fn is_recurring(e: &Event) -> bool {
    e.extra.get("recurring").and_then(Value::as_bool) == Some(true)
}

/// Google `start`/`end` objects. Timed events are written in `tz`.
pub fn time_json(
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    all_day: bool,
    tz: Tz,
) -> (Value, Value) {
    if all_day {
        let first = start.date_naive();
        let after = end.date_naive().max(first + chrono::TimeDelta::days(1));
        (
            json!({ "date": first.to_string() }),
            json!({ "date": after.to_string() }),
        )
    } else {
        let t = |x: DateTime<Utc>| json!({ "dateTime": x.with_timezone(&tz).to_rfc3339(), "timeZone": tz.name() });
        (t(start), t(end))
    }
}

/// The time zone a write uses: the client's if valid, else the calendar's.
pub fn zone(requested: Option<&str>, calendar: Tz) -> Tz {
    requested.and_then(|z| z.parse().ok()).unwrap_or(calendar)
}

/// The body of an event created from Atrium. Attendees are never sent:
/// Atrium does not invite anyone.
pub fn insert_body(d: &EventDraft, calendar_tz: Tz) -> Value {
    let tz = zone(d.timezone.as_deref(), calendar_tz);
    let (start, end) = time_json(d.start, d.end, d.all_day, tz);
    let mut body = json!({ "summary": d.title, "start": start, "end": end });
    if let Some(l) = &d.location {
        body["location"] = l.as_str().into();
    }
    if let Some(b) = &d.body {
        body["description"] = b.as_str().into();
    }
    if d.kind == Some(EventKind::TimeOff) && !d.all_day {
        body["eventType"] = "outOfOffice".into();
    }
    body
}

/// The fields of an `events.patch` for `p`.
pub fn patch_body(p: &EventPatch, calendar_tz: Tz) -> Value {
    let mut body = json!({});
    if let Some(t) = &p.title {
        body["summary"] = t.as_str().into();
    }
    if let Some(t) = &p.time {
        let tz = zone(p.timezone.as_deref(), calendar_tz);
        let (start, end) = time_json(t.start, t.end, t.all_day, tz);
        body["start"] = start;
        body["end"] = end;
    }
    if let Some(l) = &p.location {
        body["location"] = l.as_deref().unwrap_or("").into();
    }
    body
}

/// A Notion entry as an event in the projection calendar.
#[derive(Debug, Clone, PartialEq)]
pub struct Projected {
    pub id: String,
    /// The whole event, including the hash in its private properties.
    pub body: Value,
    /// Changes whenever anything Atrium writes changes.
    pub hash: String,
}

/// The private extended property naming the connection that wrote an
/// event (ADR 0039); events of the config's projection have none.
pub const CONNECTION: &str = "atrium_connection";

/// The id of a connection's copy of the entry with ref `source`. The
/// config's projection keeps [`projected_id`].
pub fn connection_id(connection: &str, source: &str) -> String {
    projected_id(&format!("{connection}|{source}"))
}

/// The footer of a one-way copy.
pub const ONE_WAY: &str = "Kept in sync by Atrium: edit this entry in Notion or in Atrium.";
/// The footer of a two-way copy.
pub const TWO_WAY: &str =
    "Kept in sync by Atrium: changes to the title, time or place here reach Notion.";

/// The projected copy of `e` (ref `source`), timed events in `tz`.
/// `details` are extra description lines (project, attendees' names).
pub fn project(e: &Event, source: &str, tz: Tz, details: &[String]) -> Projected {
    project_for(e, source, tz, details, None, ONE_WAY)
}

/// [`project`] for a connection (`connection`, None for the config's
/// projection), ending the description with `footer`.
pub fn project_for(
    e: &Event,
    source: &str,
    tz: Tz,
    details: &[String],
    connection: Option<&str>,
    footer: &str,
) -> Projected {
    let (start, end) = time_json(e.start, e.end, e.all_day, tz);
    let mut lines: Vec<String> = details.to_vec();
    if let Some(u) = &e.url {
        lines.push(format!("Notion: {u}"));
    }
    lines.push(footer.into());
    let mut body = json!({
        "summary": e.title,
        "start": start,
        "end": end,
        "description": lines.join("\n"),
        "transparency": if e.kind == Some(EventKind::Deadline) { "transparent" } else { "opaque" },
        "reminders": { "useDefault": true },
        "extendedProperties": { "private": { "atrium": "1", "atrium_source": source } },
    });
    if let Some(l) = &e.location {
        body["location"] = l.as_str().into();
    }
    if let Some(u) = e.url.as_deref().filter(|u| u.starts_with("https://")) {
        body["source"] = json!({ "title": "Notion", "url": u });
    }
    if let Some(c) = connection {
        body["extendedProperties"]["private"][CONNECTION] = c.into();
    }
    let hash = sha(&body.to_string())[..16].to_owned();
    body["extendedProperties"]["private"]["atrium_hash"] = hash.as_str().into();
    Projected {
        id: match connection {
            Some(c) => connection_id(c, source),
            None => projected_id(source),
        },
        body,
        hash,
    }
}

/// The source ref and hash of an event Atrium projected.
pub fn owned_source(v: &Value) -> Option<(String, Option<String>)> {
    let p = v.pointer("/extendedProperties/private")?;
    let source = p.get("atrium_source")?.as_str()?.to_owned();
    let hash = p
        .get("atrium_hash")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some((source, hash))
}

/// Whether the event in Google differs from what Atrium would write: it was
/// deleted, or its title, time, place or description were edited there.
pub fn drifted(google: &Value, body: &Value) -> bool {
    if google.get("status").and_then(Value::as_str) == Some("cancelled") {
        return true;
    }
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    let time = |v: &Value, k: &str| v.get(k).and_then(read_time);
    ["summary", "description", "location"]
        .iter()
        .any(|k| text(google, k) != text(body, k))
        || ["start", "end"]
            .iter()
            .any(|k| time(google, k) != time(body, k))
        || owned_source(google).map(|(_, h)| h) != owned_source(body).map(|(_, h)| h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container() -> ContainerRef {
        ContainerRef {
            connector: "google".into(),
            account: "personal".into(),
            container_id: "you@gmail.com".into(),
        }
    }

    fn t(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn reads_timed_all_day_and_skips_cancelled_events() {
        let me = |e: &str| (e == "you@gmail.com").then(|| "anton".to_owned());
        let timed = json!({
            "id": "e1", "status": "confirmed", "summary": "Dentist",
            "start": { "dateTime": "2026-11-12T10:00:00+01:00" },
            "end": { "dateTime": "2026-11-12T10:30:00+01:00" },
            "organizer": { "email": "you@gmail.com" },
            "attendees": [{ "email": "you@gmail.com" }, { "email": "sam@x.org" }, { "email": "room@r", "resource": true }],
            "htmlLink": "https://calendar.google.com/e1", "updated": "2026-11-01T08:00:00Z"
        });
        let e = to_event(&container(), &timed, &me).unwrap();
        assert_eq!(
            (e.start, e.end, e.all_day),
            (t("2026-11-12T09:00:00Z"), t("2026-11-12T09:30:00Z"), false)
        );
        assert_eq!(e.attendees, ["anton", "email:sam@x.org"]);
        assert_eq!(e.kind, Some(EventKind::Meeting));
        assert!(is_editable(&e, "you@gmail.com", None));

        let day = json!({
            "id": "e2", "summary": "Trip", "recurringEventId": "r",
            "start": { "date": "2026-12-24" }, "end": { "date": "2026-12-27" },
            "organizer": { "email": "you@gmail.com" }
        });
        let e = to_event(&container(), &day, &me).unwrap();
        assert!(e.all_day);
        assert_eq!(e.end, t("2026-12-27T00:00:00Z"));
        assert_eq!(e.kind, Some(EventKind::Other));
        assert!(is_recurring(&e));
        assert!(is_editable(&e, "you@gmail.com", None), "one occurrence");
        let series = json!({
            "id": "r", "summary": "Trip", "recurrence": ["RRULE:FREQ=YEARLY"],
            "start": { "date": "2026-12-24" }, "end": { "date": "2026-12-27" },
            "organizer": { "email": "you@gmail.com" }
        });
        let e = to_event(&container(), &series, &me).unwrap();
        assert!(!is_editable(&e, "you@gmail.com", None), "the whole series");

        let invite = json!({ "id": "e3", "start": { "date": "2026-12-24" }, "organizer": { "email": "boss@x.org" } });
        let e = to_event(&container(), &invite, &me).unwrap();
        assert!(!is_editable(&e, "you@gmail.com", None));
        // Made by Atrium's service account, whoever Google names as organizer.
        let made = json!({ "id": "e4", "start": { "date": "2026-12-24" },
            "organizer": { "email": "atrium@p.iam.gserviceaccount.com" },
            "creator": { "email": "atrium@p.iam.gserviceaccount.com" } });
        let e = to_event(&container(), &made, &me).unwrap();
        assert!(is_editable(
            &e,
            "you@gmail.com",
            Some("atrium@p.iam.gserviceaccount.com")
        ));
        assert!(!is_editable(&e, "you@gmail.com", None));
        assert_eq!(e.title, "(no title)");

        assert!(
            to_event(
                &container(),
                &json!({ "id": "x", "status": "cancelled", "start": { "date": "2026-01-01" } }),
                &me
            )
            .is_none()
        );
        assert!(to_event(&container(), &json!({ "id": "x", "eventType": "workingLocation", "start": { "date": "2026-01-01" } }), &me).is_none());
    }

    #[test]
    fn writes_bodies_in_the_right_zone_without_attendees() {
        let draft = EventDraft {
            title: "Lunch".into(),
            target: Some(container()),
            start: t("2026-11-12T12:00:00Z"),
            end: t("2026-11-12T13:00:00Z"),
            all_day: false,
            timezone: Some("Europe/Lisbon".into()),
            kind: None,
            project: None,
            attendees: vec!["sam".into()],
            location: Some("Cafe".into()),
            body: None,
        };
        let b = insert_body(&draft, chrono_tz::Europe::Amsterdam);
        assert_eq!(
            b["start"],
            json!({ "dateTime": "2026-11-12T12:00:00+00:00", "timeZone": "Europe/Lisbon" })
        );
        assert!(b.get("attendees").is_none());
        let p = patch_body(
            &EventPatch {
                time: Some(atrium_core::model::EventTime {
                    start: t("2026-12-24T00:00:00Z"),
                    end: t("2026-12-25T00:00:00Z"),
                    all_day: true,
                }),
                location: Some(None),
                ..EventPatch::default()
            },
            chrono_tz::Europe::Amsterdam,
        );
        assert_eq!(
            p,
            json!({ "start": { "date": "2026-12-24" }, "end": { "date": "2026-12-25" }, "location": "" })
        );
        assert!(
            created_id("k")
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='v').contains(&c))
        );
        assert_ne!(created_id("k"), created_id("l"));
    }

    #[test]
    fn projections_hash_their_body_and_detect_drift() {
        let e = Event {
            source: SourceRef {
                container: ContainerRef {
                    connector: "notion".into(),
                    account: "work".into(),
                    container_id: "cal".into(),
                },
                external_id: "p1".into(),
            },
            title: "Review".into(),
            start: t("2026-11-12T09:00:00Z"),
            end: t("2026-11-12T10:00:00Z"),
            all_day: false,
            kind: Some(EventKind::Meeting),
            project: Some("vopus".into()),
            attendees: vec![],
            location: None,
            url: Some("https://www.notion.so/p1".into()),
            updated_at: t("2026-11-01T00:00:00Z"),
            series: None,
            extra: Map::new(),
        };
        let a = project(
            &e,
            "notion:work:cal:p1",
            chrono_tz::Europe::Amsterdam,
            &["Project: VOPUS".into()],
        );
        assert_eq!(a.id, projected_id("notion:work:cal:p1"));
        assert_eq!(a.body["start"]["dateTime"], "2026-11-12T10:00:00+01:00");
        assert_eq!(
            owned_source(&a.body),
            Some(("notion:work:cal:p1".into(), Some(a.hash.clone())))
        );
        let mut moved = e.clone();
        moved.start = t("2026-11-12T09:30:00Z");
        let b = project(
            &moved,
            "notion:work:cal:p1",
            chrono_tz::Europe::Amsterdam,
            &["Project: VOPUS".into()],
        );
        assert_ne!(a.hash, b.hash);
        assert_eq!(a.id, b.id);

        // Google answers with UTC times and extra fields: no drift.
        let mut google = a.body.clone();
        google["start"] =
            json!({ "dateTime": "2026-11-12T09:00:00Z", "timeZone": "Europe/Amsterdam" });
        google["etag"] = "\"1\"".into();
        assert!(!drifted(&google, &a.body));
        google["summary"] = "Edited in Google".into();
        assert!(drifted(&google, &a.body));
        assert!(drifted(&json!({ "status": "cancelled" }), &a.body));
    }
}
