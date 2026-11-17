//! Recurring series (ADR 0039): rows of Recurring events databases become
//! occurrence pages in their calendar, [`CalendarsConfig::horizon_weeks`]
//! ahead.
//!
//! Each pass reads every series database whole and compares what each
//! series wants with `series_occurrences`, the occurrences Atrium made
//! (the series, the date, the page, and the parts it last wrote):
//!
//! - a date the series has and no occurrence: create it;
//! - an occurrence that differs from what the series wants: change the
//!   parts nobody changed by hand ([`atrium_notion::series::changed_parts`]);
//! - a future occurrence the series no longer has (another day, an
//!   earlier `Until`, the series row trashed): trash it, unless someone
//!   changed it by hand;
//! - an occurrence page someone trashed: remember it as removed, and never
//!   make it again.
//!
//! Past occurrences are never touched. Writes go through the outbox as
//! `series`; the dispatch compares with the page as it is then, so a
//! change made meanwhile is not overwritten.
//!
//! [`CalendarsConfig::horizon_weeks`]: atrium_core::config::CalendarsConfig::horizon_weeks

use std::collections::{BTreeMap, HashSet};

use atrium_core::api::{SeriesInfo, database_ref, meeting_ref};
use atrium_core::config::parse_notion_ref;
use atrium_core::model::{ContainerRef, SourceRef};
use atrium_notion::recurrence::Freq;
use atrium_notion::series::{self as notion_series, Parts, Series, SeriesTime};
use atrium_store::Db;
use atrium_store::outbox::NewEntry;
use chrono::{DateTime, NaiveDate, TimeDelta, Utc, Weekday};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use super::Calendars;
use super::writes::CalendarWrite;
use crate::db;
use crate::meetings::ts;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OccState {
    /// A create or change is queued.
    Queued,
    Live,
    /// Someone trashed the page: never made again.
    Removed,
    /// Dropped from the series but changed by hand, so left alone.
    Kept,
    /// No page: Atrium trashed it (the date left the series) or never made
    /// it (the create gave up). Made again if the series wants the date.
    Dropped,
}

impl OccState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Live => "live",
            Self::Removed => "removed",
            Self::Kept => "kept",
            Self::Dropped => "dropped",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "live" => Self::Live,
            "removed" => Self::Removed,
            "kept" => Self::Kept,
            "dropped" => Self::Dropped,
            _ => Self::Queued,
        }
    }
}

/// One occurrence Atrium made (or will make).
#[derive(Debug, Clone, PartialEq)]
pub struct OccRow {
    /// The series row's ref.
    pub series: String,
    pub day: NaiveDate,
    pub calendar: ContainerRef,
    /// The page id, once made.
    pub page: Option<String>,
    pub state: OccState,
    /// The parts Atrium last wrote.
    pub base: Option<Parts>,
    pub outbox_id: Option<i64>,
    /// How many writes to it have finished. It is part of each write's key,
    /// so a change that repeats an earlier one is a new write.
    pub rev: i64,
    /// A digest of what the series wanted when it was last written. The
    /// base can differ from it for good (parts changed by hand), so this,
    /// not the base, tells whether the series changed since.
    pub applied: Option<String>,
}

/// The digest [`OccRow::applied`] keeps.
pub fn applied(parts: &Parts) -> String {
    digest(parts)
}

fn put_row(conn: &Connection, r: &OccRow) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO series_occurrences (series, day, calendar, page, state, base, outbox_id, rev, applied, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?9, ?10, ?8)
         ON CONFLICT (series, day) DO UPDATE SET calendar = excluded.calendar, page = excluded.page,
             state = excluded.state, base = excluded.base, outbox_id = excluded.outbox_id,
             rev = excluded.rev, applied = excluded.applied, updated_at = excluded.updated_at",
        params![
            r.series,
            r.day.to_string(),
            database_ref(&r.calendar),
            r.page,
            r.state.as_str(),
            r.base
                .as_ref()
                .map(|b| serde_json::to_string(b).unwrap_or_default()),
            r.outbox_id,
            ts(Utc::now()),
            r.rev,
            r.applied,
        ],
    )?;
    Ok(())
}

