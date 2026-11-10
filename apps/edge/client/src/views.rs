//! What the dashboard shows, one view per screen, and how each is fetched
//! from the hub. A view is built only from `/v1` operations (ADR 0012); the
//! UI gets it as JSON through a Tauri command.

use std::collections::HashSet;

use atrium_core::api::{
    CalendarInfo, MeetingItem, MeetingListQuery, ProjectsResponse, SearchHit, TaskItem,
    TaskListQuery,
};
use atrium_core::model::{PersonId, ProjectId, TaskStatus};
use atrium_core::suggestion::Suggestion;
use chrono::{Days, NaiveDate};
use serde::{Deserialize, Serialize};

use crate::{ClientError, HubClient};

/// How far ahead Today looks, after today.
pub const UPCOMING_DAYS: u64 = 7;
/// Days the Calendar shows, today included.
pub const CALENDAR_DAYS: u64 = 14;
/// The most tasks one `tasks.list` returns.
const LIST_LIMIT: usize = 200;
/// Background snippets on a project's page.
const BACKGROUND_HITS: usize = 3;

/// One cached view. Its name (`today`, `project:<id>`) is what the UI
/// passes to the commands and gets back in `views:changed`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ViewKey {
    Today,
    Inbox,
    Projects,
    Project(ProjectId),
    Calendar,
}

impl ViewKey {
    pub fn name(&self) -> String {
        match self {
            Self::Today => "today".into(),
            Self::Inbox => "inbox".into(),
            Self::Projects => "projects".into(),
            Self::Project(id) => format!("project:{id}"),
            Self::Calendar => "calendar".into(),
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "today" => Some(Self::Today),
            "inbox" => Some(Self::Inbox),
            "projects" => Some(Self::Projects),
            "calendar" => Some(Self::Calendar),
            _ => s
                .strip_prefix("project:")
                .filter(|id| !id.is_empty())
                .map(|id| Self::Project(id.to_owned())),
        }
    }

    /// The cache file name: the name with anything but `[a-z0-9_-]`
    /// percent-style escaped, so a project id cannot leave the folder.
    pub fn file_name(&self) -> String {
        let mut out = String::new();
        for b in self.name().bytes() {
            if b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_' {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02x}"));
            }
        }
        out + ".json"
    }
}

impl Serialize for ViewKey {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.name())
    }
}

impl<'de> Deserialize<'de> for ViewKey {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::parse(&s).ok_or_else(|| serde::de::Error::custom(format!("unknown view {s:?}")))
    }
}

/// Today: the user's open tasks due up to [`UPCOMING_DAYS`] ahead. The UI
/// splits them into overdue, today and upcoming by `date`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodayView {
    /// Today in the hub's time zone.
    pub date: NaiveDate,
    pub timezone: String,
    pub me: Option<PersonId>,
    /// Earliest due first, then by priority.
    pub tasks: Vec<TaskItem>,
    /// Pending suggestions, for the Inbox prompt.
    pub inbox: usize,
    pub note: Option<String>,
    /// Today's calendar entries, earliest first.
    #[serde(default)]
    pub meetings: Vec<MeetingItem>,
    /// Whether the token may read calendar entries (`meetings:read`).
    #[serde(default)]
    pub calendar: bool,
}

/// The Calendar: entries for [`CALENDAR_DAYS`] from today, and the
/// calendars a New entry can go to.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalendarView {
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub timezone: String,
    pub meetings: Vec<MeetingItem>,
    pub truncated: bool,
    pub calendars: Vec<CalendarInfo>,
    /// False when the token may not read calendar entries.
    pub available: bool,
}

/// The Inbox: pending suggestions, newest first.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboxView {
    pub suggestions: Vec<Suggestion>,
}

/// The projects, their databases and people, and open task counts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectsView {
    #[serde(flatten)]
    pub directory: ProjectsResponse,
    pub counts: Vec<ProjectCount>,
    /// The counts are from the first [`LIST_LIMIT`] open tasks only.
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectCount {
    pub project: ProjectId,
    pub open: usize,
    pub overdue: usize,
}

/// One project: its open tasks and background from the knowledge base.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectView {
    pub project: ProjectId,
    pub tasks: Vec<TaskItem>,
    pub truncated: bool,
    pub background: Vec<SearchHit>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "view", rename_all = "snake_case")]
pub enum ViewData {
    Today(TodayView),
    Inbox(InboxView),
    Projects(ProjectsView),
    Project(ProjectView),
    Calendar(CalendarView),
}

impl ViewData {
    /// Every task in the view.
    pub fn tasks_mut(&mut self) -> &mut [TaskItem] {
        match self {
            Self::Today(v) => &mut v.tasks,
            Self::Project(v) => &mut v.tasks,
            Self::Inbox(_) | Self::Projects(_) | Self::Calendar(_) => &mut [],
        }
    }

