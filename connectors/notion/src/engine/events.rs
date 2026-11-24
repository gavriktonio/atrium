//! [`EventMapper`]: applies an `entity: events` mapping to one calendar
//! data source, in both directions: Notion page → canonical [`Event`], and
//! [`EventDraft`]/[`EventPatch`] → Notion property payloads (ADR 0016).
//!
//! Times:
//! - A date property holds a date, a date range or datetimes. A datetime
//!   with an offset is exact. One without an offset (Notion sends that when
//!   the value has a `time_zone`) is read in that zone, else in the
//!   calendar's zone (the mapping's `timezone`, else the hub's).
//! - Times are written as local times in the calendar's zone with its
//!   `time_zone`, so the calendar keeps its zone whatever the client's is.
//! - A timed entry without an end lasts [`DEFAULT_DURATION`]; a date
//!   without an end is one day. Notion's date ranges end on their last day
//!   (inclusive); canonical all-day entries end the midnight after it.
//! - A page whose date is empty is not a calendar entry ([`EventMapper::to_event`]
//!   answers None).
//!
//! Kinds, projects, attendees and locations follow the task mapping rules
//! (value maps both ways, people through the directory). Without a value
//! map, kinds are inferred from option names ([`infer_kind`]); an option
//! that maps to nothing reads as `other`.

use atrium_core::model::{Event, EventDraft, EventKind, EventPatch, EventTime};
use chrono::{DateTime, NaiveDateTime, TimeDelta, TimeZone, Utc};
use chrono_tz::Tz;

use super::*;
use crate::api::DateValue;

/// How long a timed entry without an end lasts.
pub const DEFAULT_DURATION: TimeDelta = TimeDelta::hours(1);

/// Guesses an entry's kind from an option name (`Meeting`, `Holiday`, ...).
pub fn infer_kind(option: &str) -> Option<EventKind> {
    let o = option.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| o.contains(w));
    if has(&[
        "holiday",
        "vacation",
        "leave",
        "ooo",
        "out of office",
        "sick",
        "pto",
        "day off",
        "time off",
    ]) {
        Some(EventKind::TimeOff)
    } else if has(&["deadline", "due"]) {
        Some(EventKind::Deadline)
    } else if has(&[
        "meeting",
        "call",
        "sync",
        "standup",
        "stand-up",
        "1:1",
        "review",
        "interview",
        "workshop",
        "demo",
        "retro",
    ]) {
        Some(EventKind::Meeting)
    } else {
        None
    }
}

/// A point in time as a date property holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Point {
    Day(NaiveDate),
    At(DateTime<Utc>),
}

fn midnight(d: NaiveDate) -> DateTime<Utc> {
    d.and_hms_opt(0, 0, 0).expect("midnight exists").and_utc()
}

/// `local` in `tz`; in a DST gap, the hour after.
fn from_local(tz: Tz, local: NaiveDateTime) -> Option<DateTime<Utc>> {
    tz.from_local_datetime(&local)
        .earliest()
        .or_else(|| {
            tz.from_local_datetime(&(local + TimeDelta::hours(1)))
                .earliest()
        })
        .map(|t| t.with_timezone(&Utc))
}

fn parse_point(s: &str, zone: Option<&str>, tz: Tz) -> Option<Point> {
    if s.len() <= 10 {
        return crate::api::parse_date_prefix(s).map(Point::Day);
    }
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Some(Point::At(t.with_timezone(&Utc)));
    }
    let local = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M"))
        .ok()?;
    let zone = zone.and_then(|z| z.parse::<Tz>().ok()).unwrap_or(tz);
    from_local(zone, local).map(Point::At)
}

/// The date value of a date, date formula or date rollup.
fn date_value(v: &PropertyValue) -> Option<DateValue> {
    match v {
        PropertyValue::Date(Some(d)) | PropertyValue::Formula(FormulaValue::Date(Some(d))) => {
            Some(d.clone())
        }
        PropertyValue::Rollup(r) => r
            .get("date")
            .filter(|d| !d.is_null())
            .and_then(|d| serde_json::from_value(d.clone()).ok()),
        _ => None,
    }
}

