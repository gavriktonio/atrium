//! Recurring series (ADR 0039): a row of a Recurring events database, and
//! the occurrence pages it makes in a calendar.
//!
//! A series database has fixed property names, matched without regard to
//! case: the title, `When` (the first occurrence: a date or date range, or
//! a start and end time), `Repeat` (a select or text: Daily, Weekly, Every 2
//! weeks, ...), `Every` (a number), `On` (week days), `Until` (a date) and
//! `Rule` (an `RRULE`). `Atrium` is the text Atrium writes back. Every
//! other property with the same name and type as one in the calendar is
//! copied to each occurrence; relations only when both point at the same
//! database.
//!
//! An occurrence is described as named parts, each with the property
//! values that write it and a normal form to compare: `@title`, `@time`
//! and one per copied property. The hub keeps the normal forms it last
//! wrote (the base), so a part someone changed on one occurrence can be
//! told apart from one that is still as the series made it
//! ([`changed_parts`]).

use std::collections::BTreeMap;

use atrium_core::model::{ContainerRef, Event, EventPatch, EventTime, SourceRef};
use chrono::{DateTime, NaiveDate, NaiveTime, TimeDelta, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::{Map, Value, json};

use crate::api::{Page, PropertyKind, PropertyValue, plain_text, write};
use crate::engine::Directory;
use crate::engine::events::{DEFAULT_DURATION, EventMapper};
use crate::recurrence::{Rule, repeat_rule, weekday_name};
use crate::schema::{Schema, normalize_id, same_id};

pub const WHEN: &[&str] = &["when", "date"];
pub const REPEAT: &[&str] = &["repeat", "repeats"];
pub const EVERY: &[&str] = &["every", "interval"];
pub const ON: &[&str] = &["on", "days", "on days"];
pub const UNTIL: &[&str] = &["until", "end date", "ends", "repeat until"];
pub const RULE: &[&str] = &["rule", "rrule"];
/// The rich-text property Atrium writes its view of a row into.
pub const STATUS: &[&str] = &["atrium"];

/// The part key of an occurrence's title.
pub const TITLE: &str = "@title";
/// The part key of an occurrence's date and time.
pub const TIME: &str = "@time";

/// Normal forms of an occurrence's parts, by part key.
pub type Parts = BTreeMap<String, Value>;

/// The property in `schema` named one of `names` (lower-case), if any.
pub fn find<'a>(schema: &'a Schema, names: &[&str]) -> Option<&'a str> {
    schema
        .properties
        .iter()
        .find(|p| names.contains(&p.name.to_lowercase().as_str()))
        .map(|p| p.name.as_str())
}

/// The value of the property named one of `names` on `page`.
pub fn value<'a>(page: &'a Page, schema: &Schema, names: &[&str]) -> Option<&'a PropertyValue> {
    page.properties.get(find(schema, names)?)
}

/// Plain text of a text, select, URL or similar value; empty when unset.
pub fn text(v: Option<&PropertyValue>) -> String {
    match v {
        Some(PropertyValue::Title(t) | PropertyValue::RichText(t)) => plain_text(t),
        Some(PropertyValue::Select(Some(o)) | PropertyValue::Status(Some(o))) => o.name.clone(),
        Some(
            PropertyValue::Url(Some(s))
            | PropertyValue::Email(Some(s))
            | PropertyValue::PhoneNumber(Some(s)),
        ) => s.clone(),
        Some(PropertyValue::Number(Some(n))) => n.to_string(),
        Some(PropertyValue::MultiSelect(os)) => os
            .iter()
            .map(|o| o.name.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        _ => String::new(),
    }
    .trim()
    .to_owned()
}

/// When a series' occurrences happen within their day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeriesTime {
    /// From a local time, for a length.
    At { start: NaiveTime, length: TimeDelta },
    /// All day, for this many days.
    AllDay { days: u32 },
}

