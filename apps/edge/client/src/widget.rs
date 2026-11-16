//! The Today widget (ADR 0027): what it shows, worked out here from the
//! same cached views and preferences the dashboard reads, so the widget and
//! the app's Today screen never disagree. The widget itself (WidgetKit on
//! macOS) only draws a [`Snapshot`] and hands taps back as files:
//!
//! - `today.json`: the snapshot, written by the app ([`Widget::write`]).
//!   It holds every filter's board, so a tap on the widget's filter
//!   buttons shows at once without the app.
//! - `state.json`: a filter chosen on the widget (project filter, Mine or
//!   Everyone) that the app has not taken yet ([`Widget::choice`]). The
//!   filter is one for the app and every widget: the app's project filter
//!   and Today's Mine / Others / Everyone (`ui.focus`, `ui.todayScope`).
//!   The snapshot says which is chosen; a choice on the widget goes into
//!   the preferences ([`apply_choice`]), so the window follows it.
//! - `actions/*.json`: status-icon taps, written by the widget and taken
//!   by the app ([`Widget::take_actions`]), which makes them queued writes
//!   like any other change ([`Widget::step`]).
//! - `held.json`: the tasks finished from the widget that keep their place
//!   for a while ([`HOLD`]), so a second tap takes one back even after the
//!   app stopped in between (Android's background refresh, [`refresh`]).
//!
//! The rules mirror `ui/app/today.js` and `ui/app/model.js`: which tasks are
//! overdue, due today, in progress or up next, their order, the project
//! filter, Mine, and which calendar entries show.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use atrium_core::api::{MeetingItem, ProjectsResponse, TaskItem, TaskProgress, UpdateTaskRequest};
use atrium_core::model::{Priority, ProjectId, TaskSize, TaskStatus};
use chrono::{DateTime, Days, NaiveDate, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::prefs::{Prefs, PrefsStore};
use crate::views::{ViewData, ViewKey};
use crate::{Connection, Dashboard};

/// The snapshot's format; the widget ignores a snapshot it does not know.
pub const VERSION: u32 = 2;
/// The most task rows a layout shows (eight on the large and extra large
/// widgets; the medium one shows four across the full width, three beside
/// the day).
pub const ROWS: usize = 8;
/// The most calendar entries a board carries (the day column shows three
/// of those still to come when it is drawn).
pub const ENTRIES: usize = 6;
/// How long a task finished from the widget keeps its place, struck
/// through, so a second tap can take it back.
pub const HOLD: TimeDelta = TimeDelta::minutes(15);
/// After this long without reaching the hub, the widget says "as of".
pub const STALE_AFTER: TimeDelta = TimeDelta::minutes(30);
/// How deep a subtask's parents are followed (as the app does).
const MAX_DEPTH: usize = 12;
/// The project filter that shows everything.
pub const EVERYTHING: &str = "all";
/// The app's project filter when it is none of the widget's steps (some
/// projects picked one by one).
pub const CUSTOM: &str = "custom";

/// Whose tasks, as Today's Mine / Others / Everyone (the widget's chip
/// switches between Mine and Everyone).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    #[default]
    Mine,
    Others,
    Everyone,
}

impl Scope {
    pub const ALL: [Scope; 3] = [Scope::Mine, Scope::Others, Scope::Everyone];

    fn name(self) -> &'static str {
        match self {
            Self::Mine => "mine",
            Self::Others => "others",
            Self::Everyone => "everyone",
        }
    }

    /// As the app keeps it in `ui.todayScope` (`mine`, `others`, `all`).
    pub fn from_ui(ui: &Map<String, Value>) -> Self {
        match ui.get("todayScope").and_then(Value::as_str) {
            Some("others") => Self::Others,
            Some("all") => Self::Everyone,
            _ => Self::Mine,
        }
    }

    pub fn ui_name(self) -> &'static str {
        match self {
            Self::Mine => "mine",
            Self::Others => "others",
            Self::Everyone => "all",
        }
    }
}

/// A filter chosen on the widget, not yet taken by the app (`state.json`,
/// written by the widget).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WidgetState {
    #[serde(default)]
    pub filter: String,
    #[serde(default)]
    pub scope: Scope,
}

/// The board for a filter and a scope, as the snapshot names it.
pub fn board_key(filter: &str, scope: Scope) -> String {
    format!("{filter}|{}", scope.name())
}

/// One step of the widget's project filter: everything, an account, or a
/// group of projects, as the app's project filter lists them.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Filter {
    /// `all`, `a:<account>`, `g:<group id>`, or `custom` for the app's
    /// filter when it is none of those.
    pub id: String,
    /// What the button says: `Everything`, `Work`, a group's name.
    pub label: String,
    /// The projects it shows; empty for everything.
    #[serde(skip)]
    pub projects: Vec<ProjectId>,
}

/// Which list a task row comes from, in the order the widget shows them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Overdue,
    Today,
    InProgress,
    UpNext,
}

/// One task row.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Row {
    /// The task's ref: what a tap opens and the status icon steps. Never
    /// shown.
    #[serde(rename = "ref")]
    pub task_ref: String,
    pub title: String,
    /// The project's name as Atrium shows it (its alias).
    pub project: String,
    /// The project's colour slot, 1 to 8 (`--p1` … `--p8`).
    pub color: u8,
    pub group: Group,
    /// `Overdue` or `Today`, when it applies.
    pub label: Option<&'static str>,
    pub size: Option<TaskSize>,
    pub status: TaskStatus,
    /// A parent task's subtasks done, of all.
    pub progress: Option<TaskProgress>,
    /// It has subtasks: the icon fills with them and opens the task.
    pub parent: bool,
    /// The status icon steps it (writable, not a parent).
    pub steps: bool,
    /// Finished from the widget a moment ago: drawn struck through in its
    /// old place, and a tap takes it back to `was`.
    pub done_here: bool,
    pub was: Option<TaskStatus>,
}

/// One calendar entry for the day column.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    pub title: String,
    /// Unix seconds.
    pub start: i64,
    pub end: i64,
    /// Its project's colour slot; none for the calendar colour.
    pub color: Option<u8>,
}

/// What one filter and scope show.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Board {
    /// The first [`ROWS`] tasks, in order.
    pub rows: Vec<Row>,
    /// How many tasks there are in all (for "+N more").
    pub total: usize,
    /// Today's timed entries that had not ended when this was made,
    /// earliest first.
    pub entries: Vec<Entry>,
}

/// Everything the widget draws (`today.json`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Snapshot {
    pub version: u32,
    /// Paired with a hub; otherwise the widget says "Open Atrium to
    /// connect".
    pub paired: bool,
    /// Today, in the hub's time zone.
    pub date: NaiveDate,
    /// `Thursday`.
    pub weekday: String,
    /// `13 November`.
    pub day: String,
    /// The last time the hub answered (Unix seconds).
    pub synced_at: Option<i64>,
    /// When the widget starts saying "as of" (Unix seconds).
    pub stale_after: Option<i64>,
    /// The hub could not be reached the last time the app tried.
    pub offline: bool,
    /// The device may read calendar entries.
    pub calendar: bool,
    pub filters: Vec<Filter>,
    /// The filter chosen in the app or on a widget: a filter's id, and
    /// whose tasks.
    pub filter: String,
    pub scope: Scope,
    /// By [`board_key`].
    pub boards: BTreeMap<String, Board>,
}

/// A status-icon tap from the widget (`actions/<name>.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Action {
    #[serde(rename = "ref")]
    pub task_ref: String,
}

/// A task finished from the widget, kept in place for [`HOLD`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Held {
    pub was: TaskStatus,
    /// The database's own name for the old status, to restore it exactly.
    pub was_option: Option<String>,
    pub until: DateTime<Utc>,
    /// The task as it was before, for its place and its row.
    pub task: TaskItem,
}

/// What a snapshot is built from: the cached views (with unconfirmed
/// writes applied), the preferences and the connection.
#[derive(Debug, Clone, Default)]
pub struct Input {
    pub today: Option<NaiveDate>,
    pub me: Option<String>,
    /// Every task the views know, newest copy first-seen order (as the
    /// app's `mergeTasks`).
    pub tasks: Vec<TaskItem>,
    pub projects: Option<ProjectsResponse>,
    pub meetings: Vec<MeetingItem>,
    pub calendar: bool,
    pub prefs: Prefs,
    pub paired: bool,
    pub synced_at: Option<DateTime<Utc>>,
    pub offline: bool,
}

