//! Classifying personal Gmail on the hub (ADR 0033). Each new message has
//! an `email.classify` job in [`crate::local_jobs`]; this is its handler.
//! It runs [`atrium_ai::email`]'s pipeline against the Mac's Ollama (the
//! job waits while the Mac is away), adds one inbox item per thing the
//! email asks, or logs it as skipped, and keeps what the scorer learns
//! from: the email's embedding and label here, corrections from what the
//! user did with the items and the Skipped log.
//!
//! The same pipeline answers `email.classify` (`POST /v1/email/classify`)
//! for any caller, storing nothing.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use atrium_ai::email::head::Head;
use atrium_ai::email::inbox::{Target, requests, skip_request};
use atrium_ai::email::{
    Address, Classifier, Context, Decision, Email, Lesson, Models, PersonHint, ProjectHint,
    TaskHint, labels,
};
use atrium_core::api::task_ref;
use atrium_core::config::Config;
use atrium_core::{Error, Result};
use atrium_store::{Db, Migration};
use chrono::Utc;
use rusqlite::params;
use serde_json::{Value, json};

use crate::api::Api;
use crate::db;
use crate::local_jobs::{Handler, Job};
use crate::messages::{GMAIL, Stored};
use crate::tasks::TaskFilter;
use crate::tokens::{Principal, Scope};

pub const MIGRATIONS: &[Migration] = &[Migration {
    name: "email/0001_labels",
    sql: labels::SCHEMA,
}];

/// The name items and skips are recorded under.
const ACTOR: &str = "email";
/// Open tasks offered to the extractor, before it picks the closest.
const OPEN_TASKS: usize = 500;

/// The classifier and each Gmail account's settings.
pub struct MailClassifier {
    classifier: Classifier,
    db: Db,
    /// Gmail account → the calendar for proposed meetings.
    calendars: HashMap<String, Option<String>>,
}

impl MailClassifier {
    /// None without an `ai` section: there is no Ollama to ask.
    pub fn open(config: &Config, db: Db) -> Option<Self> {
        let ai = config.ai.as_ref()?;
        let url = ai
            .ollama_url
            .as_deref()
            .unwrap_or(atrium_ai::providers::DEFAULT_OLLAMA_URL);
        Some(Self {
            classifier: Classifier::new(Models::new(
                url,
                ai.email_triage_model.as_deref(),
                ai.email_extract_model.as_deref(),
                ai.email_embedding_model.as_deref(),
            )),
            db,
            calendars: config
                .gmail
                .iter()
                .map(|g| (g.id.clone(), g.calendar.clone()))
                .collect(),
        })
    }

    /// A classifier on `ollama_url` with the default models (tests).
    #[cfg(test)]
    pub fn with_ollama(ollama_url: &str, db: Db) -> Self {
        Self {
            classifier: Classifier::new(Models::new(ollama_url, None, None, None)),
            db,
            calendars: HashMap::new(),
        }
    }

    /// The recipient's world: projects, people, the user, open tasks. All
    /// of it for the hub's own jobs; for a `reader` (a caller of
    /// `email.classify`) only what its token may read, since the model can
    /// be asked to repeat its prompt in the answer.
    pub fn context(api: &Api, reader: Option<&Principal>) -> anyhow::Result<Context> {
        let reg = api.registry();
        let me = api.me.as_deref().and_then(|m| reg.resolve_me(m));
        let mut people: Vec<PersonHint> = reg
            .people
            .iter()
            .map(|p| PersonHint {
                id: p.id.clone(),
                name: p.name.clone(),
                emails: p.emails.clone(),
            })
            .collect();
        let me = me.and_then(|m| people.iter().find(|p| p.id == m).cloned());
        let accounts =
            reader.map(|p| p.readable_accounts(api.hub.accounts().iter().map(|a| a.id.as_str())));
        let can_read = |a: &str| accounts.as_ref().is_none_or(|x| x.iter().any(|x| x == a));
        if accounts.as_ref().is_some_and(Vec::is_empty) {
            people.clear();
        }
        let archived = api.archive.ids()?;
        let names: HashMap<&str, &str> = reg
            .people
            .iter()
            .map(|p| (p.id.as_str(), p.name.as_str()))
            .collect();
        let projects = reg
            .projects
            .iter()
            .filter(|p| !archived.contains(&p.id))
            .filter(|p| match &p.page {
                Some(page) => can_read(&page.container.account),
                None => p.task_containers.iter().any(|c| can_read(&c.account)),
            })
            .map(|p| ProjectHint {
                id: p.id.clone(),
                name: p.name.clone(),
                aliases: p.aliases.clone(),
                keywords: p.keywords.clone(),
                people: p
                    .people
                    .iter()
                    .filter_map(|id| names.get(id.as_str()).map(|n| (*n).to_owned()))
                    .collect(),
            })
            .collect();
        // An empty filter means every account: a reader without any gets none.
        let mut open = if accounts.as_ref().is_some_and(Vec::is_empty) {
            Vec::new()
        } else {
            api.tasks.query(&TaskFilter {
                accounts: accounts.clone().unwrap_or_default(),
                exclude_projects: archived.into_iter().collect(),
                ..TaskFilter::default()
            })?
        };
        open.truncate(OPEN_TASKS);
        let keys = api.tasks.keys_of(open.iter().map(|t| &t.source))?;
        let tasks = open
            .iter()
            .map(|t| TaskHint {
                key: keys
                    .get(&t.source)
                    .cloned()
                    .unwrap_or_else(|| task_ref(&t.source)),
                title: t.title.clone(),
                project: t.project.clone(),
                due: t.due,
                status: t.status_option.clone(),
            })
            .collect();
        Ok(Context {
            addresses: me.as_ref().map(|m| m.emails.clone()).unwrap_or_default(),
            me,
            projects,
            people,
            tasks,
            timezone: Some(api.timezone),
            now: Some(Utc::now()),
            lessons: Vec::new(),
        })
    }

