//! Inbox items: one thing waiting for the user to decide, a suggestion
//! with one action or a meeting note to push and process (ADR 0030).

use chrono::{DateTime, FixedOffset, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::{AcceptResponse, CreateMeetingRequest, MeetingItem};
use crate::model::AccountId;
use crate::suggestion::{Action, FieldGuess, Origin};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    /// One action Atrium would take: `action` is set.
    Suggestion,
    /// A meeting note to push to Notion and process: `note` is set.
    MeetingNote,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    /// In the Inbox, waiting for the user (unless snoozed).
    Ready,
    /// Handed off to an agent; not in the Inbox.
    Processing,
    /// Accepted, completed, or (a note) pushed and processed.
    Done,
    Dismissed,
}

impl ItemState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Processing => "processing",
            Self::Done => "done",
            Self::Dismissed => "dismissed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "ready" => Self::Ready,
            "processing" => Self::Processing,
            "done" => Self::Done,
            "dismissed" => Self::Dismissed,
            _ => return None,
        })
    }
}

/// A meeting note, as the OpenWhispr watcher found it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct MeetingNote {
    /// The note's id in its source.
    pub note_id: String,
    /// The calendar entry it belongs to (a meeting ref), when one matched.
    pub meeting: Option<String>,
    /// That entry's title and page, for showing it without the entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meeting_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meeting_url: Option<String>,
    pub title: String,
    pub started_at: Option<DateTime<Utc>>,
    pub minutes: Option<u32>,
    /// Who took part, as names.
    pub people: Vec<String>,
    /// The summary that Push to Notion adds under "AI Summary".
    pub summary: String,
}

/// A meeting note's two steps; it is done when both are.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct NoteSteps {
    pub pushed_at: Option<DateTime<Utc>>,
    /// The Notion page the summary went to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pushed_to: Option<String>,
    /// Set while an agent is processing the note.
    pub processing_since: Option<DateTime<Utc>>,
    pub processed_at: Option<DateTime<Utc>>,
    /// Items processing added.
    pub made: u32,
}

/// How long a note without a length is taken to last, in minutes.
pub const NOTE_MINUTES: u32 = 30;

/// The calendar entry a note was recorded in: the Notion entry its time
/// overlaps most, words its title shares with the note's breaking ties.
/// Notes start a little late and run over, so an entry counts when it
/// overlaps the recording at all. Google entries are left out: the summary
/// goes to a Notion page.
pub fn match_meeting<'a>(
    note: &MeetingNote,
    entries: &'a [MeetingItem],
) -> Option<&'a MeetingItem> {
    let start = note.started_at?;
    let end =
        start + chrono::TimeDelta::minutes(i64::from(note.minutes.unwrap_or(NOTE_MINUTES).max(1)));
    let words = |s: &str| -> std::collections::BTreeSet<String> {
        s.split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.chars().count() > 2)
            .map(str::to_lowercase)
            .collect()
    };
    let mine = words(&note.title);
    entries
        .iter()
        .filter(|e| !e.all_day && e.meeting_ref.starts_with("notion:"))
        .filter_map(|e| {
            let overlap = (e.end.min(end) - e.start.max(start)).num_minutes();
            let shared = words(&e.title).intersection(&mine).count() as i64;
            (overlap > 0).then_some((overlap + 10 * shared, e))
        })
        .max_by_key(|(score, e)| (*score, std::cmp::Reverse(e.start)))
        .map(|(_, e)| e)
}

/// `POST /v1/inbox/{id}/push`: where the note's summary goes. Neither
/// field: the entry the note matched.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct PushNoteRequest {
    /// Another Notion entry than the one matched (a meeting ref).
    pub meeting: Option<String>,
    /// A new entry in a Notion calendar, for a meeting Notion doesn't have:
    /// the summary becomes its body. Its `body` and `idempotency_key` are
    /// the hub's.
    pub create: Option<CreateMeetingRequest>,
}