impl Input {
    /// Reads the dashboard's cached views, as the app's screens see them.
    pub fn from_dashboard(dash: &Dashboard, prefs: Prefs, connection: &Connection) -> Self {
        let data = |k: &ViewKey| dash.view(k).data;
        let today = match data(&ViewKey::Today) {
            Some(ViewData::Today(v)) => Some(v),
            _ => None,
        };
        let projects = match data(&ViewKey::Projects) {
            Some(ViewData::Projects(v)) => Some(v.directory),
            _ => None,
        };
        let mut lists: Vec<Vec<TaskItem>> = Vec::new();
        if let Some(ViewData::Review(r)) = data(&ViewKey::Review) {
            lists.push(r.done);
            lists.push(r.flagged.into_iter().map(|f| f.task).collect());
        }
        let mut keys: Vec<ViewKey> = dash
            .keys()
            .into_iter()
            .filter(|k| matches!(k, ViewKey::Project(_)))
            .collect();
        keys.sort_by_key(ViewKey::name);
        for k in keys {
            if let Some(ViewData::Project(p)) = data(&k) {
                lists.push(p.tasks);
            }
        }
        if let Some(t) = &today {
            lists.push(t.tasks.clone());
        }
        if let Some(ViewData::Tasks(t)) = data(&ViewKey::Tasks) {
            lists.push(t.tasks);
        }
        let synced = [ViewKey::Today, ViewKey::Tasks]
            .iter()
            .filter_map(|k| dash.view(k).synced_at)
            .max();
        Self {
            today: today.as_ref().map(|t| t.date),
            me: projects
                .as_ref()
                .and_then(|p| p.me.clone())
                .or_else(|| today.as_ref().and_then(|t| t.me.clone())),
            tasks: merge_tasks(lists),
            projects,
            meetings: today
                .as_ref()
                .map(|t| t.meetings.clone())
                .unwrap_or_default(),
            calendar: today.as_ref().is_some_and(|t| t.calendar),
            prefs,
            paired: connection.configured,
            synced_at: connection.synced_at.max(synced),
            offline: connection.reachable == Some(false),
        }
    }
}

/// One list of every task, as the app's `mergeTasks`: a later list's copy
/// wins, a task keeps the place it was first seen in.
pub fn merge_tasks(lists: Vec<Vec<TaskItem>>) -> Vec<TaskItem> {
    let mut out: Vec<TaskItem> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for t in lists.into_iter().flatten() {
        match at.get(&t.task_ref) {
            Some(&i) => out[i] = t,
            None => {
                at.insert(t.task_ref.clone(), out.len());
                out.push(t);
            }
        }
    }
    out
}

/// A project as Atrium shows it (`projectsOf` in the UI).
#[derive(Debug, Clone)]
struct Project {
    name: String,
    account: String,
    color: u8,
    group: Option<String>,
    archived: bool,
    people: Vec<String>,
    writable: bool,
}

/// The app's colour for a project without one: a hash of its id, as
/// `hue()` in `ui/app/format.js` (over UTF-16 code units).
pub fn hue(id: &str) -> u8 {
    let mut h: u32 = 0;
    for c in id.chars() {
        let mut buf = [0u16; 2];
        let unit = c.encode_utf16(&mut buf)[0];
        h = h.wrapping_mul(31).wrapping_add(u32::from(unit));
    }
    (h % 8) as u8 + 1
}

fn rank(p: Option<Priority>) -> u8 {
    match p {
        Some(Priority::Urgent) => 0,
        Some(Priority::High) => 1,
        Some(Priority::Medium) => 2,
        Some(Priority::Low) => 3,
        None => 4,
    }
}

fn is_open(s: &Option<TaskStatus>) -> bool {
    !matches!(s, Some(TaskStatus::Done | TaskStatus::Cancelled))
}

/// The status box's step forward, as `stepOf` in `ui/app/parts.js`.
pub fn step_of(s: Option<TaskStatus>) -> TaskStatus {
    match s.unwrap_or(TaskStatus::Todo) {
        TaskStatus::InProgress => TaskStatus::Done,
        TaskStatus::Cancelled => TaskStatus::Todo,
        TaskStatus::Todo | TaskStatus::Blocked | TaskStatus::Done => TaskStatus::InProgress,
    }
}

/// A group (id, name), or None for the projects outside a group, and its
/// live project ids in order.
type Part = (Option<(String, String)>, Vec<String>);

struct Model<'a> {
    projects: HashMap<&'a str, Project>,
    /// Account → its live projects in sidebar order.
    tree: Vec<(String, Vec<Part>)>,
    by_ref: HashMap<&'a str, &'a TaskItem>,
    me: Option<&'a str>,
    mine_rule: bool,
}

impl<'a> Model<'a> {
    fn new(input: &'a Input) -> Self {
        let mut projects = HashMap::new();
        let mut order: Vec<&str> = Vec::new();
        if let Some(dir) = &input.projects {
            for p in &dir.projects {
                let pref = input.prefs.projects.get(&p.id).cloned().unwrap_or_default();
                let own: Vec<_> = dir
                    .databases
                    .iter()
                    .filter(|d| p.databases.contains(&d.db_ref))
                    .collect();
                let first = own
                    .iter()
                    .find(|d| Some(&d.db_ref) == p.databases.first())
                    .or(own.first());
                let group = pref
                    .group
                    .filter(|g| input.prefs.groups.iter().any(|x| &x.id == g));
                projects.insert(
                    p.id.as_str(),
                    Project {
                        name: pref
                            .alias
                            .filter(|a| !a.is_empty())
                            .unwrap_or_else(|| p.name.clone()),
                        account: p
                            .account
                            .clone()
                            .or_else(|| first.map(|d| d.account.clone()))
                            .unwrap_or_default(),
                        color: pref.color.unwrap_or_else(|| hue(&p.id)),
                        group,
                        archived: p.archived,
                        people: p.people.clone(),
                        writable: own.iter().any(|d| d.writable),
                    },
                );
                order.push(p.id.as_str());
            }
        }
        // Accounts (work first, then by name), each with its groups, then
        // its projects outside a group (`treeOf`).
        let live: Vec<&str> = order
            .iter()
            .copied()
            .filter(|id| !projects[id].archived)
            .collect();
        let mut accounts: Vec<String> = live
            .iter()
            .map(|id| projects[id].account.clone())
            .chain(input.prefs.groups.iter().map(|g| g.account.clone()))
            .filter(|a| !a.is_empty())
            .collect();
        accounts.sort_by(|a, b| match (a.as_str(), b.as_str()) {
            ("work", "work") => std::cmp::Ordering::Equal,
            ("work", _) => std::cmp::Ordering::Less,
            (_, "work") => std::cmp::Ordering::Greater,
            _ => a.cmp(b),
        });
        accounts.dedup();
        let tree = accounts
            .into_iter()
            .map(|account| {
                let ps: Vec<&str> = live
                    .iter()
                    .copied()
                    .filter(|id| projects[id].account == account)
                    .collect();
                let mut parts: Vec<Part> = input
                    .prefs
                    .groups
                    .iter()
                    .filter(|g| g.account == account)
                    .map(|g| {
                        let members = ps
                            .iter()
                            .filter(|id| projects[*id].group.as_deref() == Some(g.id.as_str()))
                            .map(|id| (*id).to_owned())
                            .collect();
                        (Some((g.id.clone(), g.name.clone())), members)
                    })
                    .collect();
                let grouped: HashSet<&str> = input
                    .prefs
                    .groups
                    .iter()
                    .filter(|g| g.account == account)
                    .map(|g| g.id.as_str())
                    .collect();
                let loose = ps
                    .iter()
                    .filter(|id| {
                        projects[*id]
                            .group
                            .as_deref()
                            .is_none_or(|g| !grouped.contains(g))
                    })
                    .map(|id| (*id).to_owned())
                    .collect();
                parts.push((None, loose));
                (account, parts)
            })
            .collect();
        let ui = &input.prefs.ui;
        Self {
            projects,
            tree,
            by_ref: input
                .tasks
                .iter()
                .map(|t| (t.task_ref.as_str(), t))
                .collect(),
            me: input.me.as_deref(),
            mine_rule: ui.get("mineRule") != Some(&Value::Bool(false)),
        }
    }

