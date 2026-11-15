//! Email classification (ADR 0033), shared by the hub (personal Gmail) and
//! the Atrium app on the Mac (work mail from Apple Mail):
//!
//! 1. [`rules`]: header and mailbox signals that mark bulk mail; no model.
//! 2. [`head`]: a logistic-regression head over the email's embedding
//!    (`qwen3-embedding:0.6b`), refit from decisions ([`labels`]).
//! 3. Triage (`email_triage/v2`) with a small model, only when the head
//!    isn't sure.
//! 4. Extraction (`email_extract/v2`) with the 27b, only for actionable
//!    mail: one [`Item`] per thing asked.
//!
//! The user's feedback on dismissed items reaches the scorer as labels
//! and the models as [`lessons`] (ADR 0034).
//!
//! [`pipeline::Classifier`] runs them; [`inbox`] turns a [`Decision`] into
//! inbox items or a Skipped-log entry. Every model call is local only.

pub mod head;
pub mod inbox;
pub mod labels;
pub mod lessons;
pub mod pipeline;
pub mod rules;

use std::collections::BTreeMap;

use atrium_core::model::{Priority, TaskStatus};
use chrono::{DateTime, FixedOffset, NaiveDate, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

pub use lessons::Lesson;
pub use pipeline::{Classifier, Models};

/// What an email is: four labels that need the recipient, seven that don't.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Leaf {
    Ask,
    Reply,
    Meeting,
    TaskChange,
    Newsletter,
    Promotion,
    Receipt,
    Notification,
    Fyi,
    CalendarEcho,
    Spam,
}

impl Leaf {
    pub const ALL: [Leaf; 11] = [
        Leaf::Ask,
        Leaf::Reply,
        Leaf::Meeting,
        Leaf::TaskChange,
        Leaf::Newsletter,
        Leaf::Promotion,
        Leaf::Receipt,
        Leaf::Notification,
        Leaf::Fyi,
        Leaf::CalendarEcho,
        Leaf::Spam,
    ];

    pub fn actionable(self) -> bool {
        matches!(
            self,
            Leaf::Ask | Leaf::Reply | Leaf::Meeting | Leaf::TaskChange
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Leaf::Ask => "ask",
            Leaf::Reply => "reply",
            Leaf::Meeting => "meeting",
            Leaf::TaskChange => "task_change",
            Leaf::Newsletter => "newsletter",
            Leaf::Promotion => "promotion",
            Leaf::Receipt => "receipt",
            Leaf::Notification => "notification",
            Leaf::Fyi => "fyi",
            Leaf::CalendarEcho => "calendar_echo",
            Leaf::Spam => "spam",
        }
    }

    pub fn parse(s: &str) -> Option<Leaf> {
        Leaf::ALL.into_iter().find(|l| l.as_str() == s)
    }

    pub fn index(self) -> usize {
        Leaf::ALL
            .iter()
            .position(|l| *l == self)
            .expect("every leaf")
    }
}

impl std::fmt::Display for Leaf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A name and an address.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Address {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub email: String,
}

impl Address {
    /// `Ada Lovelace <ada@example.org>`, or the address alone.
    pub fn display(&self) -> String {
        match &self.name {
            Some(n) if !n.trim().is_empty() => format!("{n} <{}>", self.email),
            _ => self.email.clone(),
        }
    }

    /// The name, else the part of the address before `@`.
    pub fn short(&self) -> String {
        match &self.name {
            Some(n) if !n.trim().is_empty() => n.trim().to_owned(),
            _ => self.email.split('@').next().unwrap_or_default().to_owned(),
        }
    }
}

/// How Apple Mail categorised a message on the Mac (work mail).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AppleCategory {
    /// 0 Primary, 1 Transactions, 2 Updates, 3 Promotions.
    pub category: Option<i64>,
    #[serde(default)]
    pub urgent: bool,
    #[serde(default)]
    pub high_impact: bool,
}

/// One email to classify.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct Email {
    /// The mail account: a Gmail account id (`personal`), `work`.
    pub mailbox: String,
    /// The message's id in its mailbox (Gmail's id, or the `Message-ID`).
    pub message_id: String,
    pub thread_id: Option<String>,
    pub from: Option<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub subject: String,
    /// The plain-text body.
    pub body: String,
    pub received_at: Option<DateTime<Utc>>,
    /// Headers, names lowercased: `list-unsubscribe`, `precedence`, ...
    pub headers: BTreeMap<String, String>,
    /// Gmail's labels: `INBOX`, `CATEGORY_PROMOTIONS`, `SPAM`, ...
    pub labels: Vec<String>,
    /// Apple Mail's category, for work mail.
    pub apple: Option<AppleCategory>,
    /// A link that opens the message, if there is one.
    pub link: Option<String>,
}

impl Email {
    /// The `email:<mailbox>:<message id>` key: the inbox items' source
    /// key and the label store's key.
    pub fn key(&self) -> String {
        format!("email:{}:{}", self.mailbox, self.message_id)
    }

    /// What the scorer embeds: who, what, and the start of the body.
    pub fn embedding_text(&self) -> String {
        let from = self.from.as_ref().map(Address::display).unwrap_or_default();
        let body: String = self.body.chars().take(800).collect();
        format!("From: {from}\nSubject: {}\n\n{body}", self.subject)
    }
}

/// Who decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum DecidedBy {
    Rule,
    Scorer,
    Triage,
    Extractor,
}