/// The value that empties a property.
fn clear_value(b: &Bound) -> Result<Value> {
    Ok(match &b.schema.kind {
        PropertyKind::Relation { .. } => json!({ "relation": [] }),
        PropertyKind::Select { .. } => json!({ "select": null }),
        PropertyKind::MultiSelect { .. } => json!({ "multi_select": [] }),
        PropertyKind::People => json!({ "people": [] }),
        PropertyKind::RichText => json!({ "rich_text": [] }),
        PropertyKind::Url => json!({ "url": null }),
        other => return Err(b.err(format!("cannot clear a {} property", other.type_name()))),
    })
}

/// The mapping engine for one calendar data source.
#[derive(Debug, Clone)]
pub struct EventMapper {
    container: ContainerRef,
    schema: Schema,
    tz: Tz,
    title: Option<Bound>,
    when: Bound,
    end: Option<Bound>,
    kind: Option<Bound>,
    project: Option<Bound>,
    attendees: Option<Bound>,
    location: Option<Bound>,
    /// The relation to a series database and that database's id.
    series: Option<(String, String)>,
    passthrough: Vec<String>,
    warnings: Vec<String>,
}

impl EventMapper {
    /// Binds `mapping` to `schema`. `default_tz` is used when the mapping
    /// names no `timezone`. Fails if `when` is not mapped, a mapped
    /// property is missing or has an incompatible type, or a value maps to
    /// an unknown kind.
    pub fn new(
        container: ContainerRef,
        mapping: &Mapping,
        schema: Schema,
        default_tz: Tz,
    ) -> Result<Self> {
        let tz = match &mapping.timezone {
            Some(z) => z
                .parse::<Tz>()
                .map_err(|_| Error::Mapping(format!("unknown time zone {z:?}")))?,
            None => default_tz,
        };
        let mut warnings = Vec::new();
        let mut bind = |field: &'static str, fm: &Option<FieldMapping>| -> Result<Option<Bound>> {
            let Some(fm) = fm else { return Ok(None) };
            let prop = schema.get(&fm.property).ok_or_else(|| {
                Error::Mapping(format!(
                    "{field}: property {:?} not found in data source {:?}",
                    fm.property, schema.name
                ))
            })?;
            if !kind_allowed(field, &prop.kind) {
                return Err(Error::Mapping(format!(
                    "{field}: property {:?} has type {}, which cannot hold a {field}",
                    fm.property,
                    prop.kind.type_name()
                )));
            }
            for (source, canon) in &fm.values {
                if field == "kind" && canonical::<EventKind>(canon).is_none() {
                    return Err(Error::Mapping(format!(
                        "kind: {canon:?} is not one of meeting, time_off, deadline, other"
                    )));
                }
                let options = prop.kind.option_names();
                if !options.is_empty() && !options.contains(&source.as_str()) {
                    warnings.push(format!(
                        "{field}: {source:?} is not an option of {:?}",
                        fm.property
                    ));
                }
            }
            Ok(Some(Bound {
                field,
                mapping: fm.clone(),
                schema: prop.clone(),
            }))
        };
        let f = &mapping.fields;
        for (name, set) in [
            ("status", f.status.is_some()),
            ("priority", f.priority.is_some()),
            ("due", f.due.is_some()),
            ("assignee", f.assignee.is_some()),
        ] {
            if set {
                return Err(Error::Mapping(format!(
                    "{name} is a task field; an events mapping uses when, end, kind, project, attendees and location"
                )));
            }
        }
        let mut title = bind("title", &f.title)?;
        let when = bind("when", &f.when)?.ok_or_else(|| {
            Error::Mapping(format!(
                "an events mapping needs `when` (data source {:?})",
                schema.name
            ))
        })?;
        let end = bind("end", &f.end)?;
        let kind = bind("kind", &f.kind)?;
        let project = bind("project", &f.project)?;
        let attendees = bind("attendees", &f.attendees)?;
        let location = bind("location", &f.location)?;
        if title.is_none() {
            title = schema.title_property().map(|p| Bound {
                field: "title",
                mapping: FieldMapping {
                    property: p.name.clone(),
                    values: Default::default(),
                    relation: None,
                    people: false,
                },
                schema: p.clone(),
            });
        }
        for p in &mapping.passthrough {
            if schema.get(p).is_none() {
                warnings.push(format!("passthrough: property {p:?} not found"));
            }
        }
        Ok(Self {
            container,
            tz,
            title,
            when,
            end,
            kind,
            project,
            attendees,
            location,
            series: None,
            passthrough: mapping.passthrough.clone(),
            warnings,
            schema,
        })
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    pub fn container(&self) -> &ContainerRef {
        &self.container
    }