    /// The widget's filter steps: everything, then each account and its
    /// groups, in the project filter's order. An account or group without
    /// live projects is left out, as the app's filter menu does.
    fn filters(&self) -> Vec<Filter> {
        let mut out = vec![Filter {
            id: EVERYTHING.into(),
            label: "Everything".into(),
            projects: Vec::new(),
        }];
        for (account, parts) in &self.tree {
            let every: Vec<String> = parts.iter().flat_map(|(_, ps)| ps.clone()).collect();
            if every.is_empty() {
                continue;
            }
            let mut label = account.clone();
            if let Some(c) = label.get_mut(0..1) {
                c.make_ascii_uppercase();
            }
            out.push(Filter {
                id: format!("a:{account}"),
                label,
                projects: every,
            });
            for (g, ps) in parts {
                if let Some((id, name)) = g
                    && !ps.is_empty()
                {
                    out.push(Filter {
                        id: format!("g:{id}"),
                        label: name.clone(),
                        projects: ps.clone(),
                    });
                }
            }
        }
        out
    }

    /// The filter step the app's project filter (`ui.focus`) is, or a
    /// [`CUSTOM`] one added for it: (its id, the steps with it).
    fn chosen(&self, focus: &[ProjectId]) -> (String, Vec<Filter>) {
        let mut filters = self.filters();
        let live: HashSet<&str> = focus
            .iter()
            .map(String::as_str)
            .filter(|id| self.projects.get(id).is_some_and(|p| !p.archived))
            .collect();
        if focus.is_empty() {
            return (EVERYTHING.into(), filters);
        }
        if let Some(f) = filters.iter().skip(1).find(|f| {
            f.projects.len() == live.len() && f.projects.iter().all(|p| live.contains(p.as_str()))
        }) {
            return (f.id.clone(), filters);
        }
        filters.push(Filter {
            id: CUSTOM.into(),
            label: self.focus_label(&live),
            projects: focus.to_vec(),
        });
        (CUSTOM.into(), filters)
    }

    /// What the app's filter button says (`focusLabel`): whole accounts,
    /// whole groups, then single projects.
    fn focus_label(&self, focus: &HashSet<&str>) -> String {
        let mut names: Vec<String> = Vec::new();
        let name = |id: &String| self.projects[id.as_str()].name.clone();
        for (account, parts) in &self.tree {
            let every: Vec<&String> = parts.iter().flat_map(|(_, ps)| ps).collect();
            if !every.is_empty() && every.iter().all(|p| focus.contains(p.as_str())) {
                let mut label = account.clone();
                if let Some(c) = label.get_mut(0..1) {
                    c.make_ascii_uppercase();
                }
                names.push(label);
                continue;
            }
            for (g, ps) in parts {
                match g {
                    Some((_, gname))
                        if !ps.is_empty() && ps.iter().all(|p| focus.contains(p.as_str())) =>
                    {
                        names.push(gname.clone());
                    }
                    _ => names.extend(ps.iter().filter(|p| focus.contains(p.as_str())).map(name)),
                }
            }
        }
        match names.len() {
            0 => "No projects".into(),
            1 | 2 => names.join(", "),
            n => format!("{} +{}", names[..2].join(", "), n - 2),
        }
    }

    /// Not archived, and shown by the filter. A task or entry without a
    /// known project belongs to its account (`inFocus`).
    fn in_focus(&self, focus: &[ProjectId], project: Option<&str>, account: &str) -> bool {
        if let Some(p) = project.and_then(|p| self.projects.get(p))
            && p.archived
        {
            return false;
        }
        if focus.is_empty() {
            return true;
        }
        match project.filter(|p| self.projects.contains_key(p)) {
            Some(p) => focus.iter().any(|f| f == p),
            None => focus.iter().any(|f| {
                self.projects
                    .get(f.as_str())
                    .is_some_and(|p| p.account == account)
            }),
        }
    }

    /// Assigned to someone else (`isOthers`).
    fn is_others(&self, t: &TaskItem) -> bool {
        !t.assignees.is_empty()
            && self
                .me
                .is_none_or(|me| !t.assignees.iter().any(|x| x == me))
    }

    /// Assigned to you, or unassigned in a writable project without a
    /// people field (the "mine" setting), as `isMine`.
    fn is_mine(&self, t: &TaskItem) -> bool {
        let a = &t.assignees;
        if let Some(me) = self.me
            && a.iter().any(|x| x == me)
        {
            return true;
        }
        if self.me.is_none() && a.is_empty() {
            return true;
        }
        let p = t.project.as_deref().and_then(|p| self.projects.get(p));
        self.mine_rule && a.is_empty() && p.is_some_and(|p| p.people.is_empty() && p.writable)
    }

    /// The refs of a task's parents, nearest last (`chainOf`).
    fn chain(&self, t: &TaskItem) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut next = t.parent.as_ref().map(|p| p.task_ref.clone());
        while let Some(r) = next {
            if out.len() >= MAX_DEPTH || out.contains(&r) {
                break;
            }
            next = self
                .by_ref
                .get(r.as_str())
                .and_then(|full| full.parent.as_ref().map(|p| p.task_ref.clone()));
            out.push(r);
        }
        out
    }

    /// A subtask is left out where its parent is in the same list
    /// (`rootsOf`).
    fn roots<'t>(&self, list: Vec<&'t TaskItem>) -> Vec<&'t TaskItem> {
        let refs: HashSet<&str> = list.iter().map(|t| t.task_ref.as_str()).collect();
        list.into_iter()
            .filter(|t| !self.chain(t).iter().any(|a| refs.contains(a.as_str())))
            .collect()
    }

    fn project(&self, id: Option<&str>) -> (String, u8) {
        match id.and_then(|i| self.projects.get(i)) {
            Some(p) => (p.name.clone(), p.color),
            None => (
                id.filter(|i| !i.is_empty())
                    .unwrap_or("No project")
                    .to_owned(),
                8,
            ),
        }
    }
}

