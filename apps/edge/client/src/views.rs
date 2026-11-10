//! What the dashboard shows, one view per screen, and how each is fetched
//! from the hub. A view is built only from `/v1` operations (ADR 0012); the
//! UI gets it as JSON through a Tauri command.

use std::collections::HashSet;

use atrium_core::api::{ProjectsResponse, SearchHit, TaskItem, TaskListQuery};
use atrium_core::model::{PersonId, ProjectId, TaskStatus};
use atrium_core::suggestion::Suggestion;
use chrono::{Days, NaiveDate};
use serde::{Deserialize, Serialize};

use crate::{ClientError, HubClient};

/// How far ahead Today looks, after today.
pub const UPCOMING_DAYS: u64 = 7;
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
}

impl ViewKey {
    pub fn name(&self) -> String {
        match self {
            Self::Today => "today".into(),
            Self::Inbox => "inbox".into(),
            Self::Projects => "projects".into(),
            Self::Project(id) => format!("project:{id}"),
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "today" => Some(Self::Today),
            "inbox" => Some(Self::Inbox),
            "projects" => Some(Self::Projects),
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
}

impl ViewData {
    /// Every task in the view.
    pub fn tasks_mut(&mut self) -> &mut [TaskItem] {
        match self {
            Self::Today(v) => &mut v.tasks,
            Self::Project(v) => &mut v.tasks,
            Self::Inbox(_) | Self::Projects(_) => &mut [],
        }
    }

    pub fn tasks(&self) -> &[TaskItem] {
        match self {
            Self::Today(v) => &v.tasks,
            Self::Project(v) => &v.tasks,
            Self::Inbox(_) | Self::Projects(_) => &[],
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
    let (upcoming, pending) = tokio::join!(client.list_tasks(&upcoming), client.pending());
    let mut tasks = today.tasks;
    let mut seen: HashSet<String> = tasks.iter().map(|t| t.task_ref.clone()).collect();
    tasks.extend(
        upcoming?
            .tasks
            .into_iter()
            .filter(|t| seen.insert(t.task_ref.clone())),
    );
    sort_tasks(&mut tasks);
    Ok(TodayView {
        date: today.date,
        timezone: today.timezone,
        me: today.me,
        tasks,
        inbox: pending?.len(),
        note: today.note,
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
        }
    }

    #[test]
    fn view_names_round_trip_and_files_stay_in_the_folder() {
        for k in [
            ViewKey::Today,
            ViewKey::Inbox,
            ViewKey::Projects,
            ViewKey::Project("home".into()),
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
