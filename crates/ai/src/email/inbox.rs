//! A [`Decision`] as the Inbox takes it (ADR 0030): one `inbox.add`
//! request per item, with the email as the source, or one entry in the
//! Skipped log.

use atrium_core::api::{CreateMeetingRequest, UpdateTaskRequest};
use atrium_core::inbox::{AddInboxItemRequest, SkipEmailRequest};
use atrium_core::model::{TaskDraft, TaskStatus};
use atrium_core::suggestion::{Action, FieldGuess, Origin};
use serde_json::json;

use super::{Decision, Email, Item, ItemKind};

/// Where items of a mailbox go, and what may leave the machine.
#[derive(Debug, Clone, Default)]
pub struct Target {
    /// A writable calendar ref for meetings; without one a meeting becomes
    /// a task "Schedule …".
    pub calendar: Option<String>,
    /// Whether the email's words (the quote) may go with the item. False
    /// for work mail: its body stays on the Mac.
    pub share_text: bool,
}

fn source(e: &Email, item: Option<&Item>, t: &Target) -> Origin {
    Origin::Email {
        message_id: e.message_id.clone(),
        account: Some(e.mailbox.clone()),
        thread_id: e.thread_id.clone(),
        from: e.from.as_ref().map(super::Address::display),
        subject: (!e.subject.trim().is_empty()).then(|| e.subject.clone()),
        excerpt: if t.share_text {
            item.and_then(|i| i.quote.clone())
        } else {
            item.map(|i| i.reason.clone()).filter(|r| !r.is_empty())
        },
        link: e.link.clone(),
    }
}

fn task(item: &Item, title: String, e: &Email, t: &Target) -> TaskDraft {
    let from = e
        .from
        .as_ref()
        .map(super::Address::display)
        .unwrap_or_default();
    let mut notes = vec![format!(
        "From the email \"{}\" from {from}.",
        e.subject.trim()
    )];
    if !item.reason.is_empty() {
        notes.push(item.reason.clone());
    }
    if t.share_text
        && let Some(q) = &item.quote
    {
        notes.push(format!("> {q}"));
    }
    TaskDraft {
        title,
        // Something an email asks for has not been started.
        status: Some(TaskStatus::Todo),
        project: item.project.clone(),
        assignees: item.assignee.iter().cloned().collect(),
        priority: item.priority,
        due: item.due,
        body: Some(notes.join("\n\n")),
        source_link: e.link.clone(),
        ..TaskDraft::default()
    }
}

fn action(item: &Item, e: &Email, t: &Target) -> Action {
    match item.kind {
        ItemKind::Task | ItemKind::Reply => {
            Action::CreateTask(task(item, item.title.clone(), e, t))
        }
        ItemKind::TaskChange => match &item.task {
            Some(key) => Action::UpdateTask {
                task: key.clone(),
                change: UpdateTaskRequest {
                    status: item.status.clone(),
                    due: item.due,
                    ..UpdateTaskRequest::default()
                },
            },
            None => Action::CreateTask(task(item, item.title.clone(), e, t)),
        },
        ItemKind::Meeting => match (&t.calendar, item.start) {
            (Some(calendar), Some(start)) => Action::CreateEvent(CreateMeetingRequest {
                title: item.title.clone(),
                calendar: calendar.clone(),
                start: Some(start),
                end: Some(start + chrono::Duration::minutes(i64::from(item.minutes.unwrap_or(60)))),
                project: item.project.clone(),
                body: Some(format!(
                    "From the email \"{}\"{}.",
                    e.subject.trim(),
                    e.from
                        .as_ref()
                        .map(|f| format!(" from {}", f.display()))
                        .unwrap_or_default()
                )),
                ..CreateMeetingRequest::default()
            }),
            _ => Action::CreateTask(task(item, format!("Schedule: {}", item.title), e, t)),
        },
    }
}

/// One `inbox.add` request per item. Idempotency keys are the email's key
/// and the item's place, so adding them again changes nothing.
pub fn requests(e: &Email, d: &Decision, t: &Target) -> Vec<AddInboxItemRequest> {
    d.items
        .iter()
        .enumerate()
        .map(|(n, item)| {
            let action = action(item, e, t);
            let mut guesses = vec![FieldGuess {
                field: "title".into(),
                value: json!(action.title().unwrap_or(&item.title)),
                confidence: 0.8,
                reason: (!item.reason.is_empty()).then(|| item.reason.clone()),
                alternatives: Vec::new(),
            }];
            if let Some(phrase) = &item.due_phrase {
                guesses.push(FieldGuess {
                    field: "due".into(),
                    value: json!(item.due),
                    confidence: if item.due.is_some() { 0.8 } else { 0.3 },
                    reason: Some(format!("\"{phrase}\"")),
                    alternatives: Vec::new(),
                });
            }
            AddInboxItemRequest {
                title: None,
                action: Some(action),
                note: None,
                source: Some(source(e, Some(item), t)),
                source_key: Some(e.key()),
                guesses,
                idempotency_key: Some(format!("{}:{n}", e.key())),
            }
        })
        .collect()
}

