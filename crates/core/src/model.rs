//! Canonical entities. Every entity keeps a [`SourceRef`] to where it lives
//! and an `extra` map for source fields the canonical model does not cover,
//! so normalising never loses data.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Configured account of a connector, e.g. `personal` or `work` for Notion.
pub type AccountId = String;

/// Atrium's own stable id for a project or person (slug, e.g. `pixengine`).
pub type ProjectId = String;
pub type PersonId = String;

/// A container that holds entities in a source system,
/// e.g. a Notion data source or a Google calendar.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ContainerRef {
    pub connector: String,
    pub account: AccountId,
    pub container_id: String,
}

/// Where an entity lives in its source system.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SourceRef {
    #[serde(flatten)]
    pub container: ContainerRef,
    pub external_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Todo,
    InProgress,
    Blocked,
    Done,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Urgent,
    High,
    Medium,
    Low,
}

/// A task's own effort (ADR 0022). It says nothing about subtasks: a
/// `Feature` may have none, a `Quick` task may have several.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TaskSize {
    /// Under 30 minutes.
    Quick,
    /// One block of 1–3 hours.
    Session,
    /// Several sessions.
    Feature,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub source: SourceRef,
    pub title: String,
    pub status: Option<TaskStatus>,
    /// The source's own name for the status (a Notion status or select
    /// option, e.g. `In review`); `status` is what it means canonically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_option: Option<String>,
    pub priority: Option<Priority>,
    pub due: Option<NaiveDate>,
    pub project: Option<ProjectId>,
    pub assignees: Vec<PersonId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<TaskSize>,
    /// The parent task's `external_id`, in the same container (a
    /// self-relation, Notion's `Parent item`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// The subtasks' `external_id`s, in the same container and in the
    /// source's order (Notion's `Sub-items`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtasks: Vec<String>,
    /// The `external_id`s of the tasks that have to be finished before this
    /// one, in the same container (a self-relation, Notion's `Blocked by`;
    /// ADR 0028).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<String>,
    /// The other side of it: the tasks this one holds up (`Blocking`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocking: Vec<String>,
    pub url: Option<String>,
    pub updated_at: DateTime<Utc>,
    /// When the task was created in its source; orders the hub's task keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
    /// Source fields that are not normalised (mapping `passthrough`), keyed by
    /// the source property name.
    #[serde(default)]
    pub extra: Map<String, Value>,
    /// Every source property no canonical field is mapped to, by name, as a
    /// simple JSON value (text, number, bool, option name(s), date or
    /// `{start, end}`, people and relation ids).
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub properties: Map<String, Value>,
}

/// Fields for creating a task. The target container decides which mapping
/// is used to write it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TaskDraft {
    pub title: String,
    pub target: Option<ContainerRef>,
    pub status: Option<TaskStatus>,
    /// A status option of the target by name, instead of `status`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_option: Option<String>,
    pub priority: Option<Priority>,
    pub due: Option<NaiveDate>,
    pub project: Option<ProjectId>,
    #[serde(default)]
    pub assignees: Vec<PersonId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<TaskSize>,
    /// The parent task's `external_id` in the target container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// The `external_id`s of the tasks blocking it, in the target container.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<String>,
    /// The `external_id`s of the tasks it blocks (the other side of the
    /// dependency), in the target container.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocking: Vec<String>,
    /// Page body (Markdown), e.g. the captured text and a back-link.
    pub body: Option<String>,
    pub source_link: Option<String>,
    /// Other properties of the target by name, as in [`Task::properties`].
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub properties: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
    /// The project's page in its source system (e.g. its Notion page).
    pub page: Option<SourceRef>,
    /// Where tasks for this project are created; the first is the default.
    #[serde(default)]
    pub task_containers: Vec<ContainerRef>,
    #[serde(default)]
    pub calendar_containers: Vec<ContainerRef>,
    #[serde(default)]
    pub people: Vec<PersonId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Identity {
    pub connector: String,
    pub account: AccountId,
    pub external_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Person {
    pub id: PersonId,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub emails: Vec<String>,
    /// The person's user ids in source systems (e.g. Notion user per workspace).
    #[serde(default)]
    pub identities: Vec<Identity>,
}

/// What a calendar entry is. Mappings translate source values (a Notion
/// `Type` select, a Google event type) to these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Meeting,
    /// Holidays, leave, out of office.
    TimeOff,
    Deadline,
    Other,
}

/// A calendar entry. All-day entries run from midnight UTC of their first
/// day to midnight UTC after their last day, and are read by date.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub source: SourceRef,
    pub title: String,
    pub start: DateTime<Utc>,
    /// Exclusive.
    pub end: DateTime<Utc>,
    pub all_day: bool,
    #[serde(default)]
    pub kind: Option<EventKind>,
    pub project: Option<ProjectId>,
    #[serde(default)]
    pub attendees: Vec<PersonId>,
    #[serde(default)]
    pub location: Option<String>,
    pub url: Option<String>,
    pub updated_at: DateTime<Utc>,
    /// The ref of the recurring series this entry is an occurrence of
    /// (a row of a Recurring events database, ADR 0039).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series: Option<String>,
    #[serde(default)]
    pub extra: Map<String, Value>,
}

/// Fields for creating a calendar entry. The target container decides
/// which mapping (Notion) or calendar (Google) is written.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventDraft {
    pub title: String,
    pub target: Option<ContainerRef>,
    pub start: DateTime<Utc>,
    /// Exclusive. All-day entries end at midnight UTC after their last day.
    pub end: DateTime<Utc>,
    pub all_day: bool,
    /// IANA time zone the entry was made in (Google events keep it);
    /// None uses the calendar's.
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub kind: Option<EventKind>,
    #[serde(default)]
    pub project: Option<ProjectId>,
    #[serde(default)]
    pub attendees: Vec<PersonId>,
    #[serde(default)]
    pub location: Option<String>,
    /// Notes (Markdown in Notion's page body, the description in Google).
    #[serde(default)]
    pub body: Option<String>,
}

/// When an entry happens, for [`EventPatch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventTime {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub all_day: bool,
}

/// Changes to a calendar entry; `None` leaves a field as it is.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EventPatch {
    pub title: Option<String>,
    pub time: Option<EventTime>,
    pub timezone: Option<String>,
    pub kind: Option<EventKind>,
    /// `Some(None)` removes the project.
    pub project: Option<Option<ProjectId>>,
    /// Replaces the attendees (an empty list removes them all).
    pub attendees: Option<Vec<PersonId>>,
    /// `Some(None)` removes the location.
    pub location: Option<Option<String>>,
    /// A change to the page body (Notion entries only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<crate::connector::BodyEdit>,
}

impl EventPatch {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl Event {
    /// The first and last day the entry covers: the literal dates for an
    /// all-day entry, the dates in `tz` for a timed one.
    pub fn days<Tz: chrono::TimeZone>(&self, tz: &Tz) -> (NaiveDate, NaiveDate) {
        if self.all_day {
            let last = (self.end - chrono::TimeDelta::days(1)).date_naive();
            let first = self.start.date_naive();
            (first, last.max(first))
        } else {
            let first = self.start.with_timezone(tz).date_naive();
            // An entry ending at midnight does not cover the next day.
            let end = self.end - chrono::TimeDelta::nanoseconds(1);
            (first, end.with_timezone(tz).date_naive().max(first))
        }
    }
}
