//! Connector contracts. A connector implements [`Connector`] plus the
//! capability traits it supports. The hub only talks to these traits.

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::Result;
use crate::model::{ContainerRef, Event, Project, SourceRef, Task, TaskDraft};

/// Incremental changes to calendar entries, like [`TaskChanges`].
#[derive(Debug, Clone)]
pub struct EventChanges {
    pub upserted: Vec<Event>,
    pub removed: Vec<SourceRef>,
    pub cursor: Cursor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    TasksRead,
    TasksWrite,
    EventsRead,
    EventsWrite,
    ProjectsDiscover,
    MessagesRead,
    NotesRead,
    NotesWrite,
    Notify,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    /// Stable id, also the `connector` field of every [`SourceRef`].
    pub id: String,
    pub name: String,
    pub capabilities: Vec<Capability>,
}

pub trait Connector: Send + Sync {
    fn manifest(&self) -> Manifest;
}

/// Opaque sync position owned by the connector (timestamp, sync token, ...).
pub type Cursor = String;

#[derive(Debug, Clone, Default)]
pub struct TaskQuery {
    pub containers: Vec<ContainerRef>,
    pub due_on_or_before: Option<NaiveDate>,
    pub include_done: bool,
}

#[derive(Debug, Clone)]
pub struct TaskChanges {
    pub upserted: Vec<Task>,
    pub removed: Vec<SourceRef>,
    pub cursor: Cursor,
}

#[derive(Debug, Clone, Default)]
pub struct TaskPatch {
    pub title: Option<String>,
    pub status: Option<crate::model::TaskStatus>,
    /// A status option by its source name, instead of `status`.
    pub status_option: Option<String>,
    pub priority: Option<crate::model::Priority>,
    pub due: Option<Option<NaiveDate>>,
    /// Replaces the assignees (an empty list removes them all).
    pub assignees: Option<Vec<crate::model::PersonId>>,
    /// Moves the task to this project, through the database's project
    /// property (a task database without one implies its project).
    pub project: Option<crate::model::ProjectId>,
    /// `Some(None)` clears the size.
    pub size: Option<Option<crate::model::TaskSize>>,
    /// Makes the task a subtask of this task (an `external_id` in the same
    /// container); `Some(None)` takes it out of its parent.
    pub parent: Option<Option<String>>,
    /// Replaces the subtasks, in this order (`external_id`s in the same
    /// container): reorders them, adds or removes some.
    pub subtasks: Option<Vec<String>>,
    /// Replaces the tasks blocking it (`external_id`s in the same
    /// container); an empty list removes them all.
    pub blocked_by: Option<Vec<String>>,
    /// Other properties by name (as in [`crate::model::Task::properties`]);
    /// `null` clears one.
    pub properties: serde_json::Map<String, serde_json::Value>,
    pub body: Option<BodyEdit>,
}

/// A change to a task's page body (Markdown).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyEdit {
    /// Replaces the body. With `base` (a [`PageBody::version`]), refuses
    /// with [`crate::Error::Conflict`] if the body changed since.
    Replace {
        markdown: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<String>,
    },
    /// Adds blocks at the end; works on any body.
    Append { markdown: String },
    /// Adds blocks at the end of the section under the heading `heading`
    /// (any level, matched ignoring case and a trailing colon), before the
    /// next heading of the same or a higher level; inside it when it is a
    /// toggle heading. Without such a heading, the heading (`##`) and the
    /// blocks go at the end. A section that already holds the first block
    /// is left alone, so a retry does not add it twice. Works on any body.
    AppendUnder { heading: String, markdown: String },
}

/// A page body (a task's, a calendar entry's) as Markdown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageBody {
    pub markdown: String,
    /// Whether [`BodyEdit::Replace`] can rewrite it without losing content.
    pub editable: bool,
    /// Why it is not editable.
    pub reason: Option<String>,
    /// Changes whenever the editable content does.
    pub version: String,
    /// A limit cut the Markdown short (then it is not editable).
    pub truncated: bool,
}

#[async_trait]
pub trait TaskSource: Connector {
    /// Containers that hold tasks for the given account(s).
    async fn task_containers(&self) -> Result<Vec<ContainerRef>>;
    async fn list_tasks(&self, query: &TaskQuery) -> Result<Vec<Task>>;
    /// Incremental changes in one container since `cursor` (`None` = full sync).
    async fn task_changes(
        &self,
        container: &ContainerRef,
        cursor: Option<&Cursor>,
    ) -> Result<TaskChanges>;
}

#[async_trait]
pub trait TaskSink: Connector {
    /// `draft.target` must be set. `idempotency_key` lets retries from the
    /// outbox avoid creating duplicates.
    async fn create_task(&self, draft: &TaskDraft, idempotency_key: &str) -> Result<Task>;
    async fn update_task(&self, task: &SourceRef, patch: &TaskPatch) -> Result<Task>;
    /// Moves the task to the source's trash (Notion keeps it there for a
    /// while, to restore). The task as it was, or None when it was gone
    /// already.
    async fn delete_task(&self, task: &SourceRef) -> Result<Option<Task>> {
        Err(crate::Error::Unavailable(format!(
            "{} tasks cannot be deleted",
            task.container.connector
        )))
    }
    /// The task's page body.
    async fn task_body(&self, task: &SourceRef) -> Result<PageBody> {
        Err(crate::Error::Unavailable(format!(
            "{} task bodies are not supported",
            task.container.connector
        )))
    }
}

#[async_trait]
pub trait ProjectDiscovery: Connector {
    /// Projects found in the source (e.g. Notion project pages and their
    /// child task/calendar databases). Overrides from `config/projects.yaml`
    /// are merged by the hub.
    async fn discover_projects(&self) -> Result<Vec<Project>>;
}

#[async_trait]
pub trait EventSource: Connector {
    async fn list_events(
        &self,
        container: &ContainerRef,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<Event>>;
}
