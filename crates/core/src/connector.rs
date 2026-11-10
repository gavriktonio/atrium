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
    pub priority: Option<crate::model::Priority>,
    pub due: Option<Option<NaiveDate>>,
    /// Replaces the assignees (an empty list removes them all).
    pub assignees: Option<Vec<crate::model::PersonId>>,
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