    pub fn tasks(&self) -> &[TaskItem] {
        match self {
            Self::Today(v) => &v.tasks,
            Self::Project(v) => &v.tasks,
            Self::Inbox(_) | Self::Projects(_) | Self::Calendar(_) => &[],
        }
    }

    /// Every calendar entry in the view, and the days it covers.
    pub fn meetings_mut(&mut self) -> Option<(&mut Vec<MeetingItem>, NaiveDate, NaiveDate)> {
        match self {
            Self::Today(v) => Some((&mut v.meetings, v.date, v.date)),
            Self::Calendar(v) => Some((&mut v.meetings, v.from, v.to)),
            _ => None,
        }
    }
}

/// Earliest due first (undated last), then the most urgent.
pub fn sort_tasks(tasks: &mut [TaskItem]) {
    tasks.sort_by(|a, b| {
        let due = |t: &TaskItem| (t.due.is_none(), t.due);
        due(a)
            .cmp(&due(b))
            .then_with(|| a.priority.is_none().cmp(&b.priority.is_none()))
            .then_with(|| a.priority.cmp(&b.priority))
    });
}

fn is_open(t: &TaskItem) -> bool {
    !matches!(t.status, Some(TaskStatus::Done | TaskStatus::Cancelled))
}

/// Fetches one view. `today` is the date to count overdue tasks from when
/// the view itself does not say (the projects list); `project_name` is what
/// a project's background is searched for (its id when unknown).
pub async fn fetch(
    client: &HubClient,
    key: &ViewKey,
    today: NaiveDate,
    project_name: Option<&str>,
) -> Result<ViewData, ClientError> {
    Ok(match key {
        ViewKey::Today => ViewData::Today(fetch_today(client).await?),
        ViewKey::Inbox => ViewData::Inbox(InboxView {
            suggestions: client.pending().await?,
        }),
        ViewKey::Projects => ViewData::Projects(fetch_projects(client, today).await?),
        ViewKey::Project(id) => {
            ViewData::Project(fetch_project(client, id, project_name.unwrap_or(id)).await?)
        }
        ViewKey::Calendar => ViewData::Calendar(fetch_calendar(client, today).await?),
    })
}

/// Earliest day first; all-day entries before timed ones on a day.
pub fn sort_meetings(m: &mut [MeetingItem]) {
    m.sort_by(|a, b| {
        (a.start_date, !a.all_day, a.start, &a.title).cmp(&(
            b.start_date,
            !b.all_day,
            b.start,
            &b.title,
        ))
    });
}

