//! What the user said when dismissing an email's items (ADR 0034), kept
//! as lessons the models read on similar mail: from the same sender, or
//! close to it by embedding. The scorer learns the reason as a label
//! ([`super::labels::apply_outcomes`]); the comment only reaches the
//! models this way.

use atrium_core::inbox::{FeedbackReason, InboxItem, ItemState};
use atrium_core::suggestion::Origin;
use serde::{Deserialize, Serialize};

use super::Email;

/// Lessons read for one email, at most.
pub const MAX_LESSONS: usize = 4;
/// Cosine similarity from which an earlier email counts as similar. With
/// `qwen3-embedding:0.6b`, unrelated mail sits at 0.15–0.4; 0.3% of pairs
/// from different senders reach 0.6, and most from the same sender do
/// (50 Gmail messages, 2026-11-15).
pub const SIMILAR: f32 = 0.6;
/// Lessons kept per mailbox, newest first.
pub const MAX_KEPT: usize = 200;

/// One earlier email the user gave feedback on.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Lesson {
    /// The email's key (`email:<mailbox>:<message id>`).
    pub key: String,
    /// The sender as shown, `Name <address>`.
    pub from: Option<String>,
    pub subject: Option<String>,
    /// The titles of the items proposed.
    pub proposed: Vec<String>,
    pub reason: Option<FeedbackReason>,
    pub comment: Option<String>,
    #[serde(skip)]
    pub embedding: Option<Vec<f32>>,
}

/// The address in `Name <address>`, or the whole string, lowercased.
fn address(from: &str) -> String {
    let a = match (from.rfind('<'), from.rfind('>')) {
        (Some(i), Some(j)) if i < j => &from[i + 1..j],
        _ => from,
    };
    a.trim().to_lowercase()
}

fn cosine(a: &[f32], b: &[f32]) -> Option<f32> {
    if a.len() != b.len() || a.is_empty() {
        return None;
    }
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    (na > 0.0 && nb > 0.0).then(|| dot / (na * nb))
}

impl Lesson {
    /// The mailbox's lessons from its dismissed items with feedback, one
    /// per email, newest first; `items` newest first, as the Inbox lists
    /// them. Embeddings are left to the caller.
    pub fn from_items(items: &[InboxItem], mailbox: &str) -> Vec<Lesson> {
        let prefix = format!("email:{mailbox}:");
        let mut out: Vec<Lesson> = Vec::new();
        for i in items.iter().filter(|i| {
            i.state == ItemState::Dismissed
                && i.feedback.is_some()
                && i.source_key.starts_with(&prefix)
        }) {
            let f = i.feedback.as_ref().expect("filtered");
            let title = i
                .action
                .as_ref()
                .and_then(|a| a.title())
                .unwrap_or(&i.title)
                .to_owned();
            if let Some(l) = out.iter_mut().find(|l| l.key == i.source_key) {
                l.proposed.push(title);
                l.reason = l.reason.or(f.reason);
                l.comment = l.comment.take().or_else(|| f.comment.clone());
                continue;
            }
            if out.len() == MAX_KEPT {
                break;
            }
            let (from, subject) = match &i.source {
                Origin::Email { from, subject, .. } => (from.clone(), subject.clone()),
                _ => (None, None),
            };
            out.push(Lesson {
                key: i.source_key.clone(),
                from,
                subject,
                proposed: vec![title],
                reason: f.reason,
                comment: f.comment.clone(),
                embedding: None,
            });
        }
        out
    }

    /// Up to [`MAX_LESSONS`] of `lessons` for `e`: from the same sender
    /// first, then the most similar by embedding. Never the email itself.
    pub fn pick<'a>(
        lessons: &'a [Lesson],
        e: &Email,
        embedding: Option<&[f32]>,
    ) -> Vec<&'a Lesson> {
        let key = e.key();
        let sender = e.from.as_ref().map(|f| f.email.to_lowercase());
        let mut scored: Vec<(f32, &Lesson)> = lessons
            .iter()
            .filter(|l| l.key != key)
            .filter_map(|l| {
                let same = sender.is_some() && l.from.as_deref().map(address) == sender;
                let sim = embedding
                    .zip(l.embedding.as_deref())
                    .and_then(|(a, b)| cosine(a, b))
                    .unwrap_or(0.0);
                if same {
                    Some((1.0 + sim, l))
                } else {
                    (sim >= SIMILAR).then_some((sim, l))
                }
            })
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        scored
            .into_iter()
            .take(MAX_LESSONS)
            .map(|(_, l)| l)
            .collect()
    }

    /// One line for a prompt.
    pub fn line(&self) -> String {
        let mut s = format!(
            "- From {}, \"{}\": proposed {}. The user dismissed it",
            self.from.as_deref().unwrap_or("an unknown sender"),
            self.subject.as_deref().unwrap_or(""),
            self.proposed
                .iter()
                .map(|t| format!("\"{t}\""))
                .collect::<Vec<_>>()
                .join(", ")
        );
        if let Some(r) = self.reason {
            s.push_str(match r {
                FeedbackReason::NotForMe => " because it needed nothing from them",
                FeedbackReason::AlreadyDone => " because it was handled already",
                FeedbackReason::WrongDetails => {
                    " because the details were wrong (it did need an item)"
                }
                FeedbackReason::Automated => " as automated mail",
            });
        }
        match &self.comment {
            Some(c) => s.push_str(&format!(", saying: \"{c}\"")),
            None => s.push('.'),
        }
        s
    }
}