/// The agent thread an item was handed off to.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ItemHandoff {
    /// What the user asked to change.
    pub comment: String,
    pub thread_id: Option<String>,
    /// Opens the thread in T3 on any device.
    pub link: Option<String>,
    /// The machine it runs on (a machine id from `handoff.machines`).
    pub machine: Option<String>,
    pub model: Option<String>,
    /// The token that handed it off.
    pub by: String,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InboxItem {
    pub id: Uuid,
    pub kind: ItemKind,
    pub title: String,
    /// What a suggestion would do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<Action>,
    /// A meeting note's content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<MeetingNote>,
    /// Where it came from: a capture, an email, a meeting note, an agent.
    pub source: Origin,
    /// Items with the same key come from the same source and are shown
    /// together: `email:<account>:<message>`, `note:<id>`,
    /// `capture:<id>`, `agent:<client>`, or a key the adder chose.
    pub source_key: String,
    /// The hub's guesses for a suggestion's fields, with how sure it was.
    #[serde(default)]
    pub guesses: Vec<FieldGuess>,
    pub state: ItemState,
    /// Out of the Inbox's count until then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snoozed_until: Option<DateTime<Utc>>,
    /// A meeting note's steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<NoteSteps>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<ItemHandoff>,
    /// Why the agent it was handed off to gave it back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returned: Option<String>,
    /// The account it is about, when the hub can tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<AccountId>,
    /// The token that added it.
    pub added_by: String,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    /// The write it made, once accepted or completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<AcceptResponse>,
    /// Why the user turned it down, when they said (ADR 0034).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<ItemFeedback>,
}

/// Why a proposed item was wrong, as the user picked it when dismissing
/// (ADR 0034). Email classification learns from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FeedbackReason {
    /// The source needed nothing from the user.
    NotForMe,
    /// It did, but it was handled already.
    AlreadyDone,
    /// Right to propose something, wrong details: the project, the date,
    /// the task, the kind of action.
    WrongDetails,
    /// Automated or bulk mail.
    Automated,
}

impl FeedbackReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotForMe => "not_for_me",
            Self::AlreadyDone => "already_done",
            Self::WrongDetails => "wrong_details",
            Self::Automated => "automated",
        }
    }

    /// The source did need the user: an item was right to be proposed.
    pub fn was_actionable(self) -> bool {
        matches!(self, Self::AlreadyDone | Self::WrongDetails)
    }
}

/// The longest feedback comment kept.
pub const FEEDBACK_COMMENT_MAX: usize = 300;

/// `POST /v1/inbox/{id}/feedback`: why the item is wrong. Both optional;
/// sending it again replaces it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct FeedbackRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<FeedbackReason>,
    /// In the user's words, at most 300 characters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// An item's feedback, as kept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ItemFeedback {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<FeedbackReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    pub at: DateTime<Utc>,
}

impl InboxItem {
    /// Snoozed at `now`.
    pub fn is_snoozed(&self, now: DateTime<Utc>) -> bool {
        self.snoozed_until.is_some_and(|t| t > now)
    }
}

/// `GET /v1/inbox`'s query.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct InboxListQuery {
    /// `ready` (the default), `processing`, `done`, `dismissed`, or several
    /// separated by commas.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// `suggestion` or `meeting_note`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<ItemKind>,
    /// Only items from this source (a `source_key`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_key: Option<String>,
    /// Leave out items snoozed now. Default false: snoozed items come with
    /// `snoozed_until` set.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hide_snoozed: bool,
    /// Default 100, at most 500.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// `GET /v1/inbox/skipped`'s query.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct SkippedQuery {
    /// Emails skipped in the last this many days (default 1, at most 30).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub days: Option<i64>,
    /// Default 100, at most 500.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// `POST /v1/inbox`: one item. A suggestion gives `action`; a meeting note
/// gives `note`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct AddInboxItemRequest {
    /// Default: the action's title, or the note's.
    pub title: Option<String>,
    /// Exactly one action. To propose three things, add three items with
    /// the same `source_key`.
    pub action: Option<Action>,
    pub note: Option<MeetingNote>,
    /// Default: the calling agent.
    pub source: Option<Origin>,
    /// Groups items from one source. Default: worked out from `source`.
    pub source_key: Option<String>,
    pub guesses: Vec<FieldGuess>,
    /// Sending the same key again returns the item already added.
    pub idempotency_key: Option<String>,
}

/// `POST /v1/inbox/{id}/accept`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct AcceptItemRequest {
    /// The action as the user edited it, of the same kind; absent: the
    /// item's own.
    pub action: Option<Action>,
}

/// `POST /v1/inbox/{id}/complete`: what the agent an item was handed off
/// to applies.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct CompleteItemRequest {
    /// The action with the changes the user asked for, of the same kind;
    /// absent: the item's own.
    pub action: Option<Action>,
}

/// The outcome of accepting or completing an item.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InboxDecision {
    pub item: InboxItem,
    /// Where its write stands.
    pub write: AcceptResponse,
    /// The outbox entry of the write.
    pub outbox_id: Option<i64>,
}