/// Entries from `from` to `to`; empty (and false) when the token may not
/// read them, so the views still work for older tokens.
async fn meetings(
    client: &HubClient,
    from: NaiveDate,
    to: NaiveDate,
) -> Result<Option<(Vec<MeetingItem>, bool)>, ClientError> {
    let q = MeetingListQuery {
        from: Some(from),
        to: Some(to),
        limit: Some(500),
        ..MeetingListQuery::default()
    };
    match client.list_meetings(&q).await {
        Ok(list) => Ok(Some((list.meetings, list.truncated))),
        Err(e) if e.is_rejected() => {
            tracing::debug!(error = %e, "no calendar entries for this token");
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

async fn fetch_calendar(client: &HubClient, today: NaiveDate) -> Result<CalendarView, ClientError> {
    let to = today + Days::new(CALENDAR_DAYS - 1);
    let (list, status) = tokio::join!(meetings(client, today, to), client.calendar_status());
    let (available, meetings, truncated) = match list? {
        Some((m, t)) => (true, m, t),
        None => (false, Vec::new(), false),
    };
    let (calendars, timezone) = match status {
        Ok(s) => (s.calendars, s.timezone),
        Err(e) if e.is_rejected() => (Vec::new(), String::new()),
        Err(e) => return Err(e),
    };
    let mut meetings = meetings;
    sort_meetings(&mut meetings);
    Ok(CalendarView {
        from: today,
        to,
        timezone,
        meetings,
        truncated,
        calendars,
        available,
    })
}

async fn fetch_today(client: &HubClient) -> Result<TodayView, ClientError> {
    let today = client.today().await?;
    let upcoming = TaskListQuery {
        // Without `hub.me`, `tasks.today` is everyone's; match it.
        assignee: today.me.as_ref().map(|_| "me".to_owned()),
        due_on_or_after: today.date.checked_add_days(Days::new(1)),
        due_on_or_before: today.date.checked_add_days(Days::new(UPCOMING_DAYS)),
        limit: Some(LIST_LIMIT),
        ..TaskListQuery::default()
    };
    let (upcoming, pending, schedule) = tokio::join!(
        client.list_tasks(&upcoming),
        client.pending(),
        meetings(client, today.date, today.date)
    );
    let mut tasks = today.tasks;
    let mut seen: HashSet<String> = tasks.iter().map(|t| t.task_ref.clone()).collect();
    tasks.extend(
        upcoming?
            .tasks
            .into_iter()
            .filter(|t| seen.insert(t.task_ref.clone())),
    );
    sort_tasks(&mut tasks);
    let (calendar, mut meetings) = match schedule? {
        Some((m, _)) => (true, m),
        None => (false, Vec::new()),
    };
    sort_meetings(&mut meetings);
    Ok(TodayView {
        date: today.date,
        timezone: today.timezone,
        me: today.me,
        tasks,
        inbox: pending?.len(),
        note: today.note,
        meetings,
        calendar,
    })
}

async fn fetch_projects(client: &HubClient, today: NaiveDate) -> Result<ProjectsView, ClientError> {
    let open = TaskListQuery {
        limit: Some(LIST_LIMIT),
        ..TaskListQuery::default()
    };
    let (directory, open) = tokio::join!(client.projects(), client.list_tasks(&open));
    let (directory, open) = (directory?, open?);
    let counts = directory
        .projects
        .iter()
        .map(|p| {
            let mine = open
                .tasks
                .iter()
                .filter(|t| t.project.as_deref() == Some(p.id.as_str()) && is_open(t));
            let (mut n, mut overdue) = (0, 0);
            for t in mine {
                n += 1;
                overdue += usize::from(t.due.is_some_and(|d| d < today));
            }
            ProjectCount {
                project: p.id.clone(),
                open: n,
                overdue,
            }
        })
        .collect();
    Ok(ProjectsView {
        directory,
        counts,
        truncated: open.truncated,
    })
}

async fn fetch_project(
    client: &HubClient,
    id: &str,
    name: &str,
) -> Result<ProjectView, ClientError> {
    let q = TaskListQuery {
        project: Some(id.to_owned()),
        limit: Some(LIST_LIMIT),
        ..TaskListQuery::default()
    };
    let (list, background) = tokio::join!(
        client.list_tasks(&q),
        client.search(name, Some(id), Some(BACKGROUND_HITS))
    );
    let mut list = list?;
    sort_tasks(&mut list.tasks);
    // Background is a nicety: without the knowledge base the page still works.
    let background = match background {
        Ok(r) => r.hits,
        Err(e) if e.is_unreachable() => return Err(e),
        Err(e) => {
            tracing::debug!(project = id, error = %e, "no background for the project");
            Vec::new()
        }
    };
    Ok(ProjectView {
        project: id.to_owned(),
        tasks: list.tasks,
        truncated: list.truncated,
        background,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use atrium_core::model::Priority;

    pub(crate) fn task(r: &str, due: Option<&str>, priority: Option<Priority>) -> TaskItem {
        TaskItem {
            task_ref: r.into(),
            key: None,
            title: r.into(),
            status: Some(TaskStatus::Todo),
            priority,
            due: due.map(|d| d.parse().unwrap()),
            project: None,
            assignees: vec![],
            account: "personal".into(),
            writable: true,
            url: None,
            updated_at: "2026-11-09T10:00:00Z".parse().unwrap(),
            status_option: None,
            properties: Default::default(),
        }
    }

    #[test]
    fn view_names_round_trip_and_files_stay_in_the_folder() {
        for k in [
            ViewKey::Today,
            ViewKey::Inbox,
            ViewKey::Projects,
            ViewKey::Project("home".into()),
            ViewKey::Calendar,
        ] {
            assert_eq!(ViewKey::parse(&k.name()), Some(k));
        }
        assert_eq!(ViewKey::parse("project:"), None);
        assert_eq!(ViewKey::parse("tasks"), None);
        let evil = ViewKey::Project("../../etc".into());
        assert_eq!(evil.file_name(), "project%3a%2e%2e%2f%2e%2e%2fetc.json");
        assert_eq!(ViewKey::Today.file_name(), "today.json");
    }

    #[test]
    fn tasks_sort_by_due_then_priority() {
        let mut t = vec![
            task("undated", None, Some(Priority::Urgent)),
            task("later", Some("2026-11-12"), None),
            task("soon-low", Some("2026-11-10"), Some(Priority::Low)),
            task("soon-none", Some("2026-11-10"), None),
            task("soon-high", Some("2026-11-10"), Some(Priority::High)),
        ];
        sort_tasks(&mut t);
        let order: Vec<_> = t.iter().map(|t| t.task_ref.as_str()).collect();
        assert_eq!(
            order,
            ["soon-high", "soon-low", "soon-none", "later", "undated"]
        );
    }
}
