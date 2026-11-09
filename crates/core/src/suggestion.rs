//! AI-proposed actions that wait for the user to confirm.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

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
    },
    Email {
        message_id: String,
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