/// Every occurrence Atrium keeps track of.
pub fn rows(db: &Db) -> anyhow::Result<Vec<OccRow>> {
    let conn = db.conn()?;
    let mut stmt = conn.prepare(
        "SELECT series, day, calendar, page, state, base, outbox_id, rev, applied
         FROM series_occurrences ORDER BY series, day",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<i64>>(6)?,
            r.get::<_, i64>(7)?,
            r.get::<_, Option<String>>(8)?,
        ))
    })?;
    let mut out = Vec::new();
    for r in rows {
        let (series, day, calendar, page, state, base, outbox_id, rev, applied) = r?;
        let (Ok(day), Some(calendar)) =
            (day.parse(), atrium_core::api::parse_database_ref(&calendar))
        else {
            continue;
        };
        out.push(OccRow {
            series,
            day,
            calendar,
            page,
            state: OccState::parse(&state),
            base: base.and_then(|b| serde_json::from_str(&b).ok()),
            outbox_id,
            rev,
            applied,
        });
    }
    Ok(out)
}

/// An occurrence was made or changed: `base` is what Atrium wrote, and
/// `wanted` what the series wanted then.
pub(super) fn occurrence_written(
    db: &Db,
    outbox_id: i64,
    page: &str,
    base: &Parts,
    wanted: &Parts,
) -> anyhow::Result<()> {
    let conn = db.conn()?;
    conn.execute(
        "UPDATE series_occurrences SET page = ?2, base = ?3, applied = ?5, state = 'live',
             rev = rev + 1, updated_at = ?4 WHERE outbox_id = ?1 AND state = 'queued'",
        params![
            outbox_id,
            page,
            serde_json::to_string(base)?,
            ts(Utc::now()),
            applied(wanted)
        ],
    )?;
    Ok(())
}

/// The occurrence a change was for is gone: someone removed it.
pub(super) fn occurrence_removed(db: &Db, outbox_id: i64) -> anyhow::Result<()> {
    db.conn()?.execute(
        "UPDATE series_occurrences SET state = 'removed', rev = rev + 1, updated_at = ?2
         WHERE outbox_id = ?1 AND state = 'queued'",
        params![outbox_id, ts(Utc::now())],
    )?;
    Ok(())
}

/// An occurrence the series no longer has was trashed (it can be made
/// again), or kept because it was changed by hand.
pub(super) fn occurrence_dropped(db: &Db, outbox_id: i64, trashed: bool) -> anyhow::Result<()> {
    let sql = if trashed {
        "UPDATE series_occurrences SET state = 'dropped', page = NULL, base = NULL, rev = rev + 1,
             updated_at = ?2 WHERE outbox_id = ?1 AND state = 'queued'"
    } else {
        "UPDATE series_occurrences SET state = 'kept', rev = rev + 1, updated_at = ?2
         WHERE outbox_id = ?1 AND state = 'queued'"
    };
    db.conn()?
        .execute(sql, params![outbox_id, ts(Utc::now())])?;
    Ok(())
}

/// A series write gave up: a page that exists stays live as it was; a
/// create that never happened leaves no page. The same write is not tried
/// again (its key is unchanged) until the series changes.
pub(super) fn write_failed(db: &Db, outbox_id: i64) -> anyhow::Result<()> {
    db.conn()?.execute(
        "UPDATE series_occurrences
         SET state = CASE WHEN page IS NULL THEN 'dropped' ELSE 'live' END, updated_at = ?2
         WHERE outbox_id = ?1 AND state = 'queued'",
        params![outbox_id, ts(Utc::now())],
    )?;
    Ok(())
}