/// Today's lists, in the widget's order: overdue, due today, in progress,
/// up next, each sorted and with subtasks under a parent in the same list
/// left out. `tasks` are the open ones the filter and scope let through.
pub fn ordered<'t>(
    tasks: &[&'t TaskItem],
    today: NaiveDate,
    roots: impl Fn(Vec<&'t TaskItem>) -> Vec<&'t TaskItem>,
) -> Vec<(Group, &'t TaskItem)> {
    let cur = |t: &TaskItem| t.status.clone().unwrap_or(TaskStatus::Todo);
    let week = today + Days::new(7);
    let by_due = |a: &&TaskItem, b: &&TaskItem| {
        let due = |t: &TaskItem| t.due.map_or("9".to_owned(), |d| d.to_string());
        due(a)
            .cmp(&due(b))
            .then(rank(a.priority).cmp(&rank(b.priority)))
    };
    let by_pri = |a: &&TaskItem, b: &&TaskItem| {
        rank(a.priority)
            .cmp(&rank(b.priority))
            .then(b.updated_at.cmp(&a.updated_at))
    };
    let mut overdue: Vec<&TaskItem> = tasks
        .iter()
        .copied()
        .filter(|t| t.due.is_some_and(|d| d < today))
        .collect();
    overdue.sort_by(by_due);
    let mut due_today: Vec<&TaskItem> = tasks
        .iter()
        .copied()
        .filter(|t| t.due == Some(today))
        .collect();
    due_today.sort_by(by_pri);
    // Dated within the week: those are on Today's "Next 7 days", not here.
    let dated = |t: &TaskItem| t.due.is_some_and(|d| d <= week);
    let mut in_progress: Vec<&TaskItem> = tasks
        .iter()
        .copied()
        .filter(|t| cur(t) == TaskStatus::InProgress && !dated(t))
        .collect();
    in_progress.sort_by(by_pri);
    let mut next: Vec<&TaskItem> = tasks
        .iter()
        .copied()
        .filter(|t| cur(t) == TaskStatus::Todo && t.due.is_none() && rank(t.priority) <= 1)
        .collect();
    next.sort_by(by_pri);
    [
        (Group::Overdue, overdue),
        (Group::Today, due_today),
        (Group::InProgress, in_progress),
        (Group::UpNext, next),
    ]
    .into_iter()
    .flat_map(|(g, list)| roots(list).into_iter().map(move |t| (g, t)))
    .collect()
}

/// Builds the snapshot: every filter's board, for Mine and Everyone.
/// `held` are tasks finished from the widget that keep their place.
pub fn build(input: &Input, held: &HashMap<String, Held>, now: DateTime<Utc>) -> Snapshot {
    let model = Model::new(input);
    let today = input.today.unwrap_or_else(|| now.date_naive());
    // A held task that is done counts as it was before, so it keeps its
    // place, also once the open lists have dropped it; one that is open
    // again (refused, changed elsewhere) is shown as it is.
    let live: HashMap<&str, &TaskItem> = input
        .tasks
        .iter()
        .map(|t| (t.task_ref.as_str(), t))
        .collect();
    let held: HashMap<&str, &Held> = held
        .iter()
        .filter(|(r, _)| live.get(r.as_str()).is_none_or(|t| !is_open(&t.status)))
        .map(|(r, h)| (r.as_str(), h))
        .collect();
    let gone = held
        .iter()
        .filter(|(r, _)| !live.contains_key(*r))
        .map(|(_, h)| &h.task);
    let tasks: Vec<&TaskItem> = input
        .tasks
        .iter()
        .map(|t| held.get(t.task_ref.as_str()).map_or(t, |h| &h.task))
        .chain(gone)
        .filter(|t| is_open(&t.status) && !t.task_ref.starts_with("new:"))
        .collect();
    let ui = &input.prefs.ui;
    let off: Vec<&str> = ui
        .get("calOff")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let long_back = ui.get("longBack") != Some(&Value::Bool(false));
    let focus: Vec<ProjectId> = ui
        .get("focus")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let (filter, filters) = model.chosen(&focus);
    let mut boards = BTreeMap::new();
    for f in &filters {
        let entries = entries(input, &model, &f.projects, &off, long_back, today, now);
        for scope in Scope::ALL {
            let shown: Vec<&TaskItem> = tasks
                .iter()
                .copied()
                .filter(|t| model.in_focus(&f.projects, t.project.as_deref(), &t.account))
                .filter(|t| match scope {
                    Scope::Mine => model.is_mine(t),
                    Scope::Others => model.is_others(t),
                    Scope::Everyone => true,
                })
                .collect();
            let list = ordered(&shown, today, |l| model.roots(l));
            let rows = list
                .iter()
                .take(ROWS)
                .map(|(g, t)| row(&model, *g, t, held.get(t.task_ref.as_str()).copied()))
                .collect();
            boards.insert(
                board_key(&f.id, scope),
                Board {
                    rows,
                    total: list.len(),
                    entries: entries.clone(),
                },
            );
        }
    }
    let synced_at = input.synced_at.map(|t| t.timestamp());
    Snapshot {
        version: VERSION,
        paired: input.paired,
        date: today,
        weekday: today.format("%A").to_string(),
        day: today.format("%-d %B").to_string(),
        synced_at,
        stale_after: input.synced_at.map(|t| (t + STALE_AFTER).timestamp()),
        offline: input.offline,
        calendar: input.calendar,
        filters,
        filter,
        scope: Scope::from_ui(ui),
        boards,
    }
}

/// Puts a filter chosen on the widget into the preferences, as the app's
/// project filter and Today's scope. False when nothing changes. A
/// [`CUSTOM`] or unknown filter keeps the app's projects.
pub fn apply_choice(input: &Input, prefs: &mut Prefs, choice: &WidgetState) -> bool {
    let before = prefs.ui.clone();
    let model = Model::new(input);
    if choice.filter == EVERYTHING {
        prefs.ui.insert("focus".into(), Value::Array(Vec::new()));
    } else if let Some(f) = model.filters().into_iter().find(|f| f.id == choice.filter) {
        let ids = f.projects.into_iter().map(Value::String).collect();
        prefs.ui.insert("focus".into(), Value::Array(ids));
    }
    prefs
        .ui
        .insert("todayScope".into(), choice.scope.ui_name().into());
    prefs.ui != before
}

fn row(model: &Model, group: Group, t: &TaskItem, held: Option<&Held>) -> Row {
    let (project, color) = model.project(t.project.as_deref());
    let parent = !t.subtasks.is_empty();
    Row {
        task_ref: t.task_ref.clone(),
        title: if t.title.trim().is_empty() {
            "Untitled".into()
        } else {
            t.title.clone()
        },
        project,
        color,
        group,
        label: match group {
            Group::Overdue => Some("Overdue"),
            Group::Today => Some("Today"),
            _ => None,
        },
        size: t.size,
        status: if held.is_some() {
            TaskStatus::Done
        } else {
            t.status.clone().unwrap_or(TaskStatus::Todo)
        },
        progress: t.progress.filter(|_| parent),
        parent,
        steps: t.writable && !parent,
        done_here: held.is_some(),
        was: held.map(|h| h.was.clone()),
    }
}

/// Today's timed entries the filter and the calendar switches let through
/// and that have not ended, without long background entries (as Today's
/// "left on the calendar").
fn entries(
    input: &Input,
    model: &Model,
    focus: &[ProjectId],
    off: &[&str],
    long_back: bool,
    today: NaiveDate,
    now: DateTime<Utc>,
) -> Vec<Entry> {
    let mut list: Vec<&MeetingItem> = input
        .meetings
        .iter()
        .filter(|m| !m.all_day && m.start_date <= today && today <= m.end_date)
        .filter(|m| !off.contains(&m.calendar.as_str()))
        .filter(|m| model.in_focus(focus, m.project.as_deref(), &m.account))
        .filter(|m| {
            !(long_back
                && m.meeting_ref.starts_with("google:")
                && m.end - m.start >= TimeDelta::hours(6))
        })
        .filter(|m| m.end > now)
        .collect();
    list.sort_by_key(|m| (m.start, m.end));
    list.into_iter()
        .take(ENTRIES)
        .map(|m| Entry {
            title: m.title.clone(),
            start: m.start.timestamp(),
            end: m.end.timestamp(),
            color: m
                .project
                .as_deref()
                .and_then(|p| model.projects.get(p))
                .map(|p| p.color),
        })
        .collect()
}

/// The widget's folder in the app's data folder, and the tasks finished
/// from it that keep their place.
pub struct Widget {
    dir: PathBuf,
    held: Mutex<HashMap<String, Held>>,
    /// The last snapshot written, to write and reload only on a change.
    last: Mutex<Option<Snapshot>>,
}

/// What [`Widget::write`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    Unchanged,
    /// Only the sync time moved: the file is new, the widget need not
    /// redraw.
    Quiet,
    Changed,
}