/// The Skipped log's entry for a skipped email: sender, subject, date and
/// why, never the body.
pub fn skip_request(e: &Email, d: &Decision) -> SkipEmailRequest {
    let reason = if d.reason.is_empty() {
        d.leaf.as_str().to_owned()
    } else {
        format!("{}: {}", d.leaf, d.reason)
    };
    SkipEmailRequest {
        account: e.mailbox.clone(),
        message_id: e.message_id.clone(),
        thread_id: e.thread_id.clone(),
        from: e
            .from
            .as_ref()
            .map(|f| f.display().chars().take(300).collect()),
        subject: (!e.subject.trim().is_empty()).then(|| e.subject.chars().take(500).collect()),
        reason: reason.chars().take(200).collect(),
        received_at: e.received_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::email::{Address, DecidedBy, Leaf};

    fn email() -> Email {
        Email {
            mailbox: "work".into(),
            message_id: "m1@example.org".into(),
            from: Some(Address {
                name: Some("Ada".into()),
                email: "ada@example.org".into(),
            }),
            subject: "Launch".into(),
            body: "secret body".into(),
            ..Default::default()
        }
    }

    fn item(kind: ItemKind) -> Item {
        Item {
            kind,
            title: "Send the plan".into(),
            project: Some("launch".into()),
            assignee: Some("anton".into()),
            priority: None,
            due: Some("2026-11-19".parse().unwrap()),
            due_phrase: Some("by Thursday".into()),
            task: None,
            status: None,
            start: None,
            minutes: None,
            quote: Some("Can you send the plan by Thursday?".into()),
            reason: "Ada needs it".into(),
        }
    }

    fn decision(items: Vec<Item>) -> Decision {
        Decision {
            actionable: true,
            leaf: Leaf::Ask,
            reason: "r".into(),
            by: DecidedBy::Extractor,
            items,
            p_actionable: None,
            models: vec![],
            embedding: None,
        }
    }

    #[test]
    fn two_asks_make_two_items_from_one_source() {
        let mut meeting = item(ItemKind::Meeting);
        meeting.title = "Sync with Ada".into();
        let d = decision(vec![item(ItemKind::Task), meeting]);
        let reqs = requests(&email(), &d, &Target::default());
        assert_eq!(reqs.len(), 2);
        assert!(
            reqs.iter()
                .all(|r| r.source_key.as_deref() == Some("email:work:m1@example.org"))
        );
        assert_eq!(
            reqs[1].idempotency_key.as_deref(),
            Some("email:work:m1@example.org:1")
        );
        match &reqs[0].action {
            Some(Action::CreateTask(t)) => {
                assert_eq!(t.project.as_deref(), Some("launch"));
                assert_eq!(t.assignees, ["anton"]);
                assert!(
                    !t.body.as_deref().unwrap().contains("Can you send"),
                    "no quote for work mail"
                );
            }
            other => panic!("{other:?}"),
        }
        // No calendar or no time: a task to schedule it.
        match &reqs[1].action {
            Some(Action::CreateTask(t)) => assert_eq!(t.title, "Schedule: Sync with Ada"),
            other => panic!("{other:?}"),
        }
        match &reqs[0].source {
            Some(Origin::Email { excerpt, .. }) => {
                assert_eq!(excerpt.as_deref(), Some("Ada needs it"))
            }
            other => panic!("{other:?}"),
        }
        let json = serde_json::to_string(&reqs).unwrap();
        assert!(!json.contains("secret body") && !json.contains("Can you send"));
    }

    #[test]
    fn personal_mail_carries_the_quote_and_meetings_go_to_the_calendar() {
        let mut meeting = item(ItemKind::Meeting);
        meeting.start = Some("2026-11-18T14:00:00+01:00".parse().unwrap());
        meeting.minutes = Some(30);
        let t = Target {
            calendar: Some("google:personal:me@example.com".into()),
            share_text: true,
        };
        let reqs = requests(&email(), &decision(vec![item(ItemKind::Task), meeting]), &t);
        match &reqs[0].action {
            Some(Action::CreateTask(d)) => {
                assert!(d.body.as_deref().unwrap().contains("> Can you send"))
            }
            other => panic!("{other:?}"),
        }
        match &reqs[1].action {
            Some(Action::CreateEvent(m)) => {
                assert_eq!(m.calendar, "google:personal:me@example.com");
                assert_eq!(m.end.unwrap().to_rfc3339(), "2026-11-18T14:30:00+01:00");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn task_changes_and_skips() {
        let mut change = item(ItemKind::TaskChange);
        change.task = Some("LAU-7".into());
        change.status = Some(atrium_core::model::TaskStatus::Done);
        let reqs = requests(&email(), &decision(vec![change]), &Target::default());
        match &reqs[0].action {
            Some(Action::UpdateTask { task, change }) => {
                assert_eq!(task, "LAU-7");
                assert_eq!(change.status, Some(atrium_core::model::TaskStatus::Done));
            }
            other => panic!("{other:?}"),
        }
        let s = skip_request(
            &email(),
            &Decision::skip(Leaf::Newsletter, "weekly digest", DecidedBy::Rule),
        );
        assert_eq!(s.reason, "newsletter: weekly digest");
        assert_eq!(s.from.as_deref(), Some("Ada <ada@example.org>"));
    }
}
