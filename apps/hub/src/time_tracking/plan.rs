//! What one time-tracking run writes, worked out without I/O: Toggl
//! entries and the three Notion databases in, Notion writes and the
//! entries mirror out. The rules are the ones Hermes's scripts used, so
//! the switch to Atrium changes no rows (ADR 0026):
//!
//! - **Entries** are keyed by `Toggl Entry ID`. A deleted Toggl entry
//!   archives its row, a running one is left until it stops. A row is
//!   only written when a value differs; date-times compare in UTC to the
//!   minute.
//! - **Projects**: each project page gets its entry count, first and last
//!   day, client and Toggl id, from every entry row that links to it.
//! - **Summaries**: one row per project and Day, Week (ISO, from Monday)
//!   and Month, keyed by project page, period type and period start.
//!   Rows whose period lost all its entries are left as they are.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use atrium_notion::api::{Page, PropertyValue, plain_text};
use atrium_toggl::{Client, Project, TimeEntry, Workspace};
use chrono::{DateTime, Datelike, NaiveDate, SecondsFormat, TimeDelta, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const TITLE_MAX: usize = 2000;
const TEXT_MAX: usize = 1900;
const OPTION_MAX: usize = 100;
/// How much of an entry's description goes into its row's name.
const NAME_DESCRIPTION: usize = 80;
const NO_PROJECT: &str = "No Project";

/// The properties a run reads from each database: what it compares or
/// keys on. Rows carry rollups (a summary lists every entry of its
/// project), so reading everything costs far more memory than the hub has.
pub const ENTRY_PROPS: &[&str] = &[
    "Name",
    "Toggl Entry ID",
    "Workspace ID",
    "Workspace",
    "Project ID",
    "Project",
    "Client ID",
    "Client",
    "Task ID",
    "Task",
    "Description",
    "Time",
    "Date",
    "Duration Hours",
    "Duration Seconds",
    "Billable",
    "Tags",
    "User ID",
    "Source",
    "Deleted in Toggl",
];
pub const PROJECT_PROPS: &[&str] = &[
    "Project",
    "Toggl Project ID",
    "Client",
    "Active",
    "Billable Default",
    "Entries Count",
    "First Entry",
    "Last Entry",
];
pub const SUMMARY_PROPS: &[&str] = &[
    "Name",
    "Project Page",
    "Project",
    "Period Type",
    "Period Start",
    "Period End",
    "Year",
    "ISO Week",
    "Month",
    "Entries Count",
];
const SYNCED_AT: &str = "Last Synced At";

/// One property value to write.
#[derive(Debug, Clone, PartialEq)]
pub enum Prop {
    Title(String),
    Text(String),
    Number(Option<f64>),
    Select(Option<String>),
    Multi(Vec<String>),
    /// A date (`YYYY-MM-DD`) or date-time, with an optional end.
    Date(Option<(String, Option<String>)>),
    Checkbox(bool),
    Relation(Option<String>),
}

fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn int(n: Option<i64>) -> Prop {
    // Toggl ids fit in an f64 exactly.
    Prop::Number(n.map(|n| n as f64))
}

fn day(d: NaiveDate) -> Prop {
    Prop::Date(Some((d.to_string(), None)))
}

fn instant(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// A date or date-time the way two equal values compare: date-times in
/// UTC to the minute, dates as `YYYY-MM-DD`.
fn normal_date(s: &str) -> String {
    if s.contains('T') {
        match DateTime::parse_from_rfc3339(s) {
            Ok(t) => t.with_timezone(&Utc).format("%Y-%m-%dT%H:%MZ").to_string(),
            Err(_) => s.chars().take(16).collect(),
        }
    } else {
        s.chars().take(10).collect()
    }
}

fn plain_id(id: &str) -> String {
    id.replace('-', "").to_ascii_lowercase()
}

impl Prop {
    pub fn to_json(&self) -> Value {
        fn text(s: &str) -> Value {
            if s.is_empty() {
                json!([])
            } else {
                json!([{ "type": "text", "text": { "content": s } }])
            }
        }
        match self {
            Prop::Title(s) => json!({ "title": text(&cut(s, TITLE_MAX)) }),
            Prop::Text(s) => json!({ "rich_text": text(&cut(s, TEXT_MAX)) }),
            Prop::Number(n) => json!({ "number": n }),
            Prop::Select(None) => json!({ "select": null }),
            Prop::Select(Some(s)) if s.is_empty() => json!({ "select": null }),
            Prop::Select(Some(s)) => json!({ "select": { "name": cut(s, OPTION_MAX) } }),
            Prop::Multi(v) => json!({
                "multi_select": v.iter().filter(|s| !s.is_empty())
                    .map(|s| json!({ "name": cut(s, OPTION_MAX) })).collect::<Vec<_>>()
            }),
            Prop::Date(None) => json!({ "date": null }),
            Prop::Date(Some((start, None))) => json!({ "date": { "start": start } }),
            Prop::Date(Some((start, Some(end)))) => {
                json!({ "date": { "start": start, "end": end } })
            }
            Prop::Checkbox(b) => json!({ "checkbox": b }),
            Prop::Relation(None) => json!({ "relation": [] }),
            Prop::Relation(Some(id)) => json!({ "relation": [{ "id": id }] }),
        }
    }

    /// Whether `have` (the value on the page, if the page has the
    /// property) already holds this value.
    pub fn same_as(&self, have: Option<&PropertyValue>) -> bool {
        use PropertyValue as P;
        match self {
            Prop::Title(s) | Prop::Text(s) => {
                let want = cut(
                    s,
                    if matches!(self, Prop::Title(_)) {
                        TITLE_MAX
                    } else {
                        TEXT_MAX
                    },
                );
                match have {
                    Some(P::Title(t) | P::RichText(t)) => plain_text(t) == want,
                    None => want.is_empty(),
                    _ => false,
                }
            }
            Prop::Number(want) => {
                let have = match have {
                    Some(P::Number(n)) => *n,
                    None => None,
                    _ => return false,
                };
                match (want, have) {
                    (None, None) => true,
                    (Some(a), Some(b)) => (a - b).abs() < 1e-9,
                    _ => false,
                }
            }
            Prop::Select(want) => {
                let want = want
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| cut(s, OPTION_MAX));
                let have = match have {
                    Some(P::Select(o)) => o.as_ref().map(|o| o.name.clone()),
                    None => None,
                    _ => return false,
                };
                want == have
            }
            Prop::Multi(want) => {
                let mut want: Vec<String> = want
                    .iter()
                    .filter(|s| !s.is_empty())
                    .map(|s| cut(s, OPTION_MAX))
                    .collect();
                want.sort();
                let mut have: Vec<String> = match have {
                    Some(P::MultiSelect(os)) => os.iter().map(|o| o.name.clone()).collect(),
                    None => Vec::new(),
                    _ => return false,
                };
                have.sort();
                want == have
            }
            Prop::Date(want) => {
                let want = want
                    .as_ref()
                    .map(|(s, e)| (normal_date(s), e.as_deref().map(normal_date)));
                let have = match have {
                    Some(P::Date(d)) => d
                        .as_ref()
                        .map(|d| (normal_date(&d.start), d.end.as_deref().map(normal_date))),
                    None => None,
                    _ => return false,
                };
                want == have
            }
            Prop::Checkbox(want) => match have {
                Some(P::Checkbox(b)) => b == want,
                None => !want,
                _ => false,
            },
            Prop::Relation(want) => {
                let want: Vec<String> = want.iter().map(|id| plain_id(id)).collect();
                let mut have: Vec<String> = match have {
                    Some(P::Relation { ids, .. }) => ids.iter().map(|id| plain_id(id)).collect(),
                    None => Vec::new(),
                    _ => return false,
                };
                have.sort();
                want == have
            }
        }
    }
}

type Props = BTreeMap<&'static str, Prop>;

/// The names of the properties in `want` that `page` does not hold yet,
/// leaving out `Last Synced At`.
fn changes(page: &Page, want: &Props) -> Vec<String> {
    want.iter()
        .filter(|(k, _)| **k != SYNCED_AT)
        .filter(|(k, v)| !v.same_as(page.properties.get(**k)))
        .map(|(k, _)| (*k).to_owned())
        .collect()
}

fn to_json(props: &Props) -> Value {
    Value::Object(
        props
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.to_json()))
            .collect(),
    )
}