    /// What the user said when dismissing the mailbox's items (ADR 0034),
    /// with the embeddings their emails were decided with.
    fn lessons(&self, api: &Api, mailbox: &str) -> anyhow::Result<Vec<Lesson>> {
        let filter = crate::inbox::Filter {
            states: vec![atrium_core::inbox::ItemState::Dismissed],
            kind: None,
            source_key: None,
            hide_snoozed: false,
            now: Utc::now(),
        };
        let prefix = format!("email:{mailbox}:");
        let items = api
            .inbox
            .list(&filter, 4 * atrium_ai::email::lessons::MAX_KEPT, |i| {
                i.feedback.is_some() && i.source_key.starts_with(&prefix)
            })?;
        let mut lessons = Lesson::from_items(&items, mailbox);
        let conn = self.db.conn()?;
        for l in &mut lessons {
            l.embedding = labels::embedding_of(&conn, &l.key)?;
        }
        Ok(lessons)
    }

    fn head(&self, mailbox: &str) -> anyhow::Result<Option<Head>> {
        let conn = self.db.conn()?;
        Ok(labels::active_head(&conn, mailbox)?)
    }

    /// Classifies `email` with its mailbox's scorer, storing nothing.
    /// `offline`: the Mac is known to be away, so only rules decide.
    pub async fn classify_with(&self, api: &Api, email: &Email, offline: bool) -> Result<Decision> {
        if offline {
            return Classifier::classify_offline(email);
        }
        self.classify(api, email, None).await
    }

    /// Classifies `email` with its mailbox's scorer, storing nothing. A
    /// `reader` gets the context its token may read, and the mailbox's
    /// lessons (earlier emails' subjects and the user's comments) and
    /// scorer only with `messages:read` for that mailbox.
    pub async fn classify(
        &self,
        api: &Api,
        email: &Email,
        reader: Option<&Principal>,
    ) -> Result<Decision> {
        let mut ctx = db::in_place(|| Self::context(api, reader)).map_err(internal)?;
        let mailbox =
            reader.is_none_or(|p| p.allows(&Scope::MessagesRead(Some(email.mailbox.clone()))));
        let head = if mailbox {
            ctx.lessons = db::in_place(|| self.lessons(api, &email.mailbox)).map_err(internal)?;
            db::in_place(|| self.head(&email.mailbox)).map_err(internal)?
        } else {
            None
        };
        self.classifier.classify(email, &ctx, head.as_ref()).await
    }

    /// Records the decision for learning, then refits the head when due,
    /// with the corrections the user made since.
    fn learn(&self, email: &Email, d: &Decision) -> anyhow::Result<()> {
        let conn = self.db.conn()?;
        let now = Utc::now();
        labels::record(
            &conn,
            &email.key(),
            &email.mailbox,
            d.embedding.as_deref(),
            d.leaf,
            d.by,
            now,
        )?;
        if labels::refit_due(&conn, &email.mailbox, now)? {
            corrections(&conn, &email.mailbox)?;
            if let Some(r) = labels::refit(&conn, &email.mailbox, now)? {
                tracing::info!(
                    mailbox = %email.mailbox,
                    rows = r.rows,
                    holdout = ?r.holdout,
                    activated = r.activated,
                    "email scorer refit"
                );
            }
        }
        Ok(())
    }
}

