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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub source: SourceRef,
    pub title: String,
    pub status: Option<TaskStatus>,
    pub priority: Option<Priority>,
    pub due: Option<NaiveDate>,
    pub project: Option<ProjectId>,
    pub assignees: Vec<PersonId>,
    pub url: Option<String>,
    pub updated_at: DateTime<Utc>,
    /// When the task was created in its source; orders the hub's task keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
    /// Source fields that are not normalised (mapping `passthrough`), keyed by
    /// the source property name.
    #[serde(default)]
    pub extra: Map<String, Value>,
}

/// Fields for creating a task. The target container decides which mapping
/// is used to write it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TaskDraft {
    pub title: String,
    pub target: Option<ContainerRef>,
    pub status: Option<TaskStatus>,
    pub priority: Option<Priority>,
    pub due: Option<NaiveDate>,
    pub project: Option<ProjectId>,
    #[serde(default)]
    pub assignees: Vec<PersonId>,
    /// Page body (Markdown), e.g. the captured text and a back-link.
    pub body: Option<String>,
    pub source_link: Option<String>,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub source: SourceRef,
    pub title: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub all_day: bool,
    pub project: Option<ProjectId>,
    #[serde(default)]
    pub attendees: Vec<PersonId>,
    pub url: Option<String>,
    #[serde(default)]
    pub extra: Map<String, Value>,
}