impl Widget {
    pub fn new(dir: PathBuf) -> Self {
        let held = std::fs::read(dir.join("held.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            dir,
            held: Mutex::new(held),
            last: Mutex::new(None),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn actions_dir(&self) -> PathBuf {
        self.dir.join("actions")
    }

    /// Keeps the holds in `held.json`, for the next app (or background
    /// refresh) that runs.
    fn save_held(&self, held: &HashMap<String, Held>) {
        let path = self.dir.join("held.json");
        let saved = if held.is_empty() {
            std::fs::remove_file(&path).or_else(|e| match e.kind() {
                io::ErrorKind::NotFound => Ok(()),
                _ => Err(e),
            })
        } else {
            let tmp = self.dir.join("held.json.tmp");
            std::fs::create_dir_all(&self.dir)
                .and_then(|()| std::fs::write(&tmp, serde_json::to_vec(held)?))
                .and_then(|()| std::fs::rename(&tmp, &path))
        };
        if let Err(e) = saved {
            tracing::warn!(error = %e, "cannot keep the widget's finished tasks");
        }
    }

    /// Builds the snapshot now, dropping holds that ran out.
    pub fn snapshot(&self, input: &Input, now: DateTime<Utc>) -> Snapshot {
        let mut held = self.held.lock().expect("held lock");
        let before = held.len();
        held.retain(|_, h| h.until > now);
        if held.len() != before {
            self.save_held(&held);
        }
        build(input, &held, now)
    }

    /// Writes `today.json` when it differs from the last one written.
    pub fn write(&self, snapshot: &Snapshot) -> io::Result<Written> {
        let mut last = self.last.lock().expect("last lock");
        let quiet = |s: &Snapshot| Snapshot {
            synced_at: None,
            stale_after: None,
            ..s.clone()
        };
        let what = match last.as_ref() {
            Some(l) if l == snapshot => return Ok(Written::Unchanged),
            Some(l) if quiet(l) == quiet(snapshot) => Written::Quiet,
            _ => Written::Changed,
        };
        std::fs::create_dir_all(self.actions_dir())?;
        let tmp = self.dir.join("today.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(snapshot)?)?;
        std::fs::rename(&tmp, self.dir.join("today.json"))?;
        *last = Some(snapshot.clone());
        Ok(what)
    }

    /// Takes the status-icon taps waiting in `actions/`, oldest first. A
    /// file that cannot be read is dropped.
    pub fn take_actions(&self) -> Vec<Action> {
        let Ok(dir) = std::fs::read_dir(self.actions_dir()) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = dir
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        files.sort();
        files
            .into_iter()
            .filter_map(|p| {
                let action = std::fs::read(&p)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Action>(&b).ok());
                if let Err(e) = std::fs::remove_file(&p) {
                    tracing::warn!(path = %p.display(), error = %e, "cannot take a widget action");
                    return None;
                }
                action
            })
            .collect()
    }

    /// A filter chosen on the widget and not taken yet (`state.json`),
    /// with the file's bytes for [`Widget::settle_choice`].
    pub fn choice(&self) -> Option<(WidgetState, Vec<u8>)> {
        let bytes = std::fs::read(self.dir.join("state.json")).ok()?;
        match serde_json::from_slice(&bytes) {
            Ok(c) => Some((c, bytes)),
            Err(_) => {
                let _ = std::fs::remove_file(self.dir.join("state.json"));
                None
            }
        }
    }

    /// Removes the choice once the snapshot says it, unless the widget
    /// chose again since it was read. The widget shows its choice until
    /// then, so it never flicks back.
    pub fn settle_choice(&self, read: &[u8]) {
        let path = self.dir.join("state.json");
        if std::fs::read(&path).is_ok_and(|b| b == read) {
            let _ = std::fs::remove_file(path);
        }
    }

    /// What a tap on a task's status icon changes: one step forward (To do
    /// → In progress → Done), or, on a task just finished from the widget,
    /// back to what it was. None when the icon does not step this task
    /// (unknown, read-only, a parent task).
    pub fn step(
        &self,
        tasks: &[TaskItem],
        task_ref: &str,
        now: DateTime<Utc>,
    ) -> Option<UpdateTaskRequest> {
        let live = tasks.iter().find(|t| t.task_ref == task_ref);
        let mut held = self.held.lock().expect("held lock");
        // Finished here a moment ago (and done, or dropped from the open
        // lists since): back to what it was.
        if let Some(h) = held
            .get(task_ref)
            .filter(|_| live.is_none_or(|t| !is_open(&t.status)))
        {
            let change = match &h.was_option {
                Some(o) => UpdateTaskRequest {
                    status_option: Some(o.clone()),
                    ..UpdateTaskRequest::default()
                },
                None => UpdateTaskRequest {
                    status: Some(h.was.clone()),
                    ..UpdateTaskRequest::default()
                },
            };
            held.remove(task_ref);
            self.save_held(&held);
            return Some(change);
        }
        let t = live?;
        if !t.writable || !t.subtasks.is_empty() {
            return None;
        }
        let was_held = held.remove(task_ref).is_some();
        let to = step_of(t.status.clone());
        if to == TaskStatus::Done {
            held.insert(
                task_ref.to_owned(),
                Held {
                    was: t.status.clone().unwrap_or(TaskStatus::Todo),
                    was_option: t.status_option.clone(),
                    until: now + HOLD,
                    task: t.clone(),
                },
            );
        }
        if was_held || to == TaskStatus::Done {
            self.save_held(&held);
        }
        Some(UpdateTaskRequest {
            status: Some(to),
            ..UpdateTaskRequest::default()
        })
    }

    /// A step the hub refused: the task no longer keeps its place.
    pub fn forget(&self, task_ref: &str) {
        let mut held = self.held.lock().expect("held lock");
        if held.remove(task_ref).is_some() {
            self.save_held(&held);
        }
    }

    /// One turn of keeping the widget current: takes its taps (with
    /// `take`) as the dashboard's writes and a filter chosen on it into the
    /// preferences, then writes the snapshot.
    pub fn update(
        &self,
        dash: &Dashboard,
        store: &dyn PrefsStore,
        take: bool,
        now: DateTime<Utc>,
    ) -> Update {
        let mut sends = Vec::new();
        if take {
            let taken = self.take_actions();
            if !taken.is_empty() {
                sends = apply_actions(self, dash, &taken);
            }
        }
        let mut input = Input::from_dashboard(dash, store.load(), &dash.connection());
        let choice = self.choice();
        let mut prefs = input.prefs.clone();
        let mut saved = None;
        if let Some((c, _)) = &choice
            && apply_choice(&input, &mut prefs, c)
        {
            match store.save(prefs) {
                Ok(p) => {
                    input.prefs = p.clone();
                    saved = Some(p);
                }
                Err(e) => tracing::warn!(error = %e, "cannot save the widget's filter"),
            }
        }
        let snapshot = self.snapshot(&input, now);
        let written = self.write(&snapshot);
        if let (Some((_, read)), Ok(_)) = (&choice, &written) {
            self.settle_choice(read);
        }
        Update {
            sends,
            saved,
            snapshot,
            written,
        }
    }
}

/// What [`Widget::update`] did.
#[derive(Debug)]
pub struct Update {
    /// The widget's taps, as writes begun: send each with
    /// [`Dashboard::send`].
    pub sends: Vec<Uuid>,
    /// The preferences, when a filter chosen on the widget changed them.
    pub saved: Option<Prefs>,
    pub snapshot: Snapshot,
    pub written: io::Result<Written>,
}

/// The views a background refresh fetches: what the snapshot is built from.
pub const VIEWS: [ViewKey; 3] = [ViewKey::Today, ViewKey::Tasks, ViewKey::Projects];

/// Sends the writes waiting (the queue's and `sends`), then fetches
/// [`VIEWS`] from the hub; stops once the hub is out of reach.
pub async fn sync(dash: &Dashboard, sends: Vec<Uuid>) {
    for id in sends {
        dash.send(id).await;
    }
    dash.flush().await;
    for k in VIEWS {
        if let Err(e) = dash.refresh(&k).await {
            tracing::debug!(view = k.name(), error = %e, "widget refresh failed");
            if dash.connection().reachable == Some(false) {
                return;
            }
        }
    }
}

/// Brings the widget up to date while the app's window is not running
/// (Android's background refresh, ADR 0038): takes the taps and the filter
/// waiting on the widget and shows them, sends them with the writes
/// queued, fetches what the widget shows and writes the snapshot again.
pub async fn refresh(widget: &Widget, dash: &Dashboard, store: &dyn PrefsStore) -> Update {
    let first = widget.update(dash, store, true, Utc::now());
    sync(dash, first.sends).await;
    let last = widget.update(dash, store, true, Utc::now());
    if last.sends.is_empty() {
        return last;
    }
    // Tapped while it ran.
    for id in last.sends {
        dash.send(id).await;
    }
    widget.update(dash, store, false, Utc::now())
}

/// Applies the widget's taps through the dashboard's queued writes (shown
/// at once, sent with an idempotency key, queued while offline). Answers
/// the writes begun; send each with [`Dashboard::send`].
pub fn apply_actions(widget: &Widget, dash: &Dashboard, actions: &[Action]) -> Vec<Uuid> {
    let mut ids = Vec::new();
    for a in actions {
        // Read again for each tap, so a second tap sees the first one.
        let tasks = Input::from_dashboard(dash, Prefs::default(), &Connection::default()).tasks;
        match widget.step(&tasks, &a.task_ref, Utc::now()) {
            Some(change) => ids.push(dash.update_task(a.task_ref.clone(), change)),
            None => tracing::info!(
                task = a.task_ref,
                "the widget's tap does not step this task"
            ),
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::tests::task;
    use serde_json::json;

    const TODAY: &str = "2026-11-13";

    fn now() -> DateTime<Utc> {
        "2026-11-13T09:00:00Z".parse().unwrap()
    }

    fn t(r: &str, due: Option<&str>, pri: Option<Priority>, status: TaskStatus) -> TaskItem {
        let mut t = task(r, due, pri);
        t.status = Some(status);
        t.title = format!("Task {r}");
        t.assignees = vec!["me".into()];
        t
    }

    fn directory() -> ProjectsResponse {
        serde_json::from_value(json!({
            "projects": [
                { "id": "harbor", "name": "Harbor site", "account": "work", "databases": ["notion:work:d1"] },
                { "id": "studio", "name": "Studio", "account": "work", "databases": ["notion:work:d1"] },
                { "id": "home", "name": "Home", "account": "personal", "databases": ["notion:personal:d2"] },
                { "id": "old", "name": "Old", "account": "personal", "databases": [], "archived": true },
            ],
            "databases": [
                { "ref": "notion:work:d1", "name": "Tasks", "account": "work", "writable": true },
                { "ref": "notion:personal:d2", "name": "Home", "account": "personal", "writable": true },
            ],
            "people": [],
            "me": "me",
        }))
        .unwrap()
    }

    fn input(tasks: Vec<TaskItem>) -> Input {
        Input {
            today: Some(TODAY.parse().unwrap()),
            me: Some("me".into()),
            tasks,
            projects: Some(directory()),
            meetings: Vec::new(),
            calendar: true,
            prefs: serde_json::from_value(json!({
                "projects": { "harbor": { "alias": "Harbor", "color": 3, "group": "g1" } },
                "groups": [{ "id": "g1", "name": "Clients", "account": "work" }],
            }))
            .unwrap(),
            paired: true,
            synced_at: Some(now()),
            offline: false,
        }
    }

    fn refs(b: &Board) -> Vec<&str> {
        b.rows.iter().map(|r| r.task_ref.as_str()).collect()
    }

    fn mine(s: &Snapshot) -> &Board {
        &s.boards[&board_key(EVERYTHING, Scope::Mine)]
    }

    #[test]
    fn overdue_then_today_then_in_progress_then_up_next() {
        use Priority::*;
        use TaskStatus::*;
        let ts = vec![
            // Listed in the reverse of the order they must show in.
            t("next-high", None, Some(High), Todo),
            t("next-urgent", None, Some(Urgent), Todo),
            t("prog-low", None, Some(Low), InProgress),
            t("prog-high", None, Some(High), InProgress),
            t("today-low", Some(TODAY), Some(Low), Todo),
            t("today-urgent", Some(TODAY), Some(Urgent), InProgress),
            t("over-recent", Some("2026-11-12"), Some(Urgent), Todo),
            t("over-old", Some("2026-11-01"), None, InProgress),
            // Not on the widget: medium priority without a date, dated
            // later this week (in progress or not), blocked, done.
            t("medium", None, Some(Medium), Todo),
            t("week-prog", Some("2026-11-15"), Some(High), InProgress),
            t("week", Some("2026-11-16"), Some(Urgent), Todo),
            t("blocked", None, Some(Urgent), Blocked),
            t("done", Some(TODAY), Some(Urgent), Done),
        ];
        let mut i = input(ts);
        let s = build(&i, &HashMap::new(), now());
        let b = mine(&s);
        assert_eq!(b.total, 8);
        let all: Vec<_> = {
            let shown: Vec<&TaskItem> = i.tasks.iter().filter(|t| is_open(&t.status)).collect();
            ordered(&shown, TODAY.parse().unwrap(), |l| l)
                .into_iter()
                .map(|(g, t)| (g, t.task_ref.as_str()))
                .collect()
        };
        assert_eq!(
            all,
            [
                (Group::Overdue, "over-old"),
                (Group::Overdue, "over-recent"),
                (Group::Today, "today-urgent"),
                (Group::Today, "today-low"),
                (Group::InProgress, "prog-high"),
                (Group::InProgress, "prog-low"),
                (Group::UpNext, "next-urgent"),
                (Group::UpNext, "next-high"),
            ]
        );
        let expected: Vec<String> = all.iter().map(|(_, r)| r.to_string()).take(ROWS).collect();
        assert_eq!(refs(b), expected);
        assert_eq!(b.rows[0].label, Some("Overdue"));
        assert_eq!(b.rows[2].label, Some("Today"));
        // Groups never interleave, whatever the input order.
        i.tasks.reverse();
        let s = build(&i, &HashMap::new(), now());
        assert_eq!(refs(mine(&s)), expected);
        let shown: Vec<&TaskItem> = i.tasks.iter().filter(|t| is_open(&t.status)).collect();
        let groups: Vec<Group> = ordered(&shown, TODAY.parse().unwrap(), |l| l)
            .into_iter()
            .map(|(g, _)| g)
            .collect();
        assert!(groups.windows(2).all(|w| w[0] <= w[1]), "{groups:?}");
    }

    #[test]
    fn ties_in_a_group_go_by_the_latest_edit() {
        let mut a = t("a", None, Some(Priority::High), TaskStatus::InProgress);
        let mut b = t("b", None, Some(Priority::High), TaskStatus::InProgress);
        a.updated_at = "2026-11-10T00:00:00Z".parse().unwrap();
        b.updated_at = "2026-11-12T00:00:00Z".parse().unwrap();
        let s = build(&input(vec![a, b]), &HashMap::new(), now());
        assert_eq!(refs(mine(&s)), ["b", "a"]);
    }

    #[test]
    fn mine_and_everyone() {
        let mut theirs = t("theirs", None, Some(Priority::High), TaskStatus::Todo);
        theirs.assignees = vec!["sam".into()];
        let mut mine_ = t("mine", None, Some(Priority::High), TaskStatus::Todo);
        mine_.assignees = vec!["me".into()];
        // Unassigned in a writable project without people: mine by the
        // default rule.
        let mut loose = t("loose", None, Some(Priority::High), TaskStatus::Todo);
        loose.project = Some("home".into());
        loose.assignees = vec![];
        let mut i = input(vec![theirs, mine_, loose]);
        let s = build(&i, &HashMap::new(), now());
        let mut m = refs(mine(&s));
        m.sort();
        assert_eq!(m, ["loose", "mine"]);
        assert_eq!(s.boards[&board_key(EVERYTHING, Scope::Everyone)].total, 3);
        // The setting off: unassigned is nobody's.
        i.prefs.ui.insert("mineRule".into(), json!(false));
        let s = build(&i, &HashMap::new(), now());
        assert_eq!(refs(mine(&s)), ["mine"]);
    }

    #[test]
    fn filters_follow_the_apps_project_filter() {
        let mut h = t("h", None, Some(Priority::High), TaskStatus::Todo);
        h.project = Some("harbor".into());
        h.account = "work".into();
        let mut s_ = t("s", None, Some(Priority::High), TaskStatus::Todo);
        s_.project = Some("studio".into());
        s_.account = "work".into();
        let mut home = t("home", None, Some(Priority::High), TaskStatus::Todo);
        home.project = Some("home".into());
        let mut old = t("old", None, Some(Priority::High), TaskStatus::Todo);
        old.project = Some("old".into());
        let mut loose = t("loose", None, Some(Priority::High), TaskStatus::Todo);
        loose.account = "work".into();
        let s = build(
            &input(vec![h, s_, home, old, loose]),
            &HashMap::new(),
            now(),
        );
        let ids: Vec<(&str, &str)> = s
            .filters
            .iter()
            .map(|f| (f.id.as_str(), f.label.as_str()))
            .collect();
        assert_eq!(
            ids,
            [
                ("all", "Everything"),
                ("a:work", "Work"),
                ("g:g1", "Clients"),
                ("a:personal", "Personal")
            ]
        );
        let shown = |f: &str| {
            let mut r = refs(&s.boards[&board_key(f, Scope::Everyone)]);
            r.sort();
            r.into_iter().map(str::to_owned).collect::<Vec<_>>()
        };
        // Archived projects never show; a task without a project belongs to
        // its account.
        assert_eq!(shown("all"), ["h", "home", "loose", "s"]);
        assert_eq!(shown("a:work"), ["h", "loose", "s"]);
        assert_eq!(shown("g:g1"), ["h", "loose"]);
        assert_eq!(shown("a:personal"), ["home"]);
        let row = &s.boards[&board_key("g:g1", Scope::Everyone)].rows[0];
        assert_eq!((row.project.as_str(), row.color), ("Harbor", 3));
        assert_eq!(hue("studio"), {
            let mut h: u32 = 0;
            for b in "studio".bytes() {
                h = h.wrapping_mul(31).wrapping_add(u32::from(b));
            }
            (h % 8) as u8 + 1
        });
    }

    #[test]
    fn calendar_entries_follow_the_filter_and_the_switches() {
        let m = |r: &str,
                 start: &str,
                 end: &str,
                 project: Option<&str>,
                 calendar: &str|
         -> MeetingItem {
            serde_json::from_value(json!({
                "ref": r, "title": r, "start": start, "end": end, "all_day": false,
                "start_date": TODAY, "end_date": TODAY, "project": project,
                "account": "work", "calendar": calendar, "writable": true,
                "updated_at": "2026-11-01T00:00:00Z",
            }))
            .unwrap()
        };
        let mut i = input(vec![]);
        i.meetings = vec![
            m(
                "notion:work:c:later",
                "2026-11-13T14:00:00Z",
                "2026-11-13T15:00:00Z",
                Some("harbor"),
                "notion:work:c",
            ),
            m(
                "notion:work:c:now",
                "2026-11-13T08:30:00Z",
                "2026-11-13T09:30:00Z",
                Some("studio"),
                "notion:work:c",
            ),
            m(
                "notion:work:c:over",
                "2026-11-13T07:00:00Z",
                "2026-11-13T08:00:00Z",
                None,
                "notion:work:c",
            ),
            m(
                "google:work:g:hidden",
                "2026-11-13T10:00:00Z",
                "2026-11-13T11:00:00Z",
                None,
                "google:work:hidden",
            ),
            m(
                "google:work:g:shift",
                "2026-11-13T06:00:00Z",
                "2026-11-13T16:00:00Z",
                None,
                "google:work:g",
            ),
        ];
        i.prefs
            .ui
            .insert("calOff".into(), json!(["google:work:hidden"]));
        let s = build(&i, &HashMap::new(), now());
        let titles = |f: &str| -> Vec<String> {
            s.boards[&board_key(f, Scope::Mine)]
                .entries
                .iter()
                .map(|e| e.title.clone())
                .collect()
        };
        assert_eq!(titles("all"), ["notion:work:c:now", "notion:work:c:later"]);
        assert_eq!(titles("g:g1"), ["notion:work:c:later"]);
        assert_eq!(
            s.boards[&board_key("g:g1", Scope::Mine)].entries[0].color,
            Some(3)
        );
        assert!(titles("a:personal").is_empty());
    }

    #[test]
    fn a_subtask_hides_under_its_parent_in_the_same_list() {
        let mut parent = t("p", None, Some(Priority::High), TaskStatus::InProgress);
        parent.subtasks =
            vec![serde_json::from_value(json!({ "ref": "c", "title": "c" })).unwrap()];
        parent.progress = Some(TaskProgress { done: 1, total: 3 });
        let mut child = t("c", None, Some(Priority::High), TaskStatus::InProgress);
        child.parent = Some(serde_json::from_value(json!({ "ref": "p", "title": "p" })).unwrap());
        let s = build(&input(vec![parent, child]), &HashMap::new(), now());
        let b = mine(&s);
        assert_eq!(refs(b), ["p"]);
        let r = &b.rows[0];
        assert!(r.parent && !r.steps, "a parent's icon opens it");
        assert_eq!(r.progress, Some(TaskProgress { done: 1, total: 3 }));
    }

    #[test]
    fn a_task_done_from_the_widget_keeps_its_place_and_steps_back() {
        let dir = tempfile::tempdir().unwrap();
        let w = Widget::new(dir.path().to_owned());
        let a = t(
            "a",
            Some(TODAY),
            Some(Priority::High),
            TaskStatus::InProgress,
        );
        let b = t("b", Some(TODAY), Some(Priority::Low), TaskStatus::Todo);
        let mut tasks = vec![a, b];
        // To do steps to In progress, In progress to Done.
        assert_eq!(
            w.step(&tasks, "b", now()).unwrap().status,
            Some(TaskStatus::InProgress)
        );
        let change = w.step(&tasks, "a", now()).unwrap();
        assert_eq!(change.status, Some(TaskStatus::Done));
        tasks[0].status = Some(TaskStatus::Done);
        let s = w.snapshot(&input(tasks.clone()), now());
        let r = &mine(&s).rows[0];
        assert_eq!(r.task_ref, "a");
        assert!(r.done_here);
        assert_eq!(
            (r.status.clone(), r.was.clone()),
            (TaskStatus::Done, Some(TaskStatus::InProgress))
        );
        // A second tap takes it back to what it was.
        let back = w.step(&tasks, "a", now()).unwrap();
        assert_eq!(back.status, Some(TaskStatus::InProgress));
        tasks[0].status = Some(TaskStatus::InProgress);
        assert!(!mine(&w.snapshot(&input(tasks.clone()), now())).rows[0].done_here);
        // Done, and dropped from the open lists after a refresh: still in its
        // place, and a tap still takes it back.
        w.step(&tasks, "a", now()).unwrap();
        let open_only = vec![tasks[1].clone()];
        let s = w.snapshot(&input(open_only.clone()), now());
        assert_eq!(refs(mine(&s)), ["a", "b"]);
        assert!(mine(&s).rows[0].done_here);
        assert_eq!(
            w.step(&open_only, "a", now()).unwrap().status,
            Some(TaskStatus::InProgress)
        );
        assert_eq!(refs(mine(&w.snapshot(&input(open_only), now()))), ["b"]);
        // Finished again, it drops off once the hold runs out.
        w.step(&tasks, "a", now()).unwrap();
        tasks[0].status = Some(TaskStatus::Done);
        let later = now() + HOLD + TimeDelta::seconds(1);
        assert_eq!(refs(mine(&w.snapshot(&input(tasks.clone()), later))), ["b"]);
        // Read-only tasks and parents do not step.
        let mut ro = t("ro", None, None, TaskStatus::Todo);
        ro.writable = false;
        assert!(w.step(&[ro], "ro", now()).is_none());
    }

    #[test]
    fn writes_only_changes_and_takes_actions_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let w = Widget::new(dir.path().join("widget"));
        let i = input(vec![t("a", None, Some(Priority::High), TaskStatus::Todo)]);
        let s = w.snapshot(&i, now());
        assert_eq!(w.write(&s).unwrap(), Written::Changed);
        assert_eq!(w.write(&s).unwrap(), Written::Unchanged);
        let mut synced = i.clone();
        synced.synced_at = Some(now() + TimeDelta::minutes(1));
        assert_eq!(
            w.write(&w.snapshot(&synced, now())).unwrap(),
            Written::Quiet
        );
        let file: Value =
            serde_json::from_slice(&std::fs::read(w.dir().join("today.json")).unwrap()).unwrap();
        assert_eq!(file["weekday"], "Friday");
        assert_eq!(file["day"], "13 November");
        assert_eq!(file["boards"]["all|mine"]["rows"][0]["ref"], "a");

        let actions = w.dir().join("actions");
        std::fs::write(actions.join("2.json"), r#"{"ref":"second"}"#).unwrap();
        std::fs::write(actions.join("1.json"), r#"{"ref":"first"}"#).unwrap();
        std::fs::write(actions.join("3.json"), "not json").unwrap();
        let got: Vec<String> = w.take_actions().into_iter().map(|a| a.task_ref).collect();
        assert_eq!(got, ["first", "second"]);
        assert!(w.take_actions().is_empty());
        assert!(w.choice().is_none());
        let chosen = r#"{"filter":"a:work","scope":"everyone"}"#;
        std::fs::write(w.dir().join("state.json"), chosen).unwrap();
        let (c, read) = w.choice().unwrap();
        assert_eq!(
            c,
            WidgetState {
                filter: "a:work".into(),
                scope: Scope::Everyone
            }
        );
        // Chosen again before the app took it: kept for the next pass.
        std::fs::write(
            w.dir().join("state.json"),
            r#"{"filter":"all","scope":"mine"}"#,
        )
        .unwrap();
        w.settle_choice(&read);
        let (again, read) = w.choice().unwrap();
        assert_eq!(again.filter, EVERYTHING);
        w.settle_choice(&read);
        assert!(w.choice().is_none());
    }

    #[test]
    fn one_filter_for_the_app_and_the_widget() {
        let mut other = t("o", Some(TODAY), None, TaskStatus::Todo);
        other.assignees = vec!["someone".into()];
        let mut i = input(vec![t("h", Some(TODAY), None, TaskStatus::Todo), other]);
        i.tasks[0].project = Some("harbor".into());
        i.tasks[1].project = Some("studio".into());
        let s = build(&i, &HashMap::new(), now());
        assert_eq!((s.filter.as_str(), s.scope), (EVERYTHING, Scope::Mine));
        assert_eq!(
            refs(&s.boards[&board_key(EVERYTHING, Scope::Others)]),
            ["o"]
        );

        // The app's filter is a widget step, or a custom one named as the
        // app names it.
        i.prefs
            .ui
            .insert("focus".into(), json!(["harbor", "studio"]));
        i.prefs.ui.insert("todayScope".into(), json!("others"));
        let s = build(&i, &HashMap::new(), now());
        assert_eq!((s.filter.as_str(), s.scope), ("a:work", Scope::Others));
        i.prefs.ui.insert("focus".into(), json!(["studio", "home"]));
        let s = build(&i, &HashMap::new(), now());
        assert_eq!(s.filter, CUSTOM);
        let custom = s.filters.last().unwrap();
        assert_eq!(
            (custom.id.as_str(), custom.label.as_str()),
            (CUSTOM, "Studio, Personal")
        );
        assert_eq!(refs(&s.boards[&board_key(CUSTOM, Scope::Everyone)]), ["o"]);

        // A choice on the widget becomes the app's filter; a custom one
        // keeps the app's projects.
        let mut prefs = i.prefs.clone();
        let pick = |filter: &str, scope| WidgetState {
            filter: filter.into(),
            scope,
        };
        assert!(apply_choice(&i, &mut prefs, &pick("g:g1", Scope::Everyone)));
        assert_eq!(prefs.ui["focus"], json!(["harbor"]));
        assert_eq!(prefs.ui["todayScope"], json!("all"));
        assert!(!apply_choice(
            &i,
            &mut prefs,
            &pick(CUSTOM, Scope::Everyone)
        ));
        assert!(apply_choice(&i, &mut prefs, &pick(EVERYTHING, Scope::Mine)));
        assert_eq!(prefs.ui["focus"], json!([]));
        i.prefs = prefs;
        let s = build(&i, &HashMap::new(), now());
        assert_eq!((s.filter.as_str(), s.scope), (EVERYTHING, Scope::Mine));
    }

    #[tokio::test]
    async fn a_tap_becomes_a_queued_write_with_an_idempotency_key() {
        use crate::{HubClient, SharedClient, Sink, Store, WriteQueue};
        use std::sync::Arc;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        struct Quiet;
        impl Sink for Quiet {
            fn views_changed(&self, _: &[ViewKey]) {}
            fn write_settled(&self, _: &crate::Settled) {}
            fn connection_changed(&self, _: &Connection) {}
        }
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/projects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "projects": [], "databases": [{ "ref": "notion:work:d1", "name": "Tasks", "account": "work", "writable": true }],
                "people": [], "me": "me",
            })))
            .mount(&server)
            .await;
        let open = t(
            "notion:work:d1:a",
            None,
            Some(Priority::High),
            TaskStatus::Todo,
        );
        Mock::given(method("GET"))
            .and(path("/v1/tasks"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "tasks": [open], "truncated": false })),
            )
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/v1/tasks/notion:work:d1:a"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "status": "queued", "outbox_id": 7 })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let client = HubClient::new(&server.uri(), "t", std::time::Duration::from_secs(5));
        let dash = Dashboard::new(
            Arc::new(SharedClient::new(Some(server.uri()), Some(client))),
            Store::open(&dir.path().join("cache")).unwrap(),
            WriteQueue::open(&dir.path().join("writes")).unwrap(),
            "test",
            Arc::new(Quiet),
        );
        dash.refresh(&ViewKey::Tasks).await.unwrap();
        let w = Widget::new(dir.path().join("widget"));
        std::fs::create_dir_all(w.dir().join("actions")).unwrap();
        std::fs::write(
            w.dir().join("actions/1.json"),
            r#"{"ref":"notion:work:d1:a"}"#,
        )
        .unwrap();
        let ids = apply_actions(&w, &dash, &w.take_actions());
        assert_eq!(ids.len(), 1);
        // Shown at once, before the hub answers.
        let tasks = Input::from_dashboard(&dash, Prefs::default(), &Connection::default()).tasks;
        assert_eq!(tasks[0].status, Some(TaskStatus::InProgress));
        dash.send(ids[0]).await;
        let sent = &server.received_requests().await.unwrap();
        let patch = sent.iter().find(|r| r.method.as_str() == "PATCH").unwrap();
        let body: Value = serde_json::from_slice(&patch.body).unwrap();
        assert_eq!(body["status"], "in_progress");
        assert!(
            body["idempotency_key"]
                .as_str()
                .unwrap()
                .starts_with("app:test:")
        );
    }

