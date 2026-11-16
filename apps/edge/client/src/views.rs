//! What the dashboard shows, one view per screen, and how each is fetched
//! from the hub. A view is built only from `/v1` operations (ADR 0012); the
//! UI gets it as JSON through a Tauri command.

use std::collections::{BTreeSet, HashSet};

use atrium_core::api::{
    CalendarInfo, MeetingItem, MeetingListQuery, PersonLoad, ProjectsQuery, ProjectsResponse,
    ReviewCounts, ReviewedTask, SearchHit, TaskItem, TaskListQuery, TaskReviewQuery,
};
use atrium_core::inbox::{InboxItem, InboxListQuery, ItemKind, ItemState};
use atrium_core::model::{AccountId, PersonId, ProjectId, TaskStatus};
use chrono::{Datelike, Days, Months, NaiveDate, Utc};
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};

use crate::{ClientError, HubClient};

/// An email shown in full under an item's "Where it came from": Gmail's
/// from the hub, work mail's from Apple Mail on the Mac.
#[derive(Debug, Clone, Default, Serialize)]
pub struct EmailView {
    pub from: Option<String>,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: String,
    pub received_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The plain-text body; none once the hub dropped it, or before Mail
    /// downloaded it.
    pub body: Option<String>,
    /// The passages that prompted the item, to highlight.
    pub highlights: Vec<String>,
}

impl EmailView {
    /// A message from the hub, with the item's excerpt to highlight.
    pub fn from_message(m: atrium_core::api::MessageItem, excerpt: Option<String>) -> Self {
        let show = |a: &atrium_core::api::MessageAddress| match &a.name {
            Some(n) if !n.is_empty() => format!("{n} <{}>", a.email),
            _ => a.email.clone(),
        };
        Self {
            from: m.from.as_ref().map(show),
            to: m.to.iter().map(show).collect(),
            cc: m.cc.iter().map(show).collect(),
            subject: m.subject,
            received_at: Some(m.received_at),
            body: m.body,
            highlights: excerpt
                .into_iter()
                .filter(|e| !e.trim().is_empty())
                .collect(),
        }
    }
}

/// Days the Calendar view shows, today included (the Schedule on Today
/// and the next days come from it too).
pub const CALENDAR_DAYS: u64 = 14;
/// The most tasks one `tasks.list` returns.
pub const LIST_LIMIT: usize = 200;
/// Background snippets on a project's page.
const BACKGROUND_HITS: usize = 3;
/// How far back Review and the Done lists look.
pub const DONE_DAYS: u32 = 14;
/// Days a month view reaches beyond its month on each side, so the grid's
/// first and last weeks and a three-week agenda are covered.
const MONTH_MARGIN: u64 = 7;

/// One cached view. Its name (`today`, `project:<id>`, `month:2026-11`) is
/// what the UI passes to the commands and gets back in `views:changed`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ViewKey {
    Today,
    Inbox,
    Projects,
    Project(ProjectId),
    Calendar,
    /// Every open task the token may read, everyone's.
    Tasks,
    /// `tasks.review` for every project.
    Review,
    /// Calendar entries for one month (its first day), with a margin.
    Month(NaiveDate),
}

impl ViewKey {
    pub fn name(&self) -> String {
        match self {
            Self::Today => "today".into(),
            Self::Inbox => "inbox".into(),
            Self::Projects => "projects".into(),
            Self::Project(id) => format!("project:{id}"),
            Self::Calendar => "calendar".into(),
            Self::Tasks => "tasks".into(),
            Self::Review => "review".into(),
            Self::Month(d) => format!("month:{}", d.format("%Y-%m")),
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "today" => Some(Self::Today),
            "inbox" => Some(Self::Inbox),
            "projects" => Some(Self::Projects),
            "calendar" => Some(Self::Calendar),
            "tasks" => Some(Self::Tasks),
            "review" => Some(Self::Review),
            _ => {
                if let Some(m) = s.strip_prefix("month:") {
                    return NaiveDate::parse_from_str(&format!("{m}-01"), "%Y-%m-%d")
                        .ok()
                        .map(Self::Month);
                }
                s.strip_prefix("project:")
                    .filter(|id| !id.is_empty())
                    .map(|id| Self::Project(id.to_owned()))
            }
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

/// Today: the hub's date and the user, the Inbox count and today's
/// calendar entries. The task sections are built from [`TasksView`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodayView {
    /// Today in the hub's time zone.
    pub date: NaiveDate,
    pub timezone: String,
    pub me: Option<PersonId>,
    /// `tasks.today`: the user's open tasks due today or earlier.
    pub tasks: Vec<TaskItem>,
    /// Ready inbox items that aren't snoozed, for the Inbox prompt.
    pub inbox: usize,
    pub note: Option<String>,
    /// Today's calendar entries, earliest first.
    #[serde(default)]
    pub meetings: Vec<MeetingItem>,
    /// Whether the token may read calendar entries (`meetings:read`).
    #[serde(default)]
    pub calendar: bool,
}

/// Every open task, everyone's: the lists on Today, Tasks and the project
/// pages filter it in the UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TasksView {
    pub tasks: Vec<TaskItem>,
    /// Some open tasks may be missing: a list the hub cut at
    /// [`LIST_LIMIT`] could not be split further.
    pub truncated: bool,
}

/// Calendar entries from `from` to `to`, and (for `calendar`, not for a
/// month) the calendars a New entry can go to.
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
    /// The month this is, for a month view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub month: Option<NaiveDate>,
}