/// The prompt section for the lessons picked, or nothing.
pub fn section(picked: &[&Lesson]) -> String {
    if picked.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = picked.iter().map(|l| l.line()).collect();
    format!(
        "\n\nWhat the user said about similar emails before (it outranks the general guidance):\n{}",
        lines.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::email::Address;
    use atrium_core::inbox::{ItemFeedback, ItemKind};
    use atrium_core::model::TaskDraft;
    use atrium_core::suggestion::Action;
    use chrono::Utc;

    fn item(key: &str, title: &str, state: ItemState, f: Option<ItemFeedback>) -> InboxItem {
        InboxItem {
            id: Default::default(),
            kind: ItemKind::Suggestion,
            title: title.into(),
            action: Some(Action::CreateTask(TaskDraft {
                title: title.into(),
                ..TaskDraft::default()
            })),
            note: None,
            source: Origin::Email {
                message_id: key.rsplit(':').next().unwrap().into(),
                account: Some("personal".into()),
                thread_id: None,
                from: Some("Ada <Ada@Example.org>".into()),
                subject: Some("Launch".into()),
                excerpt: None,
                link: None,
            },
            source_key: key.into(),
            guesses: vec![],
            state,
            snoozed_until: None,
            steps: None,
            handoff: None,
            returned: None,
            account: None,
            added_by: "email".into(),
            created_at: Utc::now(),
            decided_at: None,
            decided_by: None,
            result: None,
            feedback: f,
        }
    }

    fn fb(reason: Option<FeedbackReason>, comment: Option<&str>) -> Option<ItemFeedback> {
        Some(ItemFeedback {
            reason,
            comment: comment.map(Into::into),
            at: Utc::now(),
        })
    }

    #[test]
    fn one_lesson_per_email_from_dismissed_items_with_feedback() {
        let items = [
            item(
                "email:personal:a",
                "Reply to Ada",
                ItemState::Dismissed,
                fb(None, Some("Ada's updates are FYI")),
            ),
            item(
                "email:personal:a",
                "Book a call",
                ItemState::Dismissed,
                fb(Some(FeedbackReason::NotForMe), None),
            ),
            item("email:personal:b", "Pay", ItemState::Dismissed, None),
            item(
                "email:personal:c",
                "Sign",
                ItemState::Done,
                fb(Some(FeedbackReason::NotForMe), None),
            ),
            item(
                "email:work:d",
                "Other mailbox",
                ItemState::Dismissed,
                fb(None, Some("x")),
            ),
        ];
        let l = Lesson::from_items(&items, "personal");
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].proposed, ["Reply to Ada", "Book a call"]);
        assert_eq!(l[0].reason, Some(FeedbackReason::NotForMe));
        assert_eq!(l[0].comment.as_deref(), Some("Ada's updates are FYI"));
        assert_eq!(
            l[0].line(),
            "- From Ada <Ada@Example.org>, \"Launch\": proposed \"Reply to Ada\", \"Book a call\". \
             The user dismissed it because it needed nothing from them, saying: \"Ada's updates are FYI\""
        );
    }

    #[test]
    fn picks_the_same_sender_then_similar_mail_never_itself() {
        let lesson = |key: &str, from: &str, x: Vec<f32>| Lesson {
            key: key.into(),
            from: Some(from.into()),
            proposed: vec!["t".into()],
            reason: Some(FeedbackReason::NotForMe),
            embedding: Some(x),
            ..Default::default()
        };
        let lessons = [
            lesson(
                "email:personal:far",
                "Bob <bob@example.org>",
                vec![0.0, 1.0],
            ),
            lesson(
                "email:personal:near",
                "Bob <bob@example.org>",
                vec![1.0, 0.1],
            ),
            lesson("email:personal:ada", "ada@example.org", vec![0.0, 1.0]),
            lesson("email:personal:m1", "ada@example.org", vec![1.0, 0.0]),
        ];
        let e = Email {
            mailbox: "personal".into(),
            message_id: "m1".into(),
            from: Some(Address {
                name: None,
                email: "Ada@example.org".into(),
            }),
            ..Default::default()
        };
        let keys = |p: Vec<&Lesson>| p.iter().map(|l| l.key.clone()).collect::<Vec<_>>();
        assert_eq!(
            keys(Lesson::pick(&lessons, &e, Some(&[1.0, 0.0]))),
            ["email:personal:ada", "email:personal:near"]
        );
        assert!(section(&[]).is_empty());
    }
}