    /// The calendar's time zone.
    pub fn timezone(&self) -> Tz {
        self.tz
    }

    fn account(&self) -> &str {
        &self.container.account
    }

    /// Whether entries can be created and moved here: the title and the
    /// date are plain properties (not formulas or rollups).
    pub fn can_write(&self) -> bool {
        let plain_date = |b: &Bound| matches!(b.schema.kind, PropertyKind::Date);
        self.title.as_ref().is_some_and(|b| b.writable().is_ok())
            && plain_date(&self.when)
            && self.end.as_ref().is_none_or(plain_date)
    }

    /// The people property attendees are read from, when they are mapped
    /// to one (the registry reads guests' names from it).
    pub fn attendee_people_property(&self) -> Option<&str> {
        self.attendees
            .as_ref()
            .filter(|b| matches!(b.schema.kind, PropertyKind::People))
            .map(Bound::name)
    }

    /// The optional fields entries here can have and that can be written:
    /// `kind`, `project`, `attendees`, `location`.
    pub fn fields(&self) -> Vec<&'static str> {
        let ok = |b: &Option<Bound>| b.as_ref().is_some_and(|b| b.writable().is_ok());
        let mut out = Vec::new();
        for (name, b) in [
            ("kind", &self.kind),
            ("project", &self.project),
            ("attendees", &self.attendees),
            ("location", &self.location),
        ] {
            if ok(b) {
                out.push(name);
            }
        }
        out
    }

    // ---- read ----

    /// The page as a calendar entry; None when its date is empty.
    pub fn to_event(&self, page: &Page, dir: &Directory) -> Result<Option<Event>> {
        let Some(when) =
            bound_value(&Some(self.when.clone()), page).and_then(|(_, v)| date_value(v))
        else {
            return Ok(None);
        };
        let Some(start) = parse_point(&when.start, when.time_zone.as_deref(), self.tz) else {
            return Ok(None);
        };
        let end_value = when
            .end
            .clone()
            .map(|e| (e, when.time_zone.clone()))
            .or_else(|| {
                bound_value(&self.end, page)
                    .and_then(|(_, v)| date_value(v))
                    .map(|d| (d.start, d.time_zone))
            });
        let end = end_value.and_then(|(e, z)| parse_point(&e, z.as_deref(), self.tz));
        let (start, end, all_day) = match start {
            Point::Day(first) => {
                let last = match end {
                    Some(Point::Day(d)) => d,
                    Some(Point::At(t)) => t.with_timezone(&self.tz).date_naive(),
                    None => first,
                }
                .max(first);
                (midnight(first), midnight(last + TimeDelta::days(1)), true)
            }
            Point::At(t) => {
                let e = match end {
                    Some(Point::At(e)) if e > t => e,
                    Some(Point::Day(d)) => {
                        let local = (d + TimeDelta::days(1)).and_hms_opt(0, 0, 0);
                        local
                            .and_then(|l| from_local(self.tz, l))
                            .filter(|e| *e > t)
                            .unwrap_or(t + DEFAULT_DURATION)
                    }
                    _ => t + DEFAULT_DURATION,
                };
                (t, e, false)
            }
        };

        let mut extra = Map::new();
        let mut keep = |b: &Bound, v: &PropertyValue| {
            if !is_empty(v) {
                let raw = page
                    .raw_properties
                    .get(b.name())
                    .cloned()
                    .unwrap_or_else(|| v.simplify());
                extra.insert(b.name().to_owned(), raw);
            }
        };
        let get = |b| bound_value(b, page);

        let title = match get(&self.title) {
            Some((_, PropertyValue::Formula(FormulaValue::String(s)))) => {
                s.clone().unwrap_or_default()
            }
            Some((_, v)) => match v.simplify() {
                Value::String(s) => s,
                _ => String::new(),
            },
            None => page.title(),
        };
        let kind = get(&self.kind).and_then(|(b, v)| {
            let names = option_names(v);
            if names.is_empty() {
                return None;
            }
            let r = names.iter().find_map(|n| {
                if b.mapping.values.is_empty() {
                    infer_kind(n)
                } else {
                    b.mapping.values.get(n).and_then(|c| canonical(c))
                }
            });
            if r.is_none() || multi_valued(v) {
                keep(b, v);
            }
            Some(r.unwrap_or(EventKind::Other))
        });
        let project = match get(&self.project) {
            Some((b, v)) if !is_empty(v) => {
                let r = read_project(self.account(), b, v, dir);
                if r.is_none() || multi_valued(v) || v.is_lossy() {
                    keep(b, v);
                }
                r
            }
            _ => dir
                .sole_project_for_calendar(&self.container)
                .map(|p| p.id.clone()),
        };
        let attendees = get(&self.attendees)
            .map(|(b, v)| {
                let (ids, unresolved) = read_people(self.account(), b, v, dir);
                if unresolved || v.is_lossy() {
                    keep(b, v);
                }
                ids
            })
            .unwrap_or_default();
        let location = get(&self.location).and_then(|(_, v)| match v {
            PropertyValue::Url(u) => u.clone().filter(|u| !u.is_empty()),
            other => {
                let names = option_names(other);
                (!names.is_empty()).then(|| names.join(", "))
            }
        });
        for name in &self.passthrough {
            if extra.contains_key(name) {
                continue;
            }
            if let Some(v) = page.properties.get(name) {
                let value = match page.raw_properties.get(name) {
                    Some(raw) if v.is_lossy() => raw.clone(),
                    _ => v.simplify(),
                };
                extra.insert(name.clone(), value);
            }
        }
        Ok(Some(Event {
            source: SourceRef {
                container: self.container.clone(),
                external_id: normalize_id(&page.id),
            },
            title,
            start,
            end,
            all_day,
            kind,
            project,
            attendees,
            location,
            url: page.url.clone(),
            updated_at: page.last_edited_time,
            series: self.series_of(page),
            extra,
        }))
    }

    /// Links entries to the series database `data_source_id` (ADR 0039)
    /// through the calendar's relation to it, if it has one.
    pub fn link_series(&mut self, data_source_id: &str) {
        self.series = self
            .schema
            .properties
            .iter()
            .find(|p| match &p.kind {
                PropertyKind::Relation {
                    data_source_id: Some(ds),
                    ..
                } => same_id(ds, data_source_id),
                _ => false,
            })
            .map(|p| (p.name.clone(), normalize_id(data_source_id)));
    }

    /// The date properties the entry's time is written to.
    pub fn date_properties(&self) -> Vec<&str> {
        let mut out = vec![self.when.name()];
        out.extend(self.end.as_ref().map(|b| b.name()));
        out
    }

    /// The relation property that links an entry to its series, if any.
    pub fn series_property(&self) -> Option<&str> {
        self.series.as_ref().map(|(name, _)| name.as_str())
    }

    /// The ref of the series `page` is an occurrence of.
    fn series_of(&self, page: &Page) -> Option<String> {
        let (name, ds) = self.series.as_ref()?;
        match page.properties.get(name)? {
            PropertyValue::Relation { ids, .. } => ids.first().map(|id| {
                format!(
                    "{CONNECTOR_ID}:{}:{ds}:{}",
                    self.container.account,
                    normalize_id(id)
                )
            }),
            _ => None,
        }
    }

    // ---- write ----

    /// Properties for `POST /v1/pages` from a draft.
    pub fn draft_properties(
        &self,
        draft: &EventDraft,
        dir: &Directory,
    ) -> Result<Map<String, Value>> {
        let mut props = Map::new();
        self.put_title(&mut props, &draft.title)?;
        self.put_time(
            &mut props,
            &EventTime {
                start: draft.start,
                end: draft.end,
                all_day: draft.all_day,
            },
        )?;
        if let Some(k) = draft.kind {
            self.put_kind(&mut props, k)?;
        }
        if let Some(p) = &draft.project {
            self.put_project(&mut props, Some(p), dir)?;
        }
        if !draft.attendees.is_empty() {
            self.put_attendees(&mut props, &draft.attendees, dir)?;
        }
        if let Some(l) = &draft.location {
            self.put_location(&mut props, Some(l))?;
        }
        Ok(props)
    }

    /// Properties for `PATCH /v1/pages/{id}`: only the fields set in `patch`.
    pub fn patch_properties(
        &self,
        patch: &EventPatch,
        dir: &Directory,
    ) -> Result<Map<String, Value>> {
        let mut props = Map::new();
        if let Some(t) = &patch.title {
            self.put_title(&mut props, t)?;
        }
        if let Some(t) = &patch.time {
            self.put_time(&mut props, t)?;
        }
        if let Some(k) = patch.kind {
            self.put_kind(&mut props, k)?;
        }
        if let Some(p) = &patch.project {
            self.put_project(&mut props, p.as_deref(), dir)?;
        }
        if let Some(a) = &patch.attendees {
            self.put_attendees(&mut props, a, dir)?;
        }
        if let Some(l) = &patch.location {
            self.put_location(&mut props, l.as_deref())?;
        }
        Ok(props)
    }

    fn required<'a>(&self, b: &'a Option<Bound>, field: &str) -> Result<&'a Bound> {
        let b = b.as_ref().ok_or_else(|| {
            Error::Mapping(format!(
                "{field} is not mapped for calendar {:?}",
                self.schema.name
            ))
        })?;
        b.writable()?;
        Ok(b)
    }

    fn put_title(&self, props: &mut Map<String, Value>, title: &str) -> Result<()> {
        let b = self
            .title
            .as_ref()
            .ok_or_else(|| Error::Mapping("data source has no title property".into()))?;
        b.writable()?;
        props.insert(b.name().to_owned(), b.encode_option(title)?);
        Ok(())
    }

    fn local(&self, t: DateTime<Utc>) -> String {
        t.with_timezone(&self.tz)
            .naive_local()
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string()
    }

    fn put_time(&self, props: &mut Map<String, Value>, t: &EventTime) -> Result<()> {
        if t.end <= t.start {
            return Err(Error::Mapping("an entry must end after it starts".into()));
        }
        let plain = |b: &Bound| -> Result<()> {
            if matches!(b.schema.kind, PropertyKind::Date) {
                Ok(())
            } else {
                Err(b.err("only date properties can be written"))
            }
        };
        plain(&self.when)?;
        let (start, end, zone) = if t.all_day {
            let first = t.start.date_naive();
            let last = (t.end - TimeDelta::days(1)).date_naive().max(first);
            (
                first.to_string(),
                (last > first || self.end.is_some()).then(|| last.to_string()),
                None,
            )
        } else {
            (
                self.local(t.start),
                Some(self.local(t.end)),
                Some(self.tz.name()),
            )
        };
        let date = |start: &str, end: Option<&str>| {
            let mut d = json!({ "start": start, "end": end });
            if let Some(z) = zone {
                d["time_zone"] = z.into();
            }
            json!({ "date": d })
        };
        match &self.end {
            Some(e) => {
                plain(e)?;
                props.insert(self.when.name().to_owned(), date(&start, None));
                let end_value = match &end {
                    Some(end) => date(end, None),
                    None => json!({ "date": null }),
                };
                props.insert(e.name().to_owned(), end_value);
            }
            None => {
                props.insert(self.when.name().to_owned(), date(&start, end.as_deref()));
            }
        }
        Ok(())
    }

    fn put_kind(&self, props: &mut Map<String, Value>, kind: EventKind) -> Result<()> {
        let b = self.required(&self.kind, "kind")?;
        let canon = canonical_name(&kind);
        let name = match b.source_values_for(&canon).into_iter().next() {
            Some(n) => n,
            None if b.mapping.values.is_empty() => b
                .schema
                .kind
                .option_names()
                .into_iter()
                .find(|o| infer_kind(o) == Some(kind))
                .map(str::to_owned)
                .ok_or_else(|| b.err(format!("no option maps to {canon:?}")))?,
            None => return Err(b.err(format!("no source value maps to {canon:?}"))),
        };
        props.insert(b.name().to_owned(), b.encode_option(&name)?);
        Ok(())
    }

    fn put_project(
        &self,
        props: &mut Map<String, Value>,
        project: Option<&str>,
        dir: &Directory,
    ) -> Result<()> {
        let Some(b) = self.project.as_ref() else {
            // A project's own calendar implies the project.
            let implied = dir.sole_project_for_calendar(&self.container);
            return match (project, implied) {
                (Some(p), Some(i)) if i.id == p => Ok(()),
                _ => Err(Error::Mapping(format!(
                    "project is not mapped for calendar {:?}",
                    self.schema.name
                ))),
            };
        };
        let value = match project {
            Some(p) => project_value(self.account(), b, p, dir)?,
            None => {
                b.writable()?;
                clear_value(b)?
            }
        };
        props.insert(b.name().to_owned(), value);
        Ok(())
    }

    fn put_attendees(
        &self,
        props: &mut Map<String, Value>,
        people: &[PersonId],
        dir: &Directory,
    ) -> Result<()> {
        let b = self.required(&self.attendees, "attendees")?;
        let value = if people.is_empty() {
            clear_value(b)?
        } else {
            people_value(self.account(), b, people, dir)?
        };
        props.insert(b.name().to_owned(), value);
        Ok(())
    }

    fn put_location(&self, props: &mut Map<String, Value>, location: Option<&str>) -> Result<()> {
        let b = self.required(&self.location, "location")?;
        let value = match (location, &b.schema.kind) {
            (None, _) => clear_value(b)?,
            (Some(l), PropertyKind::Url) => json!({ "url": l }),
            (Some(l), _) => b.encode_option(l)?,
        };
        props.insert(b.name().to_owned(), value);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::PropertySchema;
    use atrium_core::mapping::Entity;

    const DS: &str = "e0000000-0000-4000-8000-000000000001";

    fn schema() -> Schema {
        let raw = json!({
            "object": "data_source", "id": DS, "title": [{ "plain_text": "TRL Calendar" }],
            "parent": { "type": "database_id", "database_id": "db000000-0000-4000-8000-000000000002" },
            "properties": {
                "Name": { "id": "title", "name": "Name", "type": "title", "title": {} },
                "Date": { "id": "d", "name": "Date", "type": "date", "date": {} },
                "Type": { "id": "t", "name": "Type", "type": "select", "select": { "options": [
                    { "name": "Meeting" }, { "name": "Holiday" }, { "name": "Deadline" } ] } },
                "Project": { "id": "p", "name": "Project", "type": "multi_select", "multi_select": { "options": [
                    { "name": "XR-IT" }, { "name": "VOPUS" } ] } },
                "People": { "id": "u", "name": "People", "type": "people", "people": {} },
                "Where": { "id": "w", "name": "Where", "type": "rich_text", "rich_text": {} },
                "Computed": { "id": "c", "name": "Computed", "type": "formula", "formula": { "expression": "" } }
            }
        });
        Schema::from_data_source(&serde_json::from_value(raw).unwrap())
    }

    fn mapping(yaml_fields: &str) -> Mapping {
        Mapping::from_yaml(&format!(
            "source: notion:work/{DS}\nentity: events\nfields:\n{yaml_fields}"
        ))
        .unwrap()
    }

    fn full() -> Mapping {
        mapping(
            "  when: { property: Date }\n  kind: { property: Type }\n  project: { property: Project }\n  attendees: { property: People, people: true }\n  location: { property: Where }\n",
        )
    }

    fn container() -> ContainerRef {
        ContainerRef {
            connector: "notion".into(),
            account: "work".into(),
            container_id: DS.into(),
        }
    }

    fn mapper(m: &Mapping) -> EventMapper {
        EventMapper::new(container(), m, schema(), chrono_tz::Europe::Amsterdam).unwrap()
    }

    #[test]
    fn attendees_name_the_people_property_the_registry_scans() {
        assert_eq!(mapper(&full()).attendee_people_property(), Some("People"));
        let none = mapping("  when: { property: Date }\n");
        assert_eq!(mapper(&none).attendee_people_property(), None);
    }

    fn dir() -> Directory {
        Directory {
            people: vec![atrium_core::model::Person {
                id: "anton".into(),
                name: "Anton".into(),
                aliases: vec![],
                emails: vec![],
                identities: vec![atrium_core::model::Identity {
                    connector: "notion".into(),
                    account: "work".into(),
                    external_id: "u0000000-0000-4000-8000-000000000001".into(),
                }],
            }],
            projects: vec![Project {
                id: "vopus".into(),
                name: "VOPUS".into(),
                aliases: vec![],
                keywords: vec![],
                page: None,
                task_containers: vec![],
                calendar_containers: vec![container()],
                people: vec![],
            }],
        }
    }

    fn page(props: Value) -> Page {
        serde_json::from_value(json!({
            "object": "page", "id": "a0000000-0000-4000-8000-000000000001",
            "created_time": "2026-11-01T10:00:00.000Z", "last_edited_time": "2026-11-02T10:00:00.000Z",
            "in_trash": false, "url": "https://www.notion.so/a",
            "parent": { "type": "data_source_id", "data_source_id": DS },
            "properties": props
        }))
        .unwrap()
    }

    fn title(t: &str) -> Value {
        json!({ "id": "title", "type": "title", "title": [{ "plain_text": t, "text": { "content": t } }] })
    }

    fn date(start: &str, end: Option<&str>, tz: Option<&str>) -> Value {
        json!({ "id": "d", "type": "date", "date": { "start": start, "end": end, "time_zone": tz } })
    }

    fn t(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn reads_timed_all_day_and_undated_entries() {
        let m = mapper(&full());
        let d = dir();
        // An offset is exact; no end lasts an hour.
        let e = m
            .to_event(&page(json!({ "Name": title("Standup"), "Date": date("2026-11-12T10:00:00.000+01:00", None, None) })), &d)
            .unwrap()
            .unwrap();
        assert_eq!(
            (e.start, e.end, e.all_day),
            (t("2026-11-12T09:00:00Z"), t("2026-11-12T10:00:00Z"), false)
        );
        // No offset: read in the value's time zone.
        let e = m
            .to_event(&page(json!({ "Name": title("Late"), "Date": date("2026-07-01T18:00:00.000", Some("2026-07-01T19:30:00.000"), Some("America/New_York")) })), &d)
            .unwrap()
            .unwrap();
        assert_eq!(
            (e.start, e.end),
            (t("2026-07-01T22:00:00Z"), t("2026-07-01T23:30:00Z"))
        );
        // A date range is inclusive in Notion, exclusive here.
        let e = m
            .to_event(&page(json!({ "Name": title("Leave"), "Date": date("2026-12-24", Some("2026-12-26"), None),
                "Type": { "id": "t", "type": "select", "select": { "name": "Holiday" } } })), &d)
            .unwrap()
            .unwrap();
        assert!(e.all_day);
        assert_eq!(
            (e.start, e.end),
            (t("2026-12-24T00:00:00Z"), t("2026-12-27T00:00:00Z"))
        );
        assert_eq!(e.kind, Some(EventKind::TimeOff));
        assert_eq!(
            e.days(&chrono_tz::Europe::Amsterdam),
            ("2026-12-24".parse().unwrap(), "2026-12-26".parse().unwrap())
        );
        // Without a date it is not a calendar entry.
        let none = m.to_event(&page(json!({ "Name": title("Someday"), "Date": { "id": "d", "type": "date", "date": null } })), &d);
        assert!(none.unwrap().is_none());
    }

    #[test]
    fn reads_kind_project_people_and_location() {
        let m = mapper(&full());
        let e = m
            .to_event(&page(json!({
                "Name": title("Review"),
                "Date": date("2026-11-12", None, None),
                "Type": { "id": "t", "type": "select", "select": { "name": "Meeting" } },
                "Project": { "id": "p", "type": "multi_select", "multi_select": [{ "name": "VOPUS" }] },
                "People": { "id": "u", "type": "people", "people": [
                    { "object": "user", "id": "u0000000-0000-4000-8000-000000000001" },
                    { "object": "user", "id": "u0000000-0000-4000-8000-000000000009" } ] },
                "Where": { "id": "w", "type": "rich_text", "rich_text": [{ "plain_text": "Room 2" }] }
            })), &dir())
            .unwrap()
            .unwrap();
        assert_eq!(e.kind, Some(EventKind::Meeting));
        assert_eq!(e.project.as_deref(), Some("vopus"));
        assert_eq!(
            e.attendees,
            ["anton", "notion-user:u0000000-0000-4000-8000-000000000009"]
        );
        assert_eq!(e.location.as_deref(), Some("Room 2"));
        // An unknown type reads as other; the calendar's project is implied.
        let e = m
            .to_event(
                &page(
                    json!({ "Name": title("x"), "Date": date("2026-11-12", None, None),
                "Type": { "id": "t", "type": "select", "select": { "name": "Milestone" } } }),
                ),
                &dir(),
            )
            .unwrap()
            .unwrap();
        assert_eq!(e.kind, Some(EventKind::Other));
        assert_eq!(e.project.as_deref(), Some("vopus"));
    }

    #[test]
    fn writes_times_in_the_calendars_zone() {
        let m = mapper(&full());
        let draft = EventDraft {
            title: "Planning".into(),
            target: Some(container()),
            start: t("2026-11-12T09:00:00Z"),
            end: t("2026-11-12T10:30:00Z"),
            all_day: false,
            timezone: Some("America/New_York".into()),
            kind: Some(EventKind::Meeting),
            project: Some("vopus".into()),
            attendees: vec!["anton".into()],
            location: Some("Room 2".into()),
            body: None,
        };
        let props = m.draft_properties(&draft, &dir()).unwrap();
        assert_eq!(
            props["Date"],
            json!({ "date": { "start": "2026-11-12T10:00:00", "end": "2026-11-12T11:30:00", "time_zone": "Europe/Amsterdam" } })
        );
        assert_eq!(props["Type"], json!({ "select": { "name": "Meeting" } }));
        assert_eq!(
            props["Project"],
            json!({ "multi_select": [{ "name": "VOPUS" }] })
        );
        assert_eq!(
            props["People"]["people"][0]["id"],
            "u0000000-0000-4000-8000-000000000001"
        );
        assert_eq!(props["Where"]["rich_text"][0]["text"]["content"], "Room 2");
        // An option that reads as the project by its id is written as it.
        let mut renamed = dir();
        renamed.projects[0].name = "VOPUS HOME".into();
        let props = m.draft_properties(&draft, &renamed).unwrap();
        assert_eq!(
            props["Project"],
            json!({ "multi_select": [{ "name": "VOPUS" }] })
        );

        let patch = EventPatch {
            time: Some(EventTime {
                start: t("2026-12-24T00:00:00Z"),
                end: t("2026-12-25T00:00:00Z"),
                all_day: true,
            }),
            kind: Some(EventKind::TimeOff),
            project: Some(None),
            location: Some(None),
            ..EventPatch::default()
        };
        let props = m.patch_properties(&patch, &dir()).unwrap();
        assert_eq!(
            props["Date"],
            json!({ "date": { "start": "2026-12-24", "end": null } })
        );
        assert_eq!(props["Type"], json!({ "select": { "name": "Holiday" } }));
        assert_eq!(props["Project"], json!({ "multi_select": [] }));
        assert_eq!(props["Where"], json!({ "rich_text": [] }));
        assert!(!props.contains_key("Name"));
    }

    #[test]
    fn bad_mappings_are_refused_and_computed_fields_are_read_only() {
        let s = schema();
        let make = |m: &Mapping| EventMapper::new(container(), m, s.clone(), chrono_tz::UTC);
        assert!(
            make(&mapping("  title: { property: Name }\n"))
                .unwrap_err()
                .to_string()
                .contains("needs `when`")
        );
        assert!(make(&mapping("  when: { property: Name }\n")).is_err());
        assert!(
            make(&mapping(
                "  when: { property: Date }\n  due: { property: Date }\n"
            ))
            .unwrap_err()
            .to_string()
            .contains("task field")
        );
        assert!(make(&mapping("  when: { property: Date }\n  kind: { property: Type, values: { Meeting: party } }\n")).is_err());
        let mut tz = mapping("  when: { property: Date }\n");
        tz.timezone = Some("Mars/Base".into());
        assert!(make(&tz).is_err());

        let m = mapper(&mapping(
            "  when: { property: Date }\n  location: { property: Computed }\n",
        ));
        assert!(m.can_write());
        assert!(m.fields().is_empty());
        let m = mapper(&mapping("  when: { property: Computed }\n"));
        assert!(!m.can_write());
        assert_eq!(full().entity, Entity::Events);
        let _: &PropertySchema = m.schema().get("Name").unwrap();
    }

    #[test]
    fn infers_kinds_from_option_names() {
        assert_eq!(infer_kind("Team meeting"), Some(EventKind::Meeting));
        assert_eq!(infer_kind("🏖 Holiday"), Some(EventKind::TimeOff));
        assert_eq!(infer_kind("Deadline"), Some(EventKind::Deadline));
        assert_eq!(infer_kind("Milestone"), None);
    }
}