/// `POST /v1/inbox/{id}/snooze`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct SnoozeRequest {
    /// RFC 3339 with an offset; absent or past: back in the Inbox now.
    pub until: Option<DateTime<FixedOffset>>,
}

/// `POST /v1/inbox/{id}/handoff`: the T3 thread an item was handed to.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct InboxHandoffRequest {
    /// What the user asked to change.
    pub comment: String,
    pub thread_id: Option<String>,
    pub link: Option<String>,
    pub machine: Option<String>,
    pub model: Option<String>,
}

/// `POST /v1/inbox/{id}/return`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct ReturnItemRequest {
    /// Why the agent could not apply it; shown with the item.
    pub reason: String,
}

/// An email the classifier found nothing to do in.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SkippedEmail {
    pub id: i64,
    pub account: String,
    pub message_id: String,
    pub thread_id: Option<String>,
    pub from: Option<String>,
    pub subject: Option<String>,
    /// Why it was skipped: `newsletter`, `receipt`, `no ask`...
    pub reason: String,
    pub received_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    /// The item made from it, once promoted.
    pub promoted: Option<Uuid>,
}

/// `POST /v1/inbox/skipped`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct SkipEmailRequest {
    pub account: String,
    pub message_id: String,
    pub thread_id: Option<String>,
    pub from: Option<String>,
    pub subject: Option<String>,
    pub reason: String,
    pub received_at: Option<DateTime<Utc>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::UpdateTaskRequest;

    fn entry(r: &str, title: &str, start: &str, end: &str) -> MeetingItem {
        let start: DateTime<Utc> = start.parse().unwrap();
        MeetingItem {
            meeting_ref: r.into(),
            title: title.into(),
            start,
            end: end.parse().unwrap(),
            all_day: false,
            start_date: start.date_naive(),
            end_date: start.date_naive(),
            kind: None,
            project: None,
            attendees: vec![],
            location: None,
            account: "work".into(),
            calendar: "notion:work:cal".into(),
            calendar_name: None,
            writable: true,
            repeats: false,
            series: None,
            url: None,
            updated_at: start,
        }
    }

    #[test]
    fn a_note_matches_the_notion_entry_it_was_recorded_in() {
        let entries = [
            entry(
                "google:personal:me:x",
                "XR test",
                "2026-11-05T12:30:00Z",
                "2026-11-05T14:30:00Z",
            ),
            entry(
                "notion:work:cal:a",
                "Pre-test",
                "2026-11-05T12:30:00Z",
                "2026-11-05T13:30:00Z",
            ),
            entry(
                "notion:work:cal:b",
                "Lunch",
                "2026-11-05T11:00:00Z",
                "2026-11-05T12:35:00Z",
            ),
            entry(
                "notion:work:cal:c",
                "Weekly Tech meeting",
                "2026-11-09T10:00:00Z",
                "2026-11-09T11:00:00Z",
            ),
        ];
        let note = |title: &str, at: &str, minutes: Option<u32>| MeetingNote {
            title: title.into(),
            started_at: Some(at.parse().unwrap()),
            minutes,
            ..MeetingNote::default()
        };
        // Google entries never match; the longer overlap wins.
        let n = note("VR integration test", "2026-11-05T12:29:44Z", Some(60));
        assert_eq!(
            match_meeting(&n, &entries).unwrap().meeting_ref,
            "notion:work:cal:a"
        );
        // Shared words outweigh a few minutes of overlap.
        let n = note("Tech weekly", "2026-11-09T10:00:14Z", None);
        assert_eq!(
            match_meeting(&n, &entries).unwrap().meeting_ref,
            "notion:work:cal:c"
        );
        assert!(
            match_meeting(&note("Late call", "2026-11-09T20:00:00Z", None), &entries).is_none()
        );
        assert!(match_meeting(&MeetingNote::default(), &entries).is_none());
    }

    #[test]
    fn actions_are_tagged_by_name() {
        let a = Action::UpdateTask {
            task: "notion:personal:db:p".into(),
            change: UpdateTaskRequest {
                due: Some("2026-11-28".parse().unwrap()),
                ..UpdateTaskRequest::default()
            },
        };
        let v = serde_json::to_value(&a).unwrap();
        assert_eq!(v["action"], "update_task");
        assert_eq!(v["change"]["due"], "2026-11-28");
        let back: Action = serde_json::from_value(v).unwrap();
        assert_eq!(back.name(), "update_task");
        let e: Action = serde_json::from_value(serde_json::json!({
            "action": "create_event", "title": "Inspection", "calendar": "notion:personal:cal"
        }))
        .unwrap();
        assert_eq!(e.title(), Some("Inspection"));
    }
}