/// Whether outbox entry `id` is still to be sent (so a row may wait on it).
fn is_pending(conn: &Connection, id: i64) -> rusqlite::Result<bool> {
    conn.query_row("SELECT status FROM outbox WHERE id = ?1", [id], |r| {
        r.get::<_, String>(0)
    })
    .optional()
    .map(|s| matches!(s.as_deref(), Some("pending" | "in_flight")))
}

fn mark_removed(db: &Db, series: &str, day: NaiveDate) -> anyhow::Result<()> {
    db.conn()?.execute(
        "UPDATE series_occurrences SET state = 'removed', updated_at = ?3 WHERE series = ?1 AND day = ?2",
        params![series, day.to_string(), ts(Utc::now())],
    )?;
    Ok(())
}

fn digest(v: &impl serde::Serialize) -> String {
    let text = serde_json::to_string(v).unwrap_or_default();
    Sha256::digest(text.as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What one pass over the series did.
#[derive(Debug, Default)]
pub struct SeriesReport {
    pub series: usize,
    pub creates: usize,
    pub updates: usize,
    pub drops: usize,
    /// Occurrence pages found removed by someone.
    pub removed: usize,
    pub errors: Vec<String>,
    pub refused: Option<String>,
}

impl SeriesReport {
    pub fn queued(&self) -> usize {
        self.creates + self.updates + self.drops
    }
}

/// One planned write and the row it leaves.
type Planned = (String, CalendarWrite, OccRow);

/// A series' rule and time in words, for its row.
pub fn describe(s: &Series, tz: &str) -> String {
    let r = &s.rule;
    let unit = |one: &str, many: &str| {
        if r.interval == 1 {
            format!("every {one}")
        } else {
            format!("every {} {many}", r.interval)
        }
    };
    let day_name = |d: Weekday| match d {
        Weekday::Mon => "Monday",
        Weekday::Tue => "Tuesday",
        Weekday::Wed => "Wednesday",
        Weekday::Thu => "Thursday",
        Weekday::Fri => "Friday",
        Weekday::Sat => "Saturday",
        Weekday::Sun => "Sunday",
    };
    let days: Vec<String> = r
        .by_day
        .iter()
        .map(|(n, d)| match n {
            None => day_name(*d).to_owned(),
            Some(-1) => format!("last {}", day_name(*d)),
            Some(n) => format!(
                "{n}{} {}",
                match n {
                    1 => "st",
                    2 => "nd",
                    3 => "rd",
                    _ => "th",
                },
                day_name(*d)
            ),
        })
        .collect();
    let mut out = match r.freq {
        Freq::Daily => unit("day", "days"),
        Freq::Weekly => unit("week", "weeks"),
        Freq::Monthly => unit("month", "months"),
        Freq::Yearly => unit("year", "years"),
    };
    if !days.is_empty() {
        out.push_str(&format!(" on {}", days.join(", ")));
    } else if r.freq == Freq::Weekly {
        out.push_str(&format!(
            " on {}",
            day_name(chrono::Datelike::weekday(&s.first))
        ));
    }
    match s.time {
        SeriesTime::At { start, length } => {
            let end = start + length;
            out.push_str(&format!(
                ", {}–{} ({tz})",
                start.format("%H:%M"),
                end.format("%H:%M")
            ));
        }
        SeriesTime::AllDay { days: 1 } => out.push_str(", all day"),
        SeriesTime::AllDay { days } => out.push_str(&format!(", {days} days")),
    }
    out.push_str(&format!(", from {}", s.first));
    if let Some(u) = r.until {
        out.push_str(&format!(" until {u}"));
    }
    if let Some(c) = r.count {
        out.push_str(&format!(", {c} times"));
    }
    out
}

/// Plans one series against its occurrences: what to create, change and
/// drop. `days` are the dates it wants from today on, each with whether
/// it is still to come; `future` tells whether a date is still to come.
pub fn plan(
    series_ref: &str,
    wanted: &BTreeMap<NaiveDate, notion_series::Occurrence>,
    rows: &[&OccRow],
    future: &dyn Fn(NaiveDate) -> bool,
) -> (Vec<NaiveDate>, Vec<NaiveDate>, Vec<NaiveDate>) {
    let by_day: BTreeMap<NaiveDate, &&OccRow> = rows.iter().map(|r| (r.day, r)).collect();
    let mut create = Vec::new();
    let mut update = Vec::new();
    for (day, occ) in wanted {
        match by_day.get(day) {
            None => create.push(*day),
            Some(r) if r.state == OccState::Dropped => create.push(*day),
            Some(r)
                if r.state == OccState::Live
                    && r.applied.as_deref() != Some(applied(&occ.parts).as_str()) =>
            {
                update.push(*day)
            }
            _ => {}
        }
    }
    let drop = rows
        .iter()
        .filter(|r| {
            r.series == series_ref
                && r.state == OccState::Live
                && r.page.is_some()
                && future(r.day)
                && !wanted.contains_key(&r.day)
        })
        .map(|r| r.day)
        .collect();
    (create, update, drop)
}

impl Calendars {
    /// One pass over every Recurring events database.
    pub async fn plan_series(&self, now: DateTime<Utc>) -> SeriesReport {
        let mut report = SeriesReport::default();
        let Some(cfg) = &self.calendars else {
            return report;
        };
        let horizon = TimeDelta::weeks(i64::from(cfg.horizon_weeks));
        let mut infos = Vec::new();
        for sdb in &cfg.series {
            let (Some((account, id)), Some((_, cal_id))) = (
                parse_notion_ref(&sdb.database),
                parse_notion_ref(&sdb.calendar),
            ) else {
                continue;
            };
            let connector = self.notion.connector();
            let container = connector.container(account, id);
            let calendar = connector.container(account, cal_id);
            match self
                .plan_series_db(&container, &calendar, horizon, now, &mut report)
                .await
            {
                Ok(mut i) => infos.append(&mut i),
                Err(e) => report
                    .errors
                    .push(format!("series {}: {e:#}", sdb.database)),
            }
        }
        *self.series_infos.write().expect("series lock") = infos;
        report
    }

    async fn plan_series_db(
        &self,
        container: &ContainerRef,
        calendar: &ContainerRef,
        horizon: TimeDelta,
        now: DateTime<Utc>,
        report: &mut SeriesReport,
    ) -> anyhow::Result<Vec<SeriesInfo>> {
        let connector = self.notion.connector();
        let mapper = connector.event_mapper(calendar).await?;
        let writable = self.info_fresh(calendar).await.is_some_and(|i| i.writable);
        let (schema, pages) = connector.control_pages(container).await?;
        let dir = connector.directory();
        let tz = mapper.timezone();
        let today = now.with_timezone(&tz).date_naive();
        let last = (now + horizon).with_timezone(&tz).date_naive();
        let parsed: Vec<_> = pages
            .iter()
            .map(|p| notion_series::read(p, container, &schema, &mapper))
            .collect();
        let db = self.cache.db().clone();
        let all = {
            let db = db.clone();
            db::blocking(move || rows(&db)).await?
        };
        let prefix = format!("{}:", database_ref(container));
        let mine: Vec<&OccRow> = all
            .iter()
            .filter(|r| r.series.starts_with(&prefix))
            .collect();
        let present: HashSet<String> = parsed
            .iter()
            .map(|p| match p {
                Ok(s) => meeting_ref(&s.source),
                Err(u) => meeting_ref(&u.source),
            })
            .collect();
        // Series with occurrences in Notion; one whose occurrences are all
        // gone already is done with.
        let known: HashSet<&str> = mine
            .iter()
            .filter(|r| matches!(r.state, OccState::Live | OccState::Queued))
            .map(|r| r.series.as_str())
            .collect();
        let gone: Vec<&str> = known
            .iter()
            .copied()
            .filter(|s| !present.contains(*s))
            .collect();
        let starts = |s: Option<&Series>, day: NaiveDate| -> bool {
            match s.and_then(|s| s.time_on(day, tz)) {
                Some(t) => t.start > now,
                None => day > today,
            }
        };

        // Pages someone trashed.
        for r in mine
            .iter()
            .filter(|r| r.state == OccState::Live && r.day >= today)
        {
            let Some(page) = &r.page else { continue };
            let entry = SourceRef {
                container: r.calendar.clone(),
                external_id: page.clone(),
            };
            let cache = self.cache.clone();
            let cached = db::blocking(move || cache.get(&entry)).await?;
            if cached.is_none() && connector.page(&r.calendar.account, page).await?.is_none() {
                let (db, s, d) = (db.clone(), r.series.clone(), r.day);
                db::blocking(move || mark_removed(&db, &s, d)).await?;
                report.removed += 1;
            }
        }
        let all = {
            let db = db.clone();
            db::blocking(move || rows(&db)).await?
        };
        let mine: Vec<&OccRow> = all
            .iter()
            .filter(|r| r.series.starts_with(&prefix))
            .collect();

        let mut planned: Vec<Planned> = Vec::new();
        let mut infos = Vec::new();
        let mut statuses = Vec::new();
        for p in &parsed {
            let s = match p {
                Ok(s) => s,
                Err(u) => {
                    infos.push(SeriesInfo {
                        series_ref: meeting_ref(&u.source),
                        title: u.title.clone(),
                        account: container.account.clone(),
                        calendar: database_ref(calendar),
                        rule: None,
                        upcoming: 0,
                        removed: 0,
                        problem: Some(u.problem.clone()),
                    });
                    statuses.push((
                        u.source.clone(),
                        u.status.clone(),
                        format!("⚠ {}", u.problem),
                    ));
                    continue;
                }
            };
            report.series += 1;
            let sref = meeting_ref(&s.source);
            let rows_of: Vec<&OccRow> = mine.iter().copied().filter(|r| r.series == sref).collect();
            let mut problem = (!writable).then(|| {
                format!(
                    "{} cannot take new entries from Atrium (read-only).",
                    mapper.schema().name
                )
            });
            let mut wanted = BTreeMap::new();
            if problem.is_none() {
                for day in s.days(today, last) {
                    if !starts(Some(s), day) {
                        continue;
                    }
                    match s.occurrence(day, &mapper, &dir) {
                        Ok(o) => {
                            wanted.insert(day, o);
                        }
                        Err(e) => {
                            problem = Some(format!("{e}"));
                            wanted.clear();
                            break;
                        }
                    }
                }
            }
            if problem.is_none() {
                let future = |d: NaiveDate| starts(Some(s), d);
                let (create, update, drop) = plan(&sref, &wanted, &rows_of, &future);
                let by_day: BTreeMap<NaiveDate, &&OccRow> =
                    rows_of.iter().map(|r| (r.day, r)).collect();
                for day in create {
                    let o = &wanted[&day];
                    let w = CalendarWrite::Occurrence {
                        series: sref.clone(),
                        day,
                        calendar: calendar.clone(),
                        page: None,
                        title: s.title.clone(),
                        writes: o.writes.clone(),
                        parts: o.parts.clone(),
                        base: None,
                    };
                    let rev = by_day.get(&day).map_or(0, |r| r.rev);
                    let row = OccRow {
                        series: sref.clone(),
                        day,
                        calendar: calendar.clone(),
                        page: None,
                        state: OccState::Queued,
                        base: None,
                        outbox_id: None,
                        rev,
                        applied: None,
                    };
                    // The parts are in the key too, so a create that gave up
                    // is tried again once the series changes.
                    let key = format!(
                        "series:{}:{day}:{rev}:{}",
                        s.source.external_id,
                        digest(&o.parts)
                    );
                    planned.push((key, w, row));
                    report.creates += 1;
                }
                for day in update {
                    let (o, r) = (&wanted[&day], by_day[&day]);
                    let w = CalendarWrite::Occurrence {
                        series: sref.clone(),
                        day,
                        calendar: calendar.clone(),
                        page: r.page.clone(),
                        title: s.title.clone(),
                        writes: o.writes.clone(),
                        parts: o.parts.clone(),
                        base: r.base.clone(),
                    };
                    let row = OccRow {
                        state: OccState::Queued,
                        ..(**r).clone()
                    };
                    let key = format!(
                        "series:{}:{day}:{}:{}",
                        s.source.external_id,
                        r.rev,
                        digest(&o.parts)
                    );
                    planned.push((key, w, row));
                    report.updates += 1;
                }
                for day in drop {
                    planned.extend(drop_write(by_day[&day]));
                    report.drops += 1;
                }
            }
            let upcoming = rows_of
                .iter()
                .filter(|r| r.day >= today && matches!(r.state, OccState::Live | OccState::Queued))
                .count();
            infos.push(SeriesInfo {
                series_ref: sref.clone(),
                title: s.title.clone(),
                account: container.account.clone(),
                calendar: database_ref(calendar),
                rule: Some(s.rule.to_rrule()),
                upcoming,
                removed: rows_of
                    .iter()
                    .filter(|r| r.state == OccState::Removed)
                    .count(),
                problem: problem.clone(),
            });
            let text = match &problem {
                Some(p) => format!("⚠ {p}"),
                None => format!(
                    "✓ Repeats {}. Atrium makes the occurrences {} weeks ahead in {}. Change one occurrence on its page; change the series here.",
                    describe(s, tz.name()),
                    horizon.num_weeks(),
                    mapper.schema().name
                ),
            };
            statuses.push((s.source.clone(), s.status.clone(), text));
        }

        // Series that are gone take their future occurrences with them,
        // unless most of them vanished at once.
        if !gone.is_empty() {
            if gone.len() > 2 && gone.len() * 2 > known.len() {
                report.refused = Some(format!(
                    "series: {} of {} series in {} vanished at once; nothing was removed. Check that the database is still shared with Atrium.",
                    gone.len(),
                    known.len(),
                    database_ref(container)
                ));
            } else {
                for r in mine.iter().filter(|r| {
                    gone.contains(&r.series.as_str())
                        && r.state == OccState::Live
                        && r.page.is_some()
                        && starts(None, r.day)
                }) {
                    planned.extend(drop_write(r));
                    report.drops += 1;
                }
            }
        }

        let mut gave_up: BTreeMap<String, String> = BTreeMap::new();
        for (key, w, row) in planned {
            let mut payload = serde_json::to_value(&w)?;
            payload["actor"] = "series".into();
            let queue = super::notion_queue(&calendar.account);
            let series_ref = row.series.clone();
            let earlier = std::cell::Cell::new(None);
            self.outbox.enqueue_with(
                &NewEntry {
                    idempotency_key: &key,
                    connector: &queue,
                    action: w.action(),
                    payload: &payload,
                },
                |conn, outbox_id| {
                    // A write with this key that already finished (or gave
                    // up) is not one to wait for: leave the row as it is.
                    if !is_pending(conn, outbox_id)? {
                        earlier.set(Some(outbox_id));
                        return Ok(false);
                    }
                    put_row(
                        conn,
                        &OccRow {
                            outbox_id: Some(outbox_id),
                            ..row
                        },
                    )?;
                    Ok(true)
                },
            )?;
            if let Some(id) = earlier.get()
                && let Some(e) = self.outbox.get(id)?
            {
                if e.status == atrium_store::outbox::Status::Failed {
                    gave_up.insert(
                        series_ref,
                        e.last_error.unwrap_or_else(|| "a write failed".into()),
                    );
                } else {
                    tracing::warn!(
                        key,
                        "series: a finished write was planned again; its outcome was not recorded"
                    );
                }
            }
        }
        for info in &mut infos {
            if let Some(e) = gave_up.get(&info.series_ref) {
                info.problem
                    .get_or_insert_with(|| format!("Atrium could not write an occurrence: {e}"));
            }
        }
        if writable {
            for (row, status, text) in statuses {
                let Some((property, current)) = status else {
                    continue;
                };
                let text = match gave_up.get(&meeting_ref(&row)) {
                    Some(e) => format!("⚠ Atrium could not write an occurrence: {e}"),
                    None => text,
                };
                if current == text {
                    continue;
                }
                let key = format!("row-status:{}:{}", row.external_id, digest(&text));
                let w = CalendarWrite::RowStatus {
                    row,
                    status: (property, text),
                };
                if let Err(e) = self.queue(&w, &key, "series") {
                    tracing::warn!(error = %e, "cannot queue a series' status");
                }
            }
        }
        Ok(infos)
    }

    pub fn series_infos(&self) -> Vec<SeriesInfo> {
        self.series_infos.read().expect("series lock").clone()
    }
}

fn drop_write(r: &OccRow) -> Option<Planned> {
    let page = r.page.clone()?;
    let base = r.base.clone().unwrap_or_default();
    let key = format!("series:{}:{}:{}:drop", r.series, r.day, r.rev);
    Some((
        key,
        CalendarWrite::DropOccurrence {
            series: r.series.clone(),
            day: r.day,
            calendar: r.calendar.clone(),
            page,
            base,
        },
        OccRow {
            state: OccState::Queued,
            ..r.clone()
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn d(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    fn occ(title: &str) -> notion_series::Occurrence {
        notion_series::Occurrence {
            time: atrium_core::model::EventTime {
                start: Utc::now(),
                end: Utc::now(),
                all_day: false,
            },
            writes: BTreeMap::new(),
            parts: [("@title".to_owned(), json!(title))].into_iter().collect(),
        }
    }

    fn row(day: &str, state: OccState, title: &str) -> OccRow {
        OccRow {
            series: "s".into(),
            day: d(day),
            calendar: crate::meetings::tests::container("notion", "work", "cal"),
            page: Some(format!("p-{day}")),
            state,
            base: Some([("@title".to_owned(), json!(title))].into_iter().collect()),
            outbox_id: None,
            rev: 1,
            applied: Some(applied(
                &[("@title".to_owned(), json!(title))].into_iter().collect(),
            )),
        }
    }

    #[test]
    fn plans_creates_changes_and_drops_but_never_brings_back_removed_ones() {
        let wanted: BTreeMap<NaiveDate, _> = [
            (d("2026-11-23"), occ("Tech")),
            (d("2026-11-30"), occ("Tech sync")),
            (d("2026-12-07"), occ("Tech")),
            (d("2026-12-14"), occ("Tech")),
        ]
        .into_iter()
        .collect();
        let rows = [
            row("2026-11-16", OccState::Live, "Tech"), // past: untouched
            row("2026-11-23", OccState::Live, "Tech"), // as wanted
            row("2026-11-30", OccState::Live, "Tech"), // renamed in the series
            row("2026-12-07", OccState::Removed, "Tech"), // someone trashed it
            row("2026-12-09", OccState::Live, "Tech"), // the day left the rule
            row("2026-12-11", OccState::Kept, "Tech"),
        ];
        let refs: Vec<&OccRow> = rows.iter().collect();
        let future = |day: NaiveDate| day >= d("2026-11-20");
        let (create, update, drop) = plan("s", &wanted, &refs, &future);
        assert_eq!(create, [d("2026-12-14")]);
        assert_eq!(update, [d("2026-11-30")]);
        assert_eq!(drop, [d("2026-12-09")]);
    }
}