/// The Inbox: ready items, newest first, snoozed ones with their time
/// (ADR 0030); and the meeting notes done in the last [`DONE_DAYS`], to
/// process again.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboxView {
    pub items: Vec<InboxItem>,
    #[serde(default)]
    pub done: Vec<InboxItem>,
}

/// The projects, their databases and people.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectsView {
    #[serde(flatten)]
    pub directory: ProjectsResponse,
}

/// One project: its open tasks and background from the knowledge base.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectView {
    pub project: ProjectId,
    pub tasks: Vec<TaskItem>,
    pub truncated: bool,
    pub background: Vec<SearchHit>,
}

/// One project's counts and people from `tasks.review`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectReview {
    pub project: ProjectId,
    pub counts: ReviewCounts,
    pub people: Vec<PersonLoad>,
}

/// Review: every project's flagged open tasks and recently finished ones.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewView {
    /// The hub's date the day counts are relative to.
    pub date: Option<NaiveDate>,
    pub idle_days: u32,
    pub stale_days: u32,
    pub done_days: u32,
    /// Open tasks with their warnings, every project's.
    pub flagged: Vec<ReviewedTask>,
    /// Done and cancelled tasks last edited within `done_days`, most
    /// recent first.
    pub done: Vec<TaskItem>,
    /// A project had more recently done tasks than the hub lists.
    pub done_truncated: bool,
    pub projects: Vec<ProjectReview>,
    /// Projects the hub would not review (an older hub, a missing scope).
    pub failed: Vec<ProjectId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "view", rename_all = "snake_case")]
pub enum ViewData {
    Today(TodayView),
    Inbox(InboxView),
    Projects(ProjectsView),
    Project(ProjectView),
    Calendar(CalendarView),
    Tasks(TasksView),
    Review(ReviewView),
}

impl ViewData {
    /// Every task in the view.
    pub fn tasks_mut(&mut self) -> Vec<&mut TaskItem> {
        match self {
            Self::Today(v) => v.tasks.iter_mut().collect(),
            Self::Project(v) => v.tasks.iter_mut().collect(),
            Self::Tasks(v) => v.tasks.iter_mut().collect(),
            Self::Review(v) => v
                .flagged
                .iter_mut()
                .map(|f| &mut f.task)
                .chain(v.done.iter_mut())
                .collect(),
            Self::Inbox(_) | Self::Projects(_) | Self::Calendar(_) => Vec::new(),
        }
    }

    pub fn tasks(&self) -> Vec<&TaskItem> {
        match self {
            Self::Today(v) => v.tasks.iter().collect(),
            Self::Project(v) => v.tasks.iter().collect(),
            Self::Tasks(v) => v.tasks.iter().collect(),
            Self::Review(v) => v
                .flagged
                .iter()
                .map(|f| &f.task)
                .chain(v.done.iter())
                .collect(),
            Self::Inbox(_) | Self::Projects(_) | Self::Calendar(_) => Vec::new(),
        }
    }

