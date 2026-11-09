//! Request and response bodies of the hub's HTTP API (`/v1/...`), shared by
//! the hub and its clients (the edge app, later the dashboard).
//!
//! Every `/v1` route needs `Authorization: Bearer <token>`.
//!
//! | Route | Body | Answer |
//! |---|---|---|
//! | `GET /v1/form-options` | | [`FormOptions`] |
//! | `POST /v1/captures` | [`CaptureRequest`] | [`CaptureResponse`] |
//! | `GET /v1/suggestions?status=pending` | | `Vec<Suggestion>` |
//! | `GET /v1/suggestions/{id}` | | [`Suggestion`] |
//! | `POST /v1/suggestions/{id}/accept` | [`AcceptRequest`] | [`AcceptResponse`] |
//! | `POST /v1/suggestions/{id}/dismiss` | | [`Suggestion`] |
//! | `POST /v1/debug/llm-input` | [`LlmInputRequest`] | [`LlmInput`] |
//!
//! Errors come back as a non-2xx status with an [`ApiError`] body.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::capture::CapturePayload;
use crate::model::{ContainerRef, PersonId, ProjectId, TaskDraft};
use crate::suggestion::Suggestion;

/// What the capture form can offer: only targets the hub can write to
/// (a mapped data source in a writable account).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FormOptions {
    pub projects: Vec<ProjectOption>,
    /// Every writable task database, including ones outside a project.
    pub targets: Vec<TargetOption>,
    pub people: Vec<PersonOption>,
    /// The user's own person id, if configured and found.
    pub me: Option<PersonId>,
    /// When the project and people lists were last read from the sources.
    pub refreshed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectOption {
    pub id: ProjectId,
    pub name: String,
    /// The project's task databases, the default first. Each one is also
    /// listed in [`FormOptions::targets`].
    pub targets: Vec<ContainerRef>,
    /// Who can be assigned a task in this project: people every one of its
    /// task databases accepts as assignee. Empty when no database has an
    /// assignee field.
    #[serde(default)]
    pub people: Vec<PersonId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetOption {
    pub target: ContainerRef,
    /// Database name, e.g. `Tasks`.
    pub name: String,
    /// Project name for project databases, for labels like `PixEngine · Tasks`.
    pub project: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonOption {
    pub id: PersonId,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureRequest {
    /// Chosen by the client. Sending the same id again returns the
    /// suggestion already made for it, so queued captures can be retried.
    pub client_id: Uuid,
    pub capture: CapturePayload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureResponse {
    pub suggestion: Suggestion,
    /// Set when guessing failed (no AI provider reachable, bad answer). The
    /// suggestion is still made, with the selection as its title.
    pub guess_error: Option<String>,
}

/// Debugging: what the model would get for a capture, without calling it or
/// making a suggestion.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmInputRequest {
    pub capture: CapturePayload,
}

/// The task-guessing request exactly as the hub sends it to the model:
/// rendered from the capture and the current project registry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmInput {
    /// Prompt template id, e.g. `guess_task_properties/v2`.
    pub template: String,
    pub system: String,
    pub user: String,
    /// The JSON schema the answer must follow.
    pub schema: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceptRequest {
    /// The task as the user submitted it. `target` is required.
    pub draft: TaskDraft,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteStatus {
    /// Written to the target system.
    Sent,
    /// Queued in the outbox; the hub keeps retrying.
    Queued,
    /// Refused or out of attempts; nothing was written.
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceptResponse {
    pub status: WriteStatus,
    /// Link to the created task, once sent.
    pub url: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
}