    #[test]
    fn a_task_done_from_the_widget_keeps_its_place_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let a = t("a", Some(TODAY), None, TaskStatus::InProgress);
        let w = Widget::new(dir.path().join("widget"));
        assert_eq!(
            w.step(std::slice::from_ref(&a), "a", now()).unwrap().status,
            Some(TaskStatus::Done)
        );
        drop(w);
        // The next app, or background refresh, still holds it and takes it back.
        let w = Widget::new(dir.path().join("widget"));
        assert!(mine(&w.snapshot(&input(Vec::new()), now())).rows[0].done_here);
        assert_eq!(
            w.step(&[], "a", now()).unwrap().status,
            Some(TaskStatus::InProgress)
        );
        assert!(!w.dir().join("held.json").exists());
        assert!(
            Widget::new(dir.path().join("widget"))
                .step(&[], "a", now())
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_background_refresh_sends_the_taps_and_fetches_what_the_widget_shows() {
        use crate::{FilePrefs, HubClient, SharedClient, Sink, Store, WriteQueue};
        use std::sync::Arc;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        struct Quiet;
        impl Sink for Quiet {
            fn views_changed(&self, _: &[ViewKey]) {}
            fn write_settled(&self, _: &crate::Settled) {}
            fn connection_changed(&self, _: &Connection) {}
        }
        let server = MockServer::start().await;
        let a = t("notion:work:d1:a", Some(TODAY), None, TaskStatus::Todo);
        Mock::given(method("GET"))
            .and(path("/v1/today"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "date": TODAY, "timezone": "UTC", "me": "me", "tasks": [a],
            })))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/inbox"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/projects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(directory()))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/v1/tasks/notion:work:d1:a"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "status": "queued", "outbox_id": 7 })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let dash = || {
            let client = HubClient::new(&server.uri(), "t", std::time::Duration::from_secs(5));
            Dashboard::new(
                Arc::new(SharedClient::new(Some(server.uri()), Some(client))),
                Store::open(&dir.path().join("cache")).unwrap(),
                WriteQueue::open(&dir.path().join("writes")).unwrap(),
                "test",
                Arc::new(Quiet),
            )
        };
        // What the app cached and the widget showed before it stopped.
        dash().refresh(&ViewKey::Today).await.unwrap();

        // Tapped and filtered on the widget while the app was not running.
        let widget = dir.path().join("widget");
        std::fs::create_dir_all(widget.join("actions")).unwrap();
        std::fs::write(
            widget.join("actions/1.json"),
            r#"{"ref":"notion:work:d1:a"}"#,
        )
        .unwrap();
        std::fs::write(
            widget.join("state.json"),
            r#"{"filter":"all","scope":"everyone"}"#,
        )
        .unwrap();

        let w = Widget::new(widget.clone());
        let prefs = FilePrefs::new(dir.path().join("prefs.json"));
        let update = refresh(&w, &dash(), &prefs).await;
        assert!(update.written.is_ok());
        assert!(update.sends.is_empty(), "nothing tapped while it ran");

        let sent = server.received_requests().await.unwrap();
        let patch = sent.iter().find(|r| r.method.as_str() == "PATCH").unwrap();
        let body: Value = serde_json::from_slice(&patch.body).unwrap();
        assert_eq!(body["status"], "in_progress");
        assert!(sent.iter().any(|r| r.url.path() == "/v1/projects"));
        assert!(w.take_actions().is_empty());
        assert!(w.choice().is_none(), "the filter was taken");
        assert_eq!(prefs.load().ui["todayScope"], json!("all"));
        let file: Value =
            serde_json::from_slice(&std::fs::read(widget.join("today.json")).unwrap()).unwrap();
        assert_eq!(file["scope"], "everyone");
        assert_eq!(
            file["boards"]["all|everyone"]["rows"][0]["ref"],
            "notion:work:d1:a"
        );
    }

    #[test]
    fn steps_like_the_status_box() {
        use TaskStatus::*;
        assert_eq!(step_of(None), InProgress);
        assert_eq!(step_of(Some(Todo)), InProgress);
        assert_eq!(step_of(Some(Blocked)), InProgress);
        assert_eq!(step_of(Some(InProgress)), Done);
        assert_eq!(step_of(Some(Done)), InProgress);
    }
}