/// A series, read from its row.
#[derive(Debug, Clone)]
pub struct Series {
    pub source: SourceRef,
    pub title: String,
    pub url: Option<String>,
    /// The first occurrence's date.
    pub first: NaiveDate,
    pub time: SeriesTime,
    pub rule: Rule,
    /// Copied properties: name → (the value that writes it, normal form).
    pub copied: BTreeMap<String, (Value, Value)>,
    /// The database's `Atrium` property and its text now, if it has one.
    pub status: Option<(String, String)>,
}

/// A row that is not a usable series, and why.
#[derive(Debug, Clone)]
pub struct Unusable {
    pub source: SourceRef,
    pub title: String,
    pub status: Option<(String, String)>,
    pub problem: String,
}

/// Reads one row of the series database `container` (schema `schema`),
/// whose occurrences go to the calendar `mapper` writes, in `tz`.
pub fn read(
    page: &Page,
    container: &ContainerRef,
    schema: &Schema,
    mapper: &EventMapper,
) -> Result<Series, Box<Unusable>> {
    let source = SourceRef {
        container: container.clone(),
        external_id: normalize_id(&page.id),
    };
    let title = page.title();
    let status = find(schema, STATUS).map(|p| (p.to_owned(), text(value(page, schema, STATUS))));
    let fail = |problem: String| {
        Box::new(Unusable {
            source: source.clone(),
            title: title.clone(),
            status: status.clone(),
            problem,
        })
    };
    if title.trim().is_empty() {
        return Err(fail("Give the series a title.".into()));
    }
    let tz = mapper.timezone();
    let when = match value(page, schema, WHEN) {
        Some(PropertyValue::Date(Some(d))) => d.clone(),
        Some(PropertyValue::Date(None)) | None if find(schema, WHEN).is_some() => {
            return Err(fail(
                "Set When: the first occurrence's date and time.".into(),
            ));
        }
        _ => return Err(fail("The database needs a When date property.".into())),
    };
    let point = |s: &str, zone: Option<&str>| -> Option<Result<chrono::NaiveDateTime, NaiveDate>> {
        if s.len() <= 10 {
            return NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d")
                .ok()
                .map(Err);
        }
        if let Ok(t) = DateTime::parse_from_rfc3339(s) {
            return Some(Ok(t.with_timezone(&tz).naive_local()));
        }
        let local = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
            .or_else(|_| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M"))
            .ok()?;
        match zone.and_then(|z| z.parse::<Tz>().ok()) {
            Some(z) if z != tz => {
                let at = z.from_local_datetime(&local).earliest()?;
                Some(Ok(at.with_timezone(&tz).naive_local()))
            }
            _ => Some(Ok(local)),
        }
    };
    let zone = when.time_zone.as_deref();
    let start = point(&when.start, zone)
        .ok_or_else(|| fail("When has a date Atrium cannot read.".into()))?;
    let end = when.end.as_deref().and_then(|e| point(e, zone));
    let (first, time) = match (start, end) {
        (Ok(s), Some(Ok(e))) if e > s => (
            s.date(),
            SeriesTime::At {
                start: s.time(),
                length: e - s,
            },
        ),
        (Ok(s), _) => (
            s.date(),
            SeriesTime::At {
                start: s.time(),
                length: DEFAULT_DURATION,
            },
        ),
        (Err(d), Some(Err(e))) if e >= d => (
            d,
            SeriesTime::AllDay {
                days: (e - d).num_days() as u32 + 1,
            },
        ),
        (Err(d), _) => (d, SeriesTime::AllDay { days: 1 }),
    };
    if let SeriesTime::At { length, .. } = time
        && length > TimeDelta::days(14)
    {
        return Err(fail("An occurrence can last at most 14 days.".into()));
    }

    let rule_text = text(value(page, schema, RULE));
    let mut rule = if !rule_text.is_empty() {
        Rule::parse(&rule_text).map_err(|e| fail(format!("Rule: {e}.")))?
    } else {
        let repeat = text(value(page, schema, REPEAT));
        if repeat.is_empty() {
            return Err(fail(
                "Set Repeat (Daily, Weekly, Every 2 weeks, Monthly, ...) or a Rule.".into(),
            ));
        }
        let mut r = repeat_rule(&repeat, first).map_err(|e| fail(format!("{e}.")))?;
        if let Some(PropertyValue::Number(Some(n))) = value(page, schema, EVERY) {
            if *n < 1.0 || *n > 1000.0 || n.fract() != 0.0 {
                return Err(fail("Every must be a whole number from 1.".into()));
            }
            r.interval = *n as u32;
        }
        let days: Vec<String> = match value(page, schema, ON) {
            Some(PropertyValue::MultiSelect(os)) => os.iter().map(|o| o.name.clone()).collect(),
            Some(v) => text(Some(v))
                .split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect(),
            None => Vec::new(),
        };
        if !days.is_empty() {
            let mut by_day = Vec::new();
            for d in &days {
                let w =
                    weekday_name(d).ok_or_else(|| fail(format!("On: {d:?} is not a week day.")))?;
                by_day.push((None, w));
            }
            if r.freq == crate::recurrence::Freq::Monthly
                || r.freq == crate::recurrence::Freq::Yearly
            {
                return Err(fail("On works with daily and weekly series.".into()));
            }
            r.by_day = by_day;
        }
        r
    };
    if let Some(PropertyValue::Date(Some(u))) = value(page, schema, UNTIL) {
        let until = crate::api::parse_date_prefix(&u.start)
            .ok_or_else(|| fail("Until has a date Atrium cannot read.".into()))?;
        rule.until = Some(rule.until.map_or(until, |r| r.min(until)));
    }

    Ok(Series {
        copied: copied(page, schema, mapper),
        source,
        title,
        url: page.url.clone(),
        first,
        time,
        rule,
        status,
    })
}

/// The properties of a series row that its occurrences copy.
fn copied(page: &Page, schema: &Schema, mapper: &EventMapper) -> BTreeMap<String, (Value, Value)> {
    let calendar = mapper.schema();
    let skip = |name: &str| {
        let lower = name.to_lowercase();
        [WHEN, REPEAT, EVERY, ON, UNTIL, RULE, STATUS]
            .iter()
            .any(|names| names.contains(&lower.as_str()))
            || crate::connector::DEFAULT_KEY_PROPERTIES.contains(&lower.as_str())
            || mapper.series_property() == Some(name)
            || mapper.date_properties().contains(&name)
    };
    let mut out = BTreeMap::new();
    for p in &schema.properties {
        if skip(&p.name) || matches!(p.kind, PropertyKind::Title) || p.kind.is_read_only() {
            continue;
        }
        let Some(target) = calendar.get(&p.name) else {
            continue;
        };
        if target.kind.type_name() != p.kind.type_name() || target.kind.is_read_only() {
            continue;
        }
        if let (
            PropertyKind::Relation {
                data_source_id: a, ..
            },
            PropertyKind::Relation {
                data_source_id: b, ..
            },
        ) = (&p.kind, &target.kind)
            && !matches!((a, b), (Some(a), Some(b)) if same_id(a, b))
        {
            continue;
        }
        let Some(v) = page.properties.get(&p.name) else {
            continue;
        };
        if let Some(w) = write_value(v) {
            out.insert(p.name.clone(), (w, normal(v)));
        }
    }
    out
}

/// The value that writes `v` into a property of the same type; None for
/// types that are not copied (files, computed values).
pub fn write_value(v: &PropertyValue) -> Option<Value> {
    use PropertyValue as P;
    Some(match v {
        P::RichText(t) => json!({ "rich_text": write::rich_text(&plain_text(t)) }),
        P::Number(n) => json!({ "number": n }),
        P::Select(o) => json!({ "select": o.as_ref().map(|o| json!({ "name": o.name })) }),
        P::MultiSelect(os) => {
            json!({ "multi_select": os.iter().map(|o| json!({ "name": o.name })).collect::<Vec<_>>() })
        }
        P::Status(Some(o)) => json!({ "status": { "name": o.name } }),
        P::Date(d) => {
            json!({ "date": d.as_ref().map(|d| json!({ "start": d.start, "end": d.end, "time_zone": d.time_zone })) })
        }
        P::People(us) => {
            json!({ "people": us.iter().map(|u| json!({ "id": u.id })).collect::<Vec<_>>() })
        }
        P::Relation { ids, .. } => {
            json!({ "relation": ids.iter().map(|id| json!({ "id": id })).collect::<Vec<_>>() })
        }
        P::Checkbox(b) => json!({ "checkbox": b }),
        P::Url(s) => json!({ "url": s }),
        P::Email(s) => json!({ "email": s }),
        P::PhoneNumber(s) => json!({ "phone_number": s }),
        _ => return None,
    })
}

/// A value's normal form for comparing: its simple form, with lists sorted
/// and ids normalised.
pub fn normal(v: &PropertyValue) -> Value {
    match v {
        PropertyValue::People(us) => {
            let mut ids: Vec<String> = us.iter().map(|u| normalize_id(&u.id)).collect();
            ids.sort();
            json!(ids)
        }
        PropertyValue::Relation { ids, .. } => {
            let mut ids: Vec<String> = ids.iter().map(|i| normalize_id(i)).collect();
            ids.sort();
            json!(ids)
        }
        PropertyValue::MultiSelect(os) => {
            let mut names: Vec<&str> = os.iter().map(|o| o.name.as_str()).collect();
            names.sort();
            json!(names)
        }
        PropertyValue::Title(t) | PropertyValue::RichText(t) => json!(plain_text(t).trim()),
        other => other.simplify(),
    }
}

/// The normal form of an entry's time.
fn time_normal(t: &EventTime) -> Value {
    json!({
        "start": t.start.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "end": t.end.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "all_day": t.all_day,
    })
}

/// One occurrence as the series wants it.
#[derive(Debug, Clone, PartialEq)]
pub struct Occurrence {
    pub time: EventTime,
    /// Each part's property values, by part key.
    pub writes: BTreeMap<String, Map<String, Value>>,
    /// Each part's normal form.
    pub parts: Parts,
}

impl Occurrence {
    /// Every part's properties, for a new page.
    pub fn properties(&self) -> Map<String, Value> {
        self.writes.values().flat_map(|m| m.clone()).collect()
    }
}

impl Series {
    /// The occurrence dates in `from..=to`.
    pub fn days(&self, from: NaiveDate, to: NaiveDate) -> Vec<NaiveDate> {
        self.rule.dates(self.first, from, to)
    }

    /// When the occurrence on `day` happens, in `tz`.
    pub fn time_on(&self, day: NaiveDate, tz: Tz) -> Option<EventTime> {
        Some(match self.time {
            SeriesTime::At { start, length } => {
                let local = day.and_time(start);
                let at = tz
                    .from_local_datetime(&local)
                    .earliest()
                    // In a DST gap, the hour after.
                    .or_else(|| {
                        tz.from_local_datetime(&(local + TimeDelta::hours(1)))
                            .earliest()
                    })?
                    .with_timezone(&Utc);
                EventTime {
                    start: at,
                    end: at + length,
                    all_day: false,
                }
            }
            SeriesTime::AllDay { days } => {
                let midnight = |d: NaiveDate| d.and_hms_opt(0, 0, 0).expect("midnight").and_utc();
                EventTime {
                    start: midnight(day),
                    end: midnight(day + TimeDelta::days(i64::from(days))),
                    all_day: true,
                }
            }
        })
    }

    /// The occurrence on `day`, written by `mapper` (the calendar's).
    pub fn occurrence(
        &self,
        day: NaiveDate,
        mapper: &EventMapper,
        dir: &Directory,
    ) -> atrium_core::Result<Occurrence> {
        let time = self.time_on(day, mapper.timezone()).ok_or_else(|| {
            atrium_core::Error::Mapping(format!("{day} has no such time in the calendar's zone"))
        })?;
        let mut writes = BTreeMap::new();
        let mut parts = Parts::new();
        let title = mapper.patch_properties(
            &EventPatch {
                title: Some(self.title.clone()),
                ..EventPatch::default()
            },
            dir,
        )?;
        writes.insert(TITLE.to_owned(), title);
        parts.insert(TITLE.to_owned(), json!(self.title.trim()));
        let when = mapper.patch_properties(
            &EventPatch {
                time: Some(time),
                ..EventPatch::default()
            },
            dir,
        )?;
        writes.insert(TIME.to_owned(), when);
        parts.insert(TIME.to_owned(), time_normal(&time));
        for (name, (w, n)) in &self.copied {
            let mut m = Map::new();
            m.insert(name.clone(), w.clone());
            writes.insert(name.clone(), m);
            parts.insert(name.clone(), n.clone());
        }
        if let Some(rel) = mapper.series_property() {
            let mut link = Map::new();
            link.insert(
                rel.to_owned(),
                json!({ "relation": [{ "id": self.source.external_id }] }),
            );
            writes.insert("@series".to_owned(), link);
        }
        Ok(Occurrence {
            time,
            writes,
            parts,
        })
    }
}

/// The normal forms of an occurrence page's parts now: `event` is the
/// page read by the calendar's mapper, `names` the copied properties.
pub fn parts_of(page: &Page, event: &Event, names: impl IntoIterator<Item = String>) -> Parts {
    let mut parts = Parts::new();
    parts.insert(TITLE.to_owned(), json!(event.title.trim()));
    parts.insert(
        TIME.to_owned(),
        time_normal(&EventTime {
            start: event.start,
            end: event.end,
            all_day: event.all_day,
        }),
    );
    for name in names {
        if name.starts_with('@') {
            continue;
        }
        let v = page.properties.get(&name).map_or(Value::Null, normal);
        parts.insert(name, v);
    }
    parts
}

/// What to write to bring an occurrence (`current`) to what the series
/// wants (`wanted`), leaving parts someone changed by hand: a part is
/// written when it differs and still has the value Atrium last wrote
/// (`base`), or Atrium never wrote it. Returns the parts to write and the
/// new base.
pub fn changed_parts(base: &Parts, current: &Parts, wanted: &Parts) -> (Vec<String>, Parts) {
    let mut write = Vec::new();
    let mut next = Parts::new();
    for (k, want) in wanted {
        let now = current.get(k).unwrap_or(&Value::Null);
        if now == want {
            next.insert(k.clone(), want.clone());
        } else if base.get(k).is_none_or(|b| b == now) {
            write.push(k.clone());
            next.insert(k.clone(), want.clone());
        } else if let Some(b) = base.get(k) {
            next.insert(k.clone(), b.clone());
        }
    }
    (write, next)
}

/// Whether an occurrence is still exactly as Atrium last wrote it.
pub fn untouched(base: &Parts, current: &Parts) -> bool {
    base.iter()
        .all(|(k, b)| current.get(k).unwrap_or(&Value::Null) == b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hand_changes_survive_series_changes() {
        let p = |pairs: &[(&str, &str)]| -> Parts {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), json!(v)))
                .collect()
        };
        let base = p(&[("@title", "Tech"), ("@time", "13:30"), ("Type", "Meeting")]);
        // Someone moved this week's to 14:00.
        let current = p(&[("@title", "Tech"), ("@time", "14:00"), ("Type", "Meeting")]);
        // The series is renamed and moved to 13:00.
        let wanted = p(&[
            ("@title", "Tech sync"),
            ("@time", "13:00"),
            ("Type", "Meeting"),
        ]);
        let (write, next) = changed_parts(&base, &current, &wanted);
        assert_eq!(write, ["@title"]);
        assert_eq!(
            next["@time"],
            json!("13:30"),
            "the hand change stays detached"
        );
        assert_eq!(next["@title"], json!("Tech sync"));
        assert!(!untouched(&base, &current));
        assert!(untouched(&base, &base));
        // A part Atrium never wrote is written.
        let wanted = p(&[
            ("@title", "Tech"),
            ("@time", "13:30"),
            ("Type", "Meeting"),
            ("Room", "A"),
        ]);
        assert_eq!(changed_parts(&base, &base, &wanted).0, ["Room"]);
    }
}