impl DecidedBy {
    pub fn as_str(self) -> &'static str {
        match self {
            DecidedBy::Rule => "rule",
            DecidedBy::Scorer => "scorer",
            DecidedBy::Triage => "triage",
            DecidedBy::Extractor => "extractor",
        }
    }
}

/// What an item does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    Task,
    Reply,
    Meeting,
    TaskChange,
}

impl ItemKind {
    pub fn leaf(self) -> Leaf {
        match self {
            ItemKind::Task => Leaf::Ask,
            ItemKind::Reply => Leaf::Reply,
            ItemKind::Meeting => Leaf::Meeting,
            ItemKind::TaskChange => Leaf::TaskChange,
        }
    }
}

/// One thing an email asks of the recipient.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Item {
    pub kind: ItemKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<Priority>,
    /// The deadline, resolved from `due_phrase`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_phrase: Option<String>,
    /// For a task change: the task's key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TaskStatus>,
    /// For a meeting: the proposed start, in the recipient's time zone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<DateTime<FixedOffset>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minutes: Option<u32>,
    /// The sentence that asks for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    pub reason: String,
}

/// What became of one email.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Decision {
    /// True when it has items.
    pub actionable: bool,
    pub leaf: Leaf,
    /// One line: why it was skipped, or what it asks.
    pub reason: String,
    pub by: DecidedBy,
    #[serde(default)]
    pub items: Vec<Item>,
    /// The scorer's chance that it needs the recipient, when it scored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p_actionable: Option<f32>,
    /// Which models answered.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    /// The email's embedding, kept for learning; never sent anywhere.
    #[serde(skip)]
    pub embedding: Option<Vec<f32>>,
}

impl Decision {
    pub fn skip(leaf: Leaf, reason: impl Into<String>, by: DecidedBy) -> Self {
        Self {
            actionable: false,
            leaf,
            reason: reason.into(),
            by,
            items: Vec::new(),
            p_actionable: None,
            models: Vec::new(),
            embedding: None,
        }
    }
}

/// A project the extractor may choose.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct ProjectHint {
    pub id: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub keywords: Vec<String>,
    /// Names of the people in it.
    pub people: Vec<String>,
}

/// A person the extractor may assign.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct PersonHint {
    pub id: String,
    pub name: String,
    pub emails: Vec<String>,
}

/// An open task an email might change.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct TaskHint {
    /// Its key (`VOP-42`) or ref.
    pub key: String,
    pub title: String,
    pub project: Option<String>,
    pub due: Option<NaiveDate>,
    pub status: Option<String>,
}

/// What the extractor knows about the recipient's world.
#[derive(Debug, Clone, Default)]
pub struct Context {
    /// The recipient's person id and name.
    pub me: Option<PersonHint>,
    /// The recipient's own addresses (to tell To from Cc).
    pub addresses: Vec<String>,
    pub projects: Vec<ProjectHint>,
    pub people: Vec<PersonHint>,
    /// Open tasks that may be about the email; the most relevant first.
    pub tasks: Vec<TaskHint>,
    pub timezone: Option<Tz>,
    /// "Now", for resolving "by Friday"; default the email's time.
    pub now: Option<DateTime<Utc>>,
    /// What the user said about earlier emails' items (ADR 0034).
    pub lessons: Vec<Lesson>,
}

impl Context {
    pub fn tz(&self) -> Tz {
        self.timezone.unwrap_or(chrono_tz::UTC)
    }

    /// Up to `n` of `tasks` that share the most words with the email.
    pub fn pick_tasks(tasks: &[TaskHint], email: &Email, n: usize) -> Vec<TaskHint> {
        let words = |s: &str| -> Vec<String> {
            s.split(|c: char| !c.is_alphanumeric())
                .filter(|w| w.chars().count() > 3)
                .map(str::to_lowercase)
                .collect()
        };
        let mail: std::collections::BTreeSet<String> = words(&format!(
            "{} {}",
            email.subject,
            email.body.chars().take(2000).collect::<String>()
        ))
        .into_iter()
        .collect();
        let mut scored: Vec<(usize, &TaskHint)> = tasks
            .iter()
            .map(|t| {
                (
                    words(&t.title).iter().filter(|w| mail.contains(*w)).count(),
                    t,
                )
            })
            .filter(|(s, _)| *s > 0)
            .collect();
        scored.sort_by_key(|s| std::cmp::Reverse(s.0));
        scored.into_iter().take(n).map(|(_, t)| t.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_round_trip() {
        for l in Leaf::ALL {
            assert_eq!(Leaf::parse(l.as_str()), Some(l));
            assert_eq!(Leaf::ALL[l.index()], l);
        }
        assert_eq!(Leaf::ALL.iter().filter(|l| l.actionable()).count(), 4);
        assert_eq!(
            serde_json::to_value(Leaf::TaskChange).unwrap(),
            "task_change"
        );
    }

    #[test]
    fn picks_tasks_sharing_words() {
        let t = |k: &str, title: &str| TaskHint {
            key: k.into(),
            title: title.into(),
            ..Default::default()
        };
        let tasks = [
            t("A-1", "Budget review for Q3"),
            t("A-2", "Water the plants"),
            t("A-3", "Send the budget spreadsheet"),
        ];
        let email = Email {
            subject: "Budget spreadsheet".into(),
            body: "Could you send the budget spreadsheet?".into(),
            ..Default::default()
        };
        let picked = Context::pick_tasks(&tasks, &email, 5);
        assert_eq!(
            picked.iter().map(|t| t.key.as_str()).collect::<Vec<_>>(),
            ["A-3", "A-1"]
        );
    }
}