/// Which database a write lands in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Entry,
    Project,
    Summary,
}

/// A write to Notion, as queued in the outbox.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// Creates a row, unless `lookup` (a data source filter) finds one
    /// already, e.g. from an earlier attempt that Notion saved: then that
    /// row is updated.
    Create {
        data_source: String,
        lookup: Value,
    },
    Update {
        page: String,
    },
    Archive {
        page: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Write {
    pub kind: Kind,
    #[serde(flatten)]
    pub op: Op,
    /// Property values (Notion's JSON), empty for an archive.
    pub properties: Value,
    /// The row's name, for logs and the audit log.
    pub label: String,
    /// The properties that changed, for a dry run.
    #[serde(default)]
    pub changed: Vec<String>,
}

impl Write {
    pub fn action(&self) -> &'static str {
        match (self.kind, &self.op) {
            (Kind::Entry, Op::Create { .. }) => "time_entry.create",
            (Kind::Entry, Op::Update { .. }) => "time_entry.update",
            (Kind::Entry, Op::Archive { .. }) => "time_entry.archive",
            (Kind::Project, _) => "time_project.update",
            (Kind::Summary, Op::Create { .. }) => "time_summary.create",
            (Kind::Summary, _) => "time_summary.update",
        }
    }
}

/// One time entry as the mirror (and later `time_entries.*`) keeps it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EntryRow {
    pub toggl_id: Option<i64>,
    /// The Notion row, once it exists.
    pub page: Option<String>,
    pub description: String,
    pub start: Option<DateTime<Utc>>,
    pub stop: Option<DateTime<Utc>>,
    pub seconds: i64,
    /// The local day the entry started on.
    pub date: Option<NaiveDate>,
    pub project: String,
    pub project_id: Option<i64>,
    pub project_page: Option<String>,
    pub client: String,
    pub client_id: Option<i64>,
    pub task: String,
    pub task_id: Option<i64>,
    pub billable: bool,
    pub tags: Vec<String>,
    pub user_id: Option<i64>,
}

