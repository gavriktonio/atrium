//! AI-proposed actions that wait for the user to confirm.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::api::{CreateMeetingRequest, UpdateTaskRequest};
use crate::capture::CapturePayload;
use crate::model::TaskDraft;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Origin {
    Capture(CapturePayload),
    Meeting {
        note_id: String,
        event_id: Option<String>,
        /// The passage of the note's summary the action comes from.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        excerpt: Option<String>,
    },
    Email {
        message_id: String,
        /// The mail account it came to (a Gmail account id, `work`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
        /// Who sent it, as the message names them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subject: Option<String>,
        /// The passage that asks for the action.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        excerpt: Option<String>,
        /// A link that opens the message.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        link: Option<String>,
    },
    Agent {
        client: String,
    },
}

/// One guessed field, shown to the user as a pre-filled dropdown.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FieldGuess {
    /// Canonical field name: `project`, `target`, `assignees`, `priority`, `due`, `title`.
    pub field: String,
    pub value: Value,
    /// 0.0–1.0.
    pub confidence: f32,
    /// Short human-readable reason, e.g. `"blocks the demo"`.
    pub reason: Option<String>,
    /// Other plausible values, best first.
    #[serde(default)]
    pub alternatives: Vec<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SuggestionStatus {
    Pending,
    Accepted,
    Dismissed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    CreateTask(TaskDraft),
    /// Changes one existing task (ADR 0030).
    UpdateTask {
        /// The task's ref (a key is resolved to its ref when the item is
        /// added).
        task: String,
        /// What changes, as `tasks.update` takes it. Its
        /// `idempotency_key` is ignored: the hub keys the write by the item.
        change: UpdateTaskRequest,
    },
    /// Creates a calendar entry, as `meetings.create` takes it (ADR 0030).
    /// Nobody is invited.
    CreateEvent(CreateMeetingRequest),
}

impl Action {
    /// The action's name in JSON: `create_task`, `update_task`,
    /// `create_event`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::CreateTask(_) => "create_task",
            Self::UpdateTask { .. } => "update_task",
            Self::CreateEvent(_) => "create_event",
        }
    }

    /// The title it would give what it makes or changes, if it names one.
    pub fn title(&self) -> Option<&str> {
        match self {
            Self::CreateTask(d) => Some(&d.title),
            Self::UpdateTask { change, .. } => change.title.as_deref(),
            Self::CreateEvent(m) => Some(&m.title),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Suggestion {
    pub id: Uuid,
    pub action: Action,
    pub origin: Origin,
    #[serde(default)]
    pub guesses: Vec<FieldGuess>,
    pub status: SuggestionStatus,
    pub created_at: DateTime<Utc>,
}