    /// Drops a task from the view; true when it was in it.
    pub fn drop_task(&mut self, task_ref: &str) -> bool {
        let keep = |t: &TaskItem| t.task_ref != task_ref;
        let before = self.tasks().len();
        match self {
            Self::Today(v) => v.tasks.retain(keep),
            Self::Project(v) => v.tasks.retain(keep),
            Self::Tasks(v) => v.tasks.retain(keep),
            Self::Review(v) => {
                v.flagged.retain(|f| keep(&f.task));
                v.done.retain(keep);
            }
            Self::Inbox(_) | Self::Projects(_) | Self::Calendar(_) => {}
        }
        self.tasks().len() != before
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

/// Not done or cancelled.
pub fn is_open(t: &TaskItem) -> bool {
    !matches!(t.status, Some(TaskStatus::Done | TaskStatus::Cancelled))
}

/// Fetches one view. `today` is the date the Calendar starts on;
/// `project_name` is what a project's background is searched for (its id
/// when unknown).
pub async fn fetch(
    client: &HubClient,
    key: &ViewKey,
    today: NaiveDate,
    project_name: Option<&str>,
) -> Result<ViewData, ClientError> {
    Ok(match key {
        ViewKey::Today => ViewData::Today(fetch_today(client).await?),
        ViewKey::Inbox => ViewData::Inbox(fetch_inbox(client).await?),
        // Archived ones too: Settings lists them, and the screens hide them.
        ViewKey::Projects => ViewData::Projects(ProjectsView {
            directory: client
                .list_projects(&ProjectsQuery {
                    include_archived: true,
                })
                .await?,
        }),
        ViewKey::Project(id) => {
            ViewData::Project(fetch_project(client, id, project_name.unwrap_or(id)).await?)
        }
        ViewKey::Calendar => {
            let to = today + Days::new(CALENDAR_DAYS - 1);
            ViewData::Calendar(fetch_calendar(client, today, to, true, None).await?)
        }
        ViewKey::Month(first) => {
            let (from, to) = month_range(*first);
            ViewData::Calendar(fetch_calendar(client, from, to, false, Some(*first)).await?)
        }
        ViewKey::Tasks => ViewData::Tasks(fetch_tasks(client).await?),
        ViewKey::Review => ViewData::Review(fetch_review(client).await?),
    })
}

/// The days a month view covers: the month and [`MONTH_MARGIN`] on each side.
pub fn month_range(first: NaiveDate) -> (NaiveDate, NaiveDate) {
    let first = first.with_day(1).unwrap_or(first);
    let last = first + Months::new(1) - Days::new(1);
    (
        first - Days::new(MONTH_MARGIN),
        last + Days::new(MONTH_MARGIN),
    )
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

async fn fetch_calendar(
    client: &HubClient,
    from: NaiveDate,
    to: NaiveDate,
    with_calendars: bool,
    month: Option<NaiveDate>,
) -> Result<CalendarView, ClientError> {
    let status = async {
        if with_calendars {
            Some(client.calendar_status().await)
        } else {
            None
        }
    };
    let (list, status) = tokio::join!(meetings(client, from, to), status);
    let (available, mut meetings, truncated) = match list? {
        Some((m, t)) => (true, m, t),
        None => (false, Vec::new(), false),
    };
    let (calendars, timezone) = match status {
        Some(Ok(s)) => (s.calendars, s.timezone),
        Some(Err(e)) if !e.is_rejected() => return Err(e),
        _ => (Vec::new(), String::new()),
    };
    sort_meetings(&mut meetings);
    Ok(CalendarView {
        from,
        to,
        timezone,
        meetings,
        truncated,
        calendars,
        available,
        month,
    })
}

async fn fetch_inbox(client: &HubClient) -> Result<InboxView, ClientError> {
    let done = InboxListQuery {
        state: Some("done".into()),
        kind: Some(ItemKind::MeetingNote),
        limit: Some(100),
        ..InboxListQuery::default()
    };
    let ready = InboxListQuery::default();
    let (items, done) = tokio::join!(client.inbox(&ready), client.inbox(&done));
    let since = Utc::now() - chrono::Duration::days(DONE_DAYS.into());
    let mut done: Vec<InboxItem> = done?
        .into_iter()
        .filter(|s| {
            s.kind == ItemKind::MeetingNote
                && s.state == ItemState::Done
                && s.decided_at.is_none_or(|t| t >= since)
        })
        .collect();
    done.sort_by_key(|s| std::cmp::Reverse(s.decided_at));
    Ok(InboxView {
        items: items?,
        done,
    })
}

async fn fetch_today(client: &HubClient) -> Result<TodayView, ClientError> {
    let today = client.today().await?;
    let ready = InboxListQuery {
        hide_snoozed: true,
        ..InboxListQuery::default()
    };
    let (pending, schedule) = tokio::join!(
        client.inbox(&ready),
        meetings(client, today.date, today.date)
    );
    let (calendar, mut meetings) = match schedule? {
        Some((m, _)) => (true, m),
        None => (false, Vec::new()),
    };
    sort_meetings(&mut meetings);
    Ok(TodayView {
        date: today.date,
        timezone: today.timezone,
        me: today.me,
        tasks: today.tasks,
        inbox: pending?.len(),
        note: today.note,
        meetings,
        calendar,
    })
}

/// `tasks.list` stops at [`LIST_LIMIT`]. Every open task is read one
/// account at a time; an account the hub cuts is read again one project at
/// a time. What still cannot be read whole (a project over the limit, or
/// tasks without a project in a cut account) makes the view `truncated`.
async fn fetch_tasks(client: &HubClient) -> Result<TasksView, ClientError> {
    let directory = client.projects().await?;
    let accounts: BTreeSet<AccountId> = directory
        .databases
        .iter()
        .map(|d| d.account.clone())
        .chain(directory.projects.iter().filter_map(|p| p.account.clone()))
        .collect();
    let list = |account: Option<AccountId>, project: Option<ProjectId>| {
        let q = TaskListQuery {
            account,
            project,
            limit: Some(LIST_LIMIT),
            ..TaskListQuery::default()
        };
        async move { client.list_tasks(&q).await }
    };
    let firsts = join_all(accounts.iter().map(|a| list(Some(a.clone()), None))).await;
    let mut tasks = Vec::new();
    let mut seen = HashSet::new();
    let mut truncated = false;
    let mut keep = |list: Vec<TaskItem>, tasks: &mut Vec<TaskItem>| {
        for t in list {
            if seen.insert(t.task_ref.clone()) {
                tasks.push(t);
            }
        }
    };
    for (account, first) in accounts.iter().zip(firsts) {
        let first = first?;
        if !first.truncated {
            keep(first.tasks, &mut tasks);
            continue;
        }
        let loose = first.tasks.iter().any(|t| t.project.is_none());
        truncated |= loose;
        keep(first.tasks, &mut tasks);
        let projects: Vec<ProjectId> = directory
            .projects
            .iter()
            .filter(|p| p.account.as_ref() == Some(account))
            .map(|p| p.id.clone())
            .collect();
        let parts = join_all(
            projects
                .into_iter()
                .map(|p| list(Some(account.clone()), Some(p))),
        )
        .await;
        for part in parts {
            let part = part?;
            truncated |= part.truncated;
            keep(part.tasks, &mut tasks);
        }
    }
    sort_tasks(&mut tasks);
    Ok(TasksView { tasks, truncated })
}

/// `tasks.review` for every project, merged. A project the hub will not
/// review is listed in `failed`; an unreachable hub fails the view.
async fn fetch_review(client: &HubClient) -> Result<ReviewView, ClientError> {
    let directory = client.projects().await?;
    let reviews = join_all(directory.projects.iter().map(|p| {
        let q = TaskReviewQuery {
            project: p.id.clone(),
            done_days: Some(DONE_DAYS),
            ..TaskReviewQuery::default()
        };
        async move { (q.project.clone(), client.review_tasks(&q).await) }
    }))
    .await;
    let mut view = ReviewView {
        date: None,
        idle_days: 14,
        stale_days: 30,
        done_days: DONE_DAYS,
        flagged: Vec::new(),
        done: Vec::new(),
        done_truncated: false,
        projects: Vec::new(),
        failed: Vec::new(),
    };
    let mut seen = HashSet::new();
    for (project, r) in reviews {
        match r {
            Ok(r) => {
                view.date = Some(r.date);
                (view.idle_days, view.stale_days, view.done_days) =
                    (r.idle_days, r.stale_days, r.done_days);
                view.done_truncated |= r.recently_done_truncated;
                view.flagged.extend(
                    r.flagged
                        .into_iter()
                        .filter(|f| seen.insert(f.task.task_ref.clone())),
                );
                view.done.extend(
                    r.recently_done
                        .into_iter()
                        .filter(|t| seen.insert(t.task_ref.clone())),
                );
                view.projects.push(ProjectReview {
                    project,
                    counts: r.counts,
                    people: r.people,
                });
            }
            Err(e) if e.is_unreachable() => return Err(e),
            Err(e) => {
                tracing::debug!(project, error = %e, "no review for the project");
                view.failed.push(project);
            }
        }
    }
    view.done.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
    Ok(view)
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
        client.search(name, Some(id), false, Some(BACKGROUND_HITS))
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
            thread: None,
            size: None,
            parent: None,
            subtasks: vec![],
            progress: None,
            next: None,
            blocked_by: vec![],
            blocking: vec![],
            blocked: false,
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
            ViewKey::Tasks,
            ViewKey::Review,
            ViewKey::Month("2026-11-01".parse().unwrap()),
        ] {
            assert_eq!(ViewKey::parse(&k.name()), Some(k));
        }
        assert_eq!(ViewKey::parse("project:"), None);
        assert_eq!(ViewKey::parse("tasks"), Some(ViewKey::Tasks));
        assert_eq!(ViewKey::parse("month:2026-13"), None);
        assert_eq!(ViewKey::parse("planner"), None);
        assert_eq!(
            ViewKey::Month("2026-11-01".parse().unwrap()).file_name(),
            "month%3a2026-11.json"
        );
        let evil = ViewKey::Project("../../etc".into());
        assert_eq!(evil.file_name(), "project%3a%2e%2e%2f%2e%2e%2fetc.json");
        assert_eq!(ViewKey::Today.file_name(), "today.json");
    }

    #[test]
    fn a_month_view_covers_its_grid() {
        let (from, to) = month_range("2026-02-01".parse().unwrap());
        assert_eq!(
            (from.to_string(), to.to_string()),
            ("2026-01-25".into(), "2026-03-07".into())
        );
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