/// The ids and names a Toggl entry refers to.
pub struct TogglNames {
    pub workspace: Workspace,
    pub projects: HashMap<i64, Project>,
    pub clients: HashMap<i64, Client>,
}

/// Notion rows of the three databases, and where new rows go.
pub struct NotionRows {
    pub entries: Vec<Page>,
    pub projects: Vec<Page>,
    pub summaries: Vec<Page>,
    pub entries_source: String,
    pub summaries_source: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Counts {
    pub created: usize,
    pub updated: usize,
    pub unchanged: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub archived: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlanCounts {
    /// Toggl entries read this run.
    pub seen: usize,
    pub entries: Counts,
    /// Running timers, left until they stop.
    pub running: usize,
    /// Deleted in Toggl and never in Notion.
    pub deleted_unknown: usize,
    pub projects: Counts,
    pub summaries: Counts,
    /// Toggl projects with no row in the projects database: their entries
    /// get no project link and no summaries.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub projects_without_page: BTreeSet<String>,
}

#[derive(Debug, Default)]
pub struct Plan {
    pub writes: Vec<Write>,
    /// Every entry after the writes, for the mirror.
    pub entries: Vec<EntryRow>,
    pub counts: PlanCounts,
}

fn title_of(page: &Page, prop: &str) -> String {
    match page.properties.get(prop) {
        Some(PropertyValue::Title(t) | PropertyValue::RichText(t)) => plain_text(t),
        _ => String::new(),
    }
}

fn number(page: &Page, prop: &str) -> Option<f64> {
    match page.properties.get(prop) {
        Some(PropertyValue::Number(n)) => *n,
        _ => None,
    }
}

fn select(page: &Page, prop: &str) -> Option<String> {
    match page.properties.get(prop) {
        Some(PropertyValue::Select(Some(o))) => Some(o.name.clone()),
        _ => None,
    }
}

fn checkbox(page: &Page, prop: &str) -> bool {
    matches!(
        page.properties.get(prop),
        Some(PropertyValue::Checkbox(true))
    )
}

fn first_relation(page: &Page, prop: &str) -> Option<String> {
    match page.properties.get(prop) {
        Some(PropertyValue::Relation { ids, .. }) => ids.first().cloned(),
        _ => None,
    }
}

fn date_parts(page: &Page, prop: &str) -> Option<(String, Option<String>)> {
    match page.properties.get(prop) {
        Some(PropertyValue::Date(Some(d))) => Some((d.start.clone(), d.end.clone())),
        _ => None,
    }
}

fn parse_instant(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

fn parse_day(s: &str) -> Option<NaiveDate> {
    s.get(..10).and_then(|d| d.parse().ok())
}

fn as_id(n: Option<f64>) -> Option<i64> {
    n.map(|n| n as i64)
}

/// Reads an entry row back from its Notion page.
fn row_from_page(page: &Page, project_titles: &HashMap<String, String>) -> EntryRow {
    let time = date_parts(page, "Time");
    let project_page = first_relation(page, "Project");
    let project = project_page
        .as_ref()
        .and_then(|p| project_titles.get(&plain_id(p)).cloned())
        .unwrap_or_else(|| NO_PROJECT.to_owned());
    let date = date_parts(page, "Date")
        .and_then(|(s, _)| parse_day(&s))
        .or_else(|| time.as_ref().and_then(|(s, _)| parse_day(s)));
    EntryRow {
        toggl_id: title_of(page, "Toggl Entry ID").trim().parse().ok(),
        page: Some(page.id.clone()),
        description: title_of(page, "Description"),
        start: time.as_ref().and_then(|(s, _)| parse_instant(s)),
        stop: time
            .as_ref()
            .and_then(|(_, e)| e.as_deref())
            .and_then(parse_instant),
        seconds: as_id(number(page, "Duration Seconds")).unwrap_or(0),
        date,
        project,
        project_id: as_id(number(page, "Project ID")),
        project_page,
        client: select(page, "Client").unwrap_or_default(),
        client_id: as_id(number(page, "Client ID")),
        task: title_of(page, "Task"),
        task_id: as_id(number(page, "Task ID")),
        billable: checkbox(page, "Billable"),
        tags: match page.properties.get("Tags") {
            Some(PropertyValue::MultiSelect(os)) => os.iter().map(|o| o.name.clone()).collect(),
            _ => Vec::new(),
        },
        user_id: as_id(number(page, "User ID")),
    }
}

/// Project pages by name and by Toggl project id (as text).
fn project_pages(projects: &[Page]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for p in projects {
        let name = title_of(p, "Project");
        if !name.is_empty() {
            out.insert(name, p.id.clone());
        }
        if let Some(id) = as_id(number(p, "Toggl Project ID")) {
            out.insert(id.to_string(), p.id.clone());
        }
    }
    out
}

fn row_from_toggl(
    e: &TimeEntry,
    names: &TogglNames,
    pages: &HashMap<String, String>,
    tz: Tz,
) -> EntryRow {
    let project = e.project_id.and_then(|id| names.projects.get(&id));
    let project_name = project
        .map(|p| p.name.clone())
        .or_else(|| e.project_name.clone().filter(|n| !n.is_empty()))
        .unwrap_or_else(|| NO_PROJECT.to_owned());
    let project_page = pages
        .get(&project_name)
        .or_else(|| e.project_id.and_then(|id| pages.get(&id.to_string())))
        .cloned();
    let client_id = project.and_then(|p| p.client_id);
    let client = client_id
        .and_then(|id| names.clients.get(&id))
        .map(|c| c.name.clone())
        .or_else(|| e.client_name.clone())
        .unwrap_or_default();
    EntryRow {
        toggl_id: Some(e.id),
        page: None,
        description: e.description.clone().unwrap_or_default(),
        start: Some(e.start),
        stop: e.stop,
        seconds: e.duration,
        date: Some(e.start.with_timezone(&tz).date_naive()),
        project: project_name,
        project_id: e.project_id,
        project_page,
        client,
        client_id,
        task: e.task_name.clone().unwrap_or_default(),
        task_id: e.task_id,
        billable: e.billable,
        tags: e.tags.clone(),
        user_id: e.user_id,
    }
}

fn entry_props(r: &EntryRow, workspace: &Workspace, now: DateTime<Utc>) -> Props {
    let date = r.date.map(|d| d.to_string());
    let mut name = format!("{} — {}", date.as_deref().unwrap_or("No date"), r.project);
    if !r.description.is_empty() {
        name.push_str(" — ");
        name.push_str(&cut(&r.description, NAME_DESCRIPTION));
    }
    let id = r.toggl_id.map(|i| i.to_string()).unwrap_or_default();
    BTreeMap::from([
        ("Name", Prop::Title(name)),
        ("Toggl Entry ID", Prop::Text(id)),
        ("Workspace ID", int(Some(workspace.id))),
        ("Workspace", Prop::Text(workspace.name.clone())),
        ("Project ID", int(r.project_id)),
        ("Project", Prop::Relation(r.project_page.clone())),
        ("Client ID", int(r.client_id)),
        ("Client", Prop::Select(Some(r.client.clone()))),
        ("Task ID", int(r.task_id)),
        ("Task", Prop::Text(r.task.clone())),
        ("Description", Prop::Text(r.description.clone())),
        (
            "Time",
            Prop::Date(r.start.map(|s| (instant(s), r.stop.map(instant)))),
        ),
        ("Date", Prop::Date(date.map(|d| (d, None)))),
        (
            "Duration Hours",
            Prop::Number(Some(
                (r.seconds as f64 / 3600.0 * 10_000.0).round() / 10_000.0,
            )),
        ),
        ("Duration Seconds", int(Some(r.seconds))),
        ("Billable", Prop::Checkbox(r.billable)),
        ("Tags", Prop::Multi(r.tags.clone())),
        ("User ID", int(r.user_id)),
        ("Source", Prop::Select(Some("Toggl Track".into()))),
        (SYNCED_AT, Prop::Date(Some((instant(now), None)))),
        ("Deleted in Toggl", Prop::Checkbox(false)),
    ])
}

/// The Toggl entries of a run, one per id: the latest change wins.
pub fn merge(lists: impl IntoIterator<Item = Vec<TimeEntry>>) -> Vec<TimeEntry> {
    let mut by_id: BTreeMap<i64, TimeEntry> = BTreeMap::new();
    for e in lists.into_iter().flatten() {
        match by_id.get(&e.id) {
            Some(have) if have.at > e.at || (have.at == e.at && have.is_deleted()) => {}
            _ => {
                by_id.insert(e.id, e);
            }
        }
    }
    by_id.into_values().collect()
}

pub fn plan(
    toggl: &[TimeEntry],
    names: &TogglNames,
    notion: &NotionRows,
    tz: Tz,
    now: DateTime<Utc>,
) -> Plan {
    let mut out = Plan::default();
    out.counts.seen = toggl.len();
    let pages = project_pages(&notion.projects);
    let titles: HashMap<String, String> = notion
        .projects
        .iter()
        .map(|p| (plain_id(&p.id), title_of(p, "Project")))
        .collect();

    // Entry rows by Toggl id; the oldest row wins when there are two.
    let mut existing: HashMap<String, &Page> = HashMap::new();
    let mut by_created: Vec<&Page> = notion.entries.iter().collect();
    by_created.sort_by_key(|p| p.created_time);
    for p in by_created {
        let id = title_of(p, "Toggl Entry ID").trim().to_owned();
        if !id.is_empty() {
            existing.entry(id).or_insert(p);
        }
    }

    // Rows as they will be: Notion's, with this run's changes on top.
    let mut rows: BTreeMap<String, EntryRow> = notion
        .entries
        .iter()
        .filter(|p| !checkbox(p, "Deleted in Toggl"))
        .map(|p| (p.id.clone(), row_from_page(p, &titles)))
        .collect();
    let mut new_rows: Vec<EntryRow> = Vec::new();

    for e in toggl {
        if names.workspace.id != e.workspace_id.unwrap_or(names.workspace.id) {
            continue;
        }
        let key = e.id.to_string();
        let page = existing.get(&key).copied();
        if e.is_deleted() {
            match page {
                Some(p) => {
                    out.writes.push(Write {
                        kind: Kind::Entry,
                        op: Op::Archive { page: p.id.clone() },
                        properties: json!({}),
                        label: title_of(p, "Name"),
                        changed: Vec::new(),
                    });
                    rows.remove(&p.id);
                    out.counts.entries.archived += 1;
                }
                None => out.counts.deleted_unknown += 1,
            }
            continue;
        }
        if e.is_running() {
            out.counts.running += 1;
            continue;
        }
        let mut row = row_from_toggl(e, names, &pages, tz);
        if row.project_page.is_none() && row.project != NO_PROJECT {
            out.counts.projects_without_page.insert(row.project.clone());
        }
        let props = entry_props(&row, &names.workspace, now);
        let label = match &props["Name"] {
            Prop::Title(s) => s.clone(),
            _ => String::new(),
        };
        match page {
            Some(p) => {
                row.page = Some(p.id.clone());
                let changed = changes(p, &props);
                if changed.is_empty() {
                    out.counts.entries.unchanged += 1;
                } else {
                    out.writes.push(Write {
                        kind: Kind::Entry,
                        op: Op::Update { page: p.id.clone() },
                        properties: to_json(&props),
                        label,
                        changed,
                    });
                    out.counts.entries.updated += 1;
                }
                rows.insert(p.id.clone(), row);
            }
            None => {
                out.writes.push(Write {
                    kind: Kind::Entry,
                    op: Op::Create {
                        data_source: notion.entries_source.clone(),
                        lookup: json!({ "property": "Toggl Entry ID", "rich_text": { "equals": key } }),
                    },
                    properties: to_json(&props),
                    label,
                    changed: props.keys().map(|k| (*k).to_owned()).collect(),
                });
                out.counts.entries.created += 1;
                new_rows.push(row);
            }
        }
    }

    let mut all: Vec<EntryRow> = rows.into_values().chain(new_rows).collect();
    all.sort_by_key(|r| (r.date, r.start, r.toggl_id));
    plan_projects(&all, notion, now, &mut out);
    plan_summaries(&all, notion, &titles, now, &mut out);
    out.entries = all;
    out
}

#[derive(Default)]
struct ProjectStats {
    count: usize,
    first: Option<NaiveDate>,
    last: Option<NaiveDate>,
    toggl_id: Option<i64>,
    client: String,
    billable: bool,
}

fn plan_projects(rows: &[EntryRow], notion: &NotionRows, now: DateTime<Utc>, out: &mut Plan) {
    let mut stats: HashMap<String, ProjectStats> = HashMap::new();
    for r in rows {
        let Some(pid) = &r.project_page else { continue };
        let s = stats.entry(plain_id(pid)).or_default();
        s.count += 1;
        if s.toggl_id.is_none() {
            s.toggl_id = r.project_id.filter(|id| *id != 0);
        }
        if s.client.is_empty() {
            s.client = r.client.clone();
        }
        s.billable |= r.billable;
        if let Some(d) = r.date {
            s.first = Some(s.first.map_or(d, |f| f.min(d)));
            s.last = Some(s.last.map_or(d, |l| l.max(d)));
        }
    }
    for page in &notion.projects {
        let Some(s) = stats.get(&plain_id(&page.id)) else {
            continue;
        };
        let props: Props = BTreeMap::from([
            ("Toggl Project ID", int(s.toggl_id)),
            ("Client", Prop::Select(Some(s.client.clone()))),
            ("Active", Prop::Checkbox(true)),
            ("Billable Default", Prop::Checkbox(s.billable)),
            ("Entries Count", int(Some(s.count as i64))),
            (
                "First Entry",
                Prop::Date(s.first.map(|d| (d.to_string(), None))),
            ),
            (
                "Last Entry",
                Prop::Date(s.last.map(|d| (d.to_string(), None))),
            ),
            (SYNCED_AT, Prop::Date(Some((instant(now), None)))),
        ]);
        let changed = changes(page, &props);
        if changed.is_empty() {
            out.counts.projects.unchanged += 1;
            continue;
        }
        out.counts.projects.updated += 1;
        out.writes.push(Write {
            kind: Kind::Project,
            op: Op::Update {
                page: page.id.clone(),
            },
            properties: to_json(&props),
            label: title_of(page, "Project"),
            changed,
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Period {
    Day,
    Week,
    Month,
}

impl Period {
    const ALL: [Period; 3] = [Period::Day, Period::Week, Period::Month];

    fn name(self) -> &'static str {
        match self {
            Period::Day => "Day",
            Period::Week => "Week",
            Period::Month => "Month",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.name() == s)
    }

    /// Start, end, year, ISO week and month of the period `d` falls in.
    fn window(self, d: NaiveDate) -> (NaiveDate, NaiveDate, i32, Option<u32>, u32) {
        let iso = d.iso_week();
        match self {
            Period::Day => (d, d, d.year(), Some(iso.week()), d.month()),
            Period::Week => {
                let start = d - TimeDelta::days(i64::from(d.weekday().num_days_from_monday()));
                (
                    start,
                    start + TimeDelta::days(6),
                    iso.year(),
                    Some(iso.week()),
                    start.month(),
                )
            }
            Period::Month => {
                let start = d.with_day(1).expect("day 1");
                let next = if d.month() == 12 {
                    NaiveDate::from_ymd_opt(d.year() + 1, 1, 1)
                } else {
                    NaiveDate::from_ymd_opt(d.year(), d.month() + 1, 1)
                }
                .expect("valid month");
                (start, next - TimeDelta::days(1), d.year(), None, d.month())
            }
        }
    }
}

fn plan_summaries(
    rows: &[EntryRow],
    notion: &NotionRows,
    titles: &HashMap<String, String>,
    now: DateTime<Utc>,
    out: &mut Plan,
) {
    // Existing summary rows by (project page, period, start), and the
    // project label each project's rows already use.
    let mut existing: HashMap<(String, Period, NaiveDate), &Page> = HashMap::new();
    let mut labels: HashMap<String, String> = HashMap::new();
    for s in &notion.summaries {
        let Some(pid) = first_relation(s, "Project Page") else {
            continue;
        };
        let pid = plain_id(&pid);
        if let Some(l) = select(s, "Project") {
            labels.entry(pid.clone()).or_insert(l);
        }
        let period = select(s, "Period Type").and_then(|p| Period::parse(&p));
        let start = date_parts(s, "Period Start").and_then(|(d, _)| parse_day(&d));
        if let (Some(period), Some(start)) = (period, start) {
            existing.entry((pid, period, start)).or_insert(s);
        }
    }

    let mut groups: BTreeMap<(String, Period, NaiveDate), (String, usize)> = BTreeMap::new();
    for r in rows {
        let (Some(pid), Some(d)) = (&r.project_page, r.date) else {
            continue;
        };
        for p in Period::ALL {
            let (start, ..) = p.window(d);
            groups
                .entry((plain_id(pid), p, start))
                .or_insert_with(|| (pid.clone(), 0))
                .1 += 1;
        }
    }

    for ((pid, period, start), (page_id, count)) in groups {
        let name = titles
            .get(&pid)
            .cloned()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Unknown Project".into());
        let label = labels.get(&pid).cloned().unwrap_or_else(|| name.clone());
        let (start, end, year, week, month) = period.window(start);
        let title = format!("{name} — {} — {start}", period.name());
        let props: Props = BTreeMap::from([
            ("Name", Prop::Title(title.clone())),
            ("Project Page", Prop::Relation(Some(page_id.clone()))),
            ("Project", Prop::Select(Some(label))),
            ("Period Type", Prop::Select(Some(period.name().into()))),
            ("Period Start", day(start)),
            ("Period End", day(end)),
            ("Year", int(Some(i64::from(year)))),
            ("ISO Week", int(week.map(i64::from))),
            ("Month", int(Some(i64::from(month)))),
            ("Entries Count", int(Some(count as i64))),
            (SYNCED_AT, Prop::Date(Some((instant(now), None)))),
        ]);
        match existing.get(&(pid, period, start)) {
            Some(page) => {
                let changed = changes(page, &props);
                if changed.is_empty() {
                    out.counts.summaries.unchanged += 1;
                    continue;
                }
                out.counts.summaries.updated += 1;
                out.writes.push(Write {
                    kind: Kind::Summary,
                    op: Op::Update {
                        page: page.id.clone(),
                    },
                    properties: to_json(&props),
                    label: title,
                    changed,
                });
            }
            None => {
                out.counts.summaries.created += 1;
                out.writes.push(Write {
                    kind: Kind::Summary,
                    op: Op::Create {
                        data_source: notion.summaries_source.clone(),
                        lookup: json!({ "and": [
                            { "property": "Project Page", "relation": { "contains": page_id } },
                            { "property": "Period Type", "select": { "equals": period.name() } },
                            { "property": "Period Start", "date": { "equals": start.to_string() } },
                        ] }),
                    },
                    properties: to_json(&props),
                    label: title,
                    changed: props.keys().map(|k| (*k).to_owned()).collect(),
                });
            }
        }
    }
}