fn internal(e: anyhow::Error) -> Error {
    Error::Other(e.into())
}

/// What the user did since: promoted skips and the items' states.
fn corrections(conn: &rusqlite::Connection, mailbox: &str) -> anyhow::Result<()> {
    let mut promoted = conn.prepare(
        "SELECT message_id FROM inbox_skipped WHERE account = ?1 AND promoted IS NOT NULL",
    )?;
    let promoted: Vec<String> = promoted
        .query_map([mailbox], |r| r.get::<_, String>(0))?
        .map(|id| id.map(|id| format!("email:{mailbox}:{id}")))
        .collect::<rusqlite::Result<_>>()?;
    let mut items = conn.prepare(
        "SELECT source_key, SUM(state = 'done'), SUM(state = 'dismissed'), COUNT(*),
             group_concat(CASE WHEN state = 'dismissed' THEN json_extract(feedback, '$.reason') END)
         FROM inbox_items WHERE source_key LIKE ?1 GROUP BY source_key",
    )?;
    let outcomes: Vec<labels::Outcome> = items
        .query_map(params![format!("email:{mailbox}:%")], |r| {
            Ok(labels::Outcome {
                key: r.get(0)?,
                done: r.get::<_, i64>(1)? as usize,
                dismissed: r.get::<_, i64>(2)? as usize,
                total: r.get::<_, i64>(3)? as usize,
                reasons: r
                    .get::<_, Option<String>>(4)?
                    .unwrap_or_default()
                    .split(',')
                    .filter_map(|x| serde_json::from_value(Value::String(x.into())).ok())
                    .collect(),
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    labels::apply_outcomes(conn, &promoted, &outcomes, Utc::now())?;
    Ok(())
}

/// A stored Gmail message as the pipeline reads it.
pub fn email_of(s: &Stored) -> Email {
    let addr = |a: &atrium_core::api::MessageAddress| Address {
        name: a.name.clone(),
        email: a.email.clone(),
    };
    let (_, id) = crate::messages::parse_message_ref(&s.item.message_ref).unwrap_or_default();
    Email {
        mailbox: s.item.account.clone(),
        message_id: id.to_owned(),
        thread_id: Some(s.item.thread_id.clone()),
        from: s.item.from.as_ref().map(addr),
        to: s.item.to.iter().map(addr).collect(),
        cc: s.item.cc.iter().map(addr).collect(),
        subject: s.item.subject.clone(),
        body: s
            .item
            .body
            .clone()
            .unwrap_or_else(|| s.item.snippet.clone()),
        received_at: Some(s.item.received_at),
        headers: s.headers.clone(),
        labels: s.item.labels.clone(),
        apple: None,
        link: Some(format!(
            "https://mail.google.com/mail/u/0/#all/{}",
            s.item.thread_id
        )),
    }
}

/// The `email.classify` jobs of Gmail messages.
pub struct GmailJobs {
    api: Weak<Api>,
}

impl GmailJobs {
    pub fn new(api: &Arc<Api>) -> Self {
        Self {
            api: Arc::downgrade(api),
        }
    }
}

#[async_trait]
impl Handler for GmailJobs {
    async fn run(&self, job: &Job) -> Result<Value> {
        let api = self
            .api
            .upgrade()
            .ok_or_else(|| Error::Unavailable("the hub is stopping".into()))?;
        let Some(classifier) = api.classifier.clone() else {
            return Err(Error::Unavailable("no ai section in the config".into()));
        };
        let account = job
            .account
            .clone()
            .or_else(|| job.payload["account"].as_str().map(str::to_owned))
            .unwrap_or_default();
        let message = job.payload["message"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let store = api.messages.clone();
        let (a, m) = (account.clone(), message.clone());
        let Some(stored) = db::blocking(move || store.get(&a, &m))
            .await
            .map_err(internal)?
        else {
            return Ok(json!({"gone": true}));
        };
        let email = email_of(&stored);
        let decision = classifier.classify_with(&api, &email, job.offline).await?;
        let (c, e, d) = (classifier.clone(), email.clone(), decision.clone());
        if let Err(err) = db::blocking(move || c.learn(&e, &d)).await {
            tracing::warn!(error = %err, "email: cannot record the decision for learning");
        }
        let (api2, c, e, d) = (
            api.clone(),
            classifier.clone(),
            email.clone(),
            decision.clone(),
        );
        let added = db::blocking(move || apply(&api2, &c, &e, &d))
            .await
            .map_err(internal)?;
        tracing::info!(
            account = %account,
            label = %decision.leaf,
            by = decision.by.as_str(),
            items = added,
            "email classified"
        );
        Ok(json!({
            "label": decision.leaf,
            "by": decision.by,
            "items": added,
            "connector": GMAIL,
        }))
    }
}

fn actor() -> Principal {
    Principal {
        name: ACTOR.into(),
        scopes: vec![Scope::All],
    }
}

/// Adds the items, or logs the skip. An item the Inbox refuses (a project
/// without a writable database, a task that is gone) is retried without
/// its project, then left out; with none left the email is logged as
/// skipped with the reason.
fn apply(api: &Api, c: &MailClassifier, e: &Email, d: &Decision) -> anyhow::Result<usize> {
    let p = actor();
    if !d.actionable {
        crate::service::inbox::skip(api, &p, skip_request(e, d)).map_err(anyhow::Error::msg)?;
        return Ok(0);
    }
    let target = Target {
        calendar: c.calendars.get(&e.mailbox).cloned().flatten(),
        share_text: true,
    };
    let mut added = 0;
    for mut req in requests(e, d, &target) {
        match crate::service::inbox::add(api, &p, req.clone()) {
            Ok(_) => added += 1,
            Err(err) => {
                if let Some(atrium_core::suggestion::Action::CreateTask(t)) = req.action.as_mut()
                    && t.project.take().is_some()
                    && crate::service::inbox::add(api, &p, req).is_ok()
                {
                    added += 1;
                    continue;
                }
                tracing::warn!(error = %err, "email: an item was refused");
            }
        }
    }
    if added == 0 {
        let mut skipped = d.clone();
        skipped.reason = format!("its items could not be added: {}", d.reason);
        crate::service::inbox::skip(api, &p, skip_request(e, &skipped))
            .map_err(anyhow::Error::msg)?;
    }
    Ok(added)
}

#[cfg(test)]
mod tests {
    use super::*;
    use atrium_ai::email::{DecidedBy, Leaf};

    fn conn() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch(labels::SCHEMA).unwrap();
        c.execute_batch(
            "CREATE TABLE inbox_skipped (account TEXT, message_id TEXT, promoted TEXT);
             CREATE TABLE inbox_items (source_key TEXT, state TEXT, feedback TEXT);
             INSERT INTO inbox_skipped VALUES ('personal', 'news', 'item-1'), ('personal', 'kept', NULL);
             INSERT INTO inbox_items (source_key, state) VALUES
                 ('email:personal:two', 'done'), ('email:personal:two', 'dismissed'),
                 ('email:personal:noise', 'dismissed'),
                 ('email:personal:open', 'ready');
             INSERT INTO inbox_items VALUES
                 ('email:personal:handled', 'dismissed', '{\"reason\":\"already_done\",\"at\":\"2026-11-15T09:00:00Z\"}'),
                 ('email:personal:handled', 'dismissed', '{\"comment\":\"did it\",\"at\":\"2026-11-15T09:00:00Z\"}');",
        )
        .unwrap();
        c
    }

    #[test]
    fn corrections_follow_what_the_user_did() {
        let c = conn();
        let now = Utc::now();
        for (key, leaf) in [
            ("news", Leaf::Newsletter),
            ("kept", Leaf::Newsletter),
            ("two", Leaf::Meeting),
            ("noise", Leaf::Ask),
            ("open", Leaf::Ask),
            ("handled", Leaf::Reply),
        ] {
            labels::record(
                &c,
                &format!("email:personal:{key}"),
                "personal",
                Some(&[0.0]),
                leaf,
                DecidedBy::Triage,
                now,
            )
            .unwrap();
        }
        corrections(&c, "personal").unwrap();
        let got = |k: &str| -> (Option<String>, f64) {
            c.query_row(
                "SELECT corrected, weight FROM email_labels WHERE key = ?1",
                [format!("email:personal:{k}")],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };
        assert_eq!(
            got("news"),
            (Some("ask".into()), 5.0),
            "promoted from Skipped"
        );
        assert_eq!(got("kept"), (None, 1.0));
        assert_eq!(
            got("two"),
            (Some("meeting".into()), 5.0),
            "one accepted is enough"
        );
        assert_eq!(got("noise"), (Some("fyi".into()), 2.0), "all dismissed");
        assert_eq!(got("open"), (None, 1.0), "still undecided");
        assert_eq!(
            got("handled"),
            (Some("reply".into()), 5.0),
            "dismissed as handled already: it did need the user"
        );
    }
}
