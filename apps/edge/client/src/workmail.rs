//! Work mail into the Inbox (M8, ADR 0033). The work Microsoft 365 account
//! can't be read from the hub, so the app reads it from Apple Mail's store
//! on the Mac ([`crate::applemail`]) and classifies it here, against the
//! Mac's Ollama, with the shared pipeline ([`atrium_ai::email`]).
//!
//! **Bodies never leave the Mac.** The hub gets one item per thing an email
//! asks (title, sender, date, a one-line reason) and, for skipped mail,
//! the sender, subject, date and why. The scorer's embeddings and labels
//! stay in `workmail.sqlite` in the app's data folder.
//!
//! The watcher reads new rows of the chosen account's Inbox every minute,
//! with a cursor so each message is handled once; mail that came while
//! the Mac was off is read at the next start. The same classifier answers
//! other tools at `POST http://127.0.0.1:7412/v1/email/classify`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use atrium_ai::email::head::Head;
use atrium_ai::email::inbox::{Target, requests, skip_request};
use atrium_ai::email::{
    Address, AppleCategory, Classifier, Context, Decision, Email, Lesson, Models, PersonHint,
    ProjectHint, TaskHint, labels,
};
use atrium_core::api::TaskListQuery;
use atrium_core::inbox::{InboxListQuery, SkippedQuery};
use atrium_core::{Error, Result};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::applemail::{self, Mail, WorkMailSettings};
use crate::views::EmailView;
use crate::{Settings, SharedClient};

/// How often the store is read.
pub const EVERY: Duration = Duration::from_secs(60);
/// The app's own database for work mail.
pub const DB_FILE: &str = "workmail.sqlite";
/// Messages handled per pass.
const BATCH: usize = 50;
/// The projects, people and tasks are read again from the hub this often.
const CONTEXT_FOR: Duration = Duration::from_secs(10 * 60);
/// A message that fails this often is logged as skipped and passed over.
const MAX_FAILURES: u32 = 3;

/// What the watcher is doing, for Settings.
#[derive(Debug, Clone, Default, Serialize)]
pub struct WorkMailStatus {
    /// `off`, `choose_account`, `needs_access`, `no_hub`, `waiting_for_mac`,
    /// `hub_unreachable`, `ok` or `error`.
    pub state: String,
    pub message: Option<String>,
    pub checked_at: Option<DateTime<Utc>>,
    /// Since the app started.
    pub items: usize,
    pub skipped: usize,
    /// Where the classifier answers other tools, when it listens.
    pub endpoint: Option<String>,
}

/// The status, shared with the app's Settings command.
pub type SharedStatus = Arc<Mutex<WorkMailStatus>>;

fn set(status: &SharedStatus, state: &str, message: Option<String>) {
    let mut s = status.lock().expect("work mail status");
    s.state = state.into();
    s.message = message;
    s.checked_at = Some(Utc::now());
}

/// The app's work-mail database: the scorer's tables and the cursor.
pub fn open_db(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.execute_batch(labels::SCHEMA)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS workmail_cursor (
             account TEXT PRIMARY KEY,
             rowid INTEGER NOT NULL
         );
         -- The sentence that asked for each item: it stays on the Mac.
         CREATE TABLE IF NOT EXISTS workmail_quotes (
             source_key TEXT NOT NULL,
             title TEXT NOT NULL,
             quote TEXT NOT NULL,
             PRIMARY KEY (source_key, title)
         );",
    )?;
    Ok(conn)
}

fn cursor(conn: &Connection, account: &str) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT rowid FROM workmail_cursor WHERE account = ?1",
        [account],
        |r| r.get(0),
    )
    .optional()
}

fn save_quote(conn: &Connection, key: &str, title: &str, quote: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO workmail_quotes (source_key, title, quote) VALUES (?1, ?2, ?3)",
        params![key, title, quote],
    )?;
    Ok(())
}

/// A work email in full from Apple Mail, with the sentence that asked for
/// the item titled `title` (else every item's), for "Where it came from".
/// None when it isn't the work mailbox's or Mail no longer has it.
pub fn email_view(
    s: &WorkMailSettings,
    home: &Path,
    data_dir: &Path,
    mailbox: &str,
    message_id: &str,
    title: &str,
) -> std::result::Result<Option<EmailView>, String> {
    let Some(account) = s.account.as_deref().filter(|a| !a.is_empty()) else {
        return Ok(None);
    };
    if mailbox != s.mailbox {
        return Ok(None);
    }
    let dir = applemail::store_dir(home)?;
    let Some(m) = applemail::read_one(&dir, account, message_id)? else {
        return Ok(None);
    };
    let key = format!("email:{mailbox}:{message_id}");
    let quotes: Vec<(String, String)> = open_db(&data_dir.join(DB_FILE))
        .and_then(|c| {
            let mut stmt =
                c.prepare("SELECT title, quote FROM workmail_quotes WHERE source_key = ?1")?;
            stmt.query_map([&key], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        })
        .unwrap_or_default();
    let mine: Vec<String> = quotes
        .iter()
        .filter(|(t, _)| t == title)
        .map(|(_, q)| q.clone())
        .collect();
    let show = |a: &applemail::Address| match &a.name {
        Some(n) => format!("{n} <{}>", a.email),
        None => a.email.clone(),
    };
    Ok(Some(EmailView {
        from: m.from.as_ref().map(show),
        to: m.to.iter().map(show).collect(),
        cc: m.cc.iter().map(show).collect(),
        subject: m.subject,
        received_at: Some(m.received_at),
        body: m.body,
        highlights: if mine.is_empty() {
            quotes.into_iter().map(|(_, q)| q).collect()
        } else {
            mine
        },
    }))
}

fn save_cursor(conn: &Connection, account: &str, rowid: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO workmail_cursor (account, rowid) VALUES (?1, ?2)
         ON CONFLICT (account) DO UPDATE SET rowid = max(rowid, excluded.rowid)",
        params![account, rowid],
    )?;
    Ok(())
}

/// A message from the store as the pipeline reads it.
pub fn email_of(m: &Mail, mailbox: &str) -> Email {
    let addr = |a: &applemail::Address| Address {
        name: a.name.clone(),
        email: a.email.clone(),
    };
    Email {
        mailbox: mailbox.to_owned(),
        message_id: m.message_id.clone(),
        thread_id: m.conversation_id.map(|c| c.to_string()),
        from: m.from.as_ref().map(addr),
        to: m.to.iter().map(addr).collect(),
        cc: m.cc.iter().map(addr).collect(),
        subject: m.subject.clone(),
        body: m.body.clone().unwrap_or_default(),
        received_at: Some(m.received_at),
        headers: m.headers.clone(),
        labels: Vec::new(),
        apple: Some(AppleCategory {
            category: m.apple.category,
            urgent: m.apple.urgent,
            high_impact: m.apple.high_impact,
        }),
        link: Some(format!("message:%3C{}%3E", m.message_id)),
    }
}

/// This machine's time zone, from `/etc/localtime` (macOS, Linux).
fn local_timezone() -> Option<chrono_tz::Tz> {
    let link = std::fs::read_link("/etc/localtime").ok()?;
    let s = link.to_string_lossy();
    s.split("zoneinfo/").nth(1)?.parse().ok()
}

/// The recipient's world from the hub: projects, people, open tasks.
async fn read_context(hub: &crate::HubClient, address: Option<String>) -> Result<Context> {
    let opts = hub
        .form_options()
        .await
        .map_err(|e| Error::Unavailable(format!("the hub: {e}")))?;
    let names: std::collections::HashMap<&str, &str> = opts
        .people
        .iter()
        .map(|p| (p.id.as_str(), p.name.as_str()))
        .collect();
    let people: Vec<PersonHint> = opts
        .people
        .iter()
        .map(|p| PersonHint {
            id: p.id.clone(),
            name: p.name.clone(),
            emails: Vec::new(),
        })
        .collect();
    let tasks = hub
        .list_tasks(&TaskListQuery {
            limit: Some(200),
            ..TaskListQuery::default()
        })
        .await
        .map(|l| l.tasks)
        .unwrap_or_default();
    Ok(Context {
        me: opts
            .me
            .as_ref()
            .and_then(|m| people.iter().find(|p| &p.id == m).cloned()),
        addresses: address.into_iter().collect(),
        projects: opts
            .projects
            .iter()
            .map(|p| ProjectHint {
                id: p.id.clone(),
                name: p.name.clone(),
                people: p
                    .people
                    .iter()
                    .filter_map(|id| names.get(id.as_str()).map(|n| (*n).to_owned()))
                    .collect(),
                ..ProjectHint::default()
            })
            .collect(),
        people,
        tasks: tasks
            .into_iter()
            .map(|t| TaskHint {
                key: t.key.unwrap_or(t.task_ref),
                title: t.title,
                project: t.project,
                due: t.due,
                status: t.status_option,
            })
            .collect(),
        timezone: local_timezone(),
        now: Some(Utc::now()),
        lessons: Vec::new(),
    })
}

/// The classifier and what it reads, shared by the watcher and the
/// endpoint.
pub struct WorkMail {
    classifier: Classifier,
    hub: Arc<SharedClient>,
    db: PathBuf,
    /// The hub's context and the mailbox's lessons, for that mailbox.
    context: tokio::sync::Mutex<Option<(Instant, String, Context)>>,
    pub status: SharedStatus,
}

impl WorkMail {
    pub fn new(s: &WorkMailSettings, hub: Arc<SharedClient>, data_dir: &Path) -> Self {
        Self {
            classifier: Classifier::new(Models::new(
                &s.ollama_url,
                s.triage_model.as_deref(),
                s.extract_model.as_deref(),
                s.embed_model.as_deref(),
            )),
            hub,
            db: data_dir.join(DB_FILE),
            context: tokio::sync::Mutex::new(None),
            status: SharedStatus::default(),
        }
    }

    async fn context(&self, address: Option<String>, mailbox: &str) -> Result<Context> {
        let mut cached = self.context.lock().await;
        if let Some((at, m, c)) = cached.as_ref()
            && at.elapsed() < CONTEXT_FOR
            && m == mailbox
        {
            return Ok(c.clone());
        }
        let hub = self
            .hub
            .get()
            .ok_or_else(|| Error::Unavailable("this app isn't paired with a hub".into()))?;
        let mut c = read_context(&hub, address).await?;
        c.lessons = self.lessons(&hub, mailbox).await.unwrap_or_else(|e| {
            tracing::warn!(error = %e, "work mail: lessons unavailable");
            Vec::new()
        });
        *cached = Some((Instant::now(), mailbox.to_owned(), c.clone()));
        Ok(c)
    }

    /// What the user said when dismissing the mailbox's items (ADR 0034),
    /// with the embeddings kept here: work mail's never leave the Mac.
    async fn lessons(&self, hub: &crate::HubClient, mailbox: &str) -> anyhow::Result<Vec<Lesson>> {
        let items = hub
            .inbox(&InboxListQuery {
                state: Some("dismissed".into()),
                limit: Some(500),
                ..InboxListQuery::default()
            })
            .await?;
        let mut lessons = Lesson::from_items(&items, mailbox);
        for l in &mut lessons {
            l.embedding = self.with_db(|c| labels::embedding_of(c, &l.key))?;
        }
        Ok(lessons)
    }

    /// Runs `f` on the work-mail database, opened for just this step, so
    /// no connection is held across an await.
    fn with_db<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T> {
        open_db(&self.db)
            .and_then(|c| f(&c))
            .map_err(|e| Error::Other(format!("{}: {e}", self.db.display()).into()))
    }

    fn head(&self, mailbox: &str) -> Option<Head> {
        self.with_db(|c| labels::active_head(c, mailbox))
            .ok()
            .flatten()
    }

    /// Classifies one email for any caller, storing nothing.
    pub async fn classify(&self, email: &Email) -> Result<Decision> {
        let ctx = self.context(None, &email.mailbox).await.unwrap_or_default();
        let head = self.head(&email.mailbox);
        self.classifier.classify(email, &ctx, head.as_ref()).await
    }

    /// One pass over the store: new mail classified and sent to the hub.
    pub async fn pass(&self, s: &WorkMailSettings, home: &Path, failures: &mut (i64, u32)) {
        let Some(account) = s.account.clone().filter(|a| !a.is_empty()) else {
            return set(&self.status, "choose_account", None);
        };
        let dir = match applemail::store_dir(home) {
            Ok(d) => d,
            Err(e) => return set(&self.status, "needs_access", Some(e)),
        };
        let Some(hub) = self.hub.get() else {
            return set(&self.status, "no_hub", None);
        };
        let address = applemail::accounts(home, &dir)
            .ok()
            .and_then(|a| a.into_iter().find(|x| x.id == account))
            .and_then(|a| a.address);
        let start = match self.with_db(|c| cursor(c, &account)) {
            Ok(c) => c,
            Err(e) => return set(&self.status, "error", Some(e.to_string())),
        };
        let since = match start {
            Some(_) => DateTime::UNIX_EPOCH,
            None => Utc::now() - chrono::Duration::days(i64::from(s.backfill_days)),
        };
        let (mail, top) =
            match applemail::read_new(&dir, &account, start.unwrap_or(0), since, BATCH) {
                Ok(r) => r,
                Err(e) => return set(&self.status, "error", Some(e)),
            };
        let ctx = match self.context(address, &s.mailbox).await {
            Ok(c) => c,
            Err(e) => return set(&self.status, "hub_unreachable", Some(e.to_string())),
        };
        let head = self.head(&s.mailbox);
        let target = Target {
            calendar: s.calendar.clone(),
            share_text: false,
        };
        let mut done_all = true;
        for m in &mail {
            let email = email_of(m, &s.mailbox);
            let decision = match self.classifier.classify(&email, &ctx, head.as_ref()).await {
                Ok(d) => d,
                Err(Error::Unavailable(e)) => {
                    set(&self.status, "waiting_for_mac", Some(e));
                    done_all = false;
                    break;
                }
                Err(e) => {
                    if failures.0 == m.rowid {
                        failures.1 += 1;
                    } else {
                        *failures = (m.rowid, 1);
                    }
                    if failures.1 < MAX_FAILURES {
                        tracing::warn!(error = %e, "work mail: an email could not be classified; trying again");
                        set(&self.status, "error", Some(e.to_string()));
                        done_all = false;
                        break;
                    }
                    let mut d = Decision::skip(
                        atrium_ai::email::Leaf::Fyi,
                        format!("could not be classified: {e}"),
                        atrium_ai::email::DecidedBy::Rule,
                    );
                    d.reason.truncate(150);
                    d
                }
            };
            let sent = if decision.actionable {
                let mut ok = true;
                let reqs = requests(&email, &decision, &target);
                for (req, item) in reqs.iter().zip(&decision.items) {
                    if let Some(q) = &item.quote {
                        let title = req.action.as_ref().and_then(|a| a.title());
                        let title = title.unwrap_or(&item.title);
                        let _ = self.with_db(|c| save_quote(c, &email.key(), title, q));
                    }
                }
                for req in reqs {
                    match hub.add_inbox_item(&req).await {
                        Ok(_) => self.status.lock().expect("status").items += 1,
                        Err(e) if e.is_rejected() => {
                            tracing::warn!(error = %e, "work mail: the hub refused an item");
                        }
                        Err(e) => {
                            set(&self.status, "hub_unreachable", Some(e.to_string()));
                            ok = false;
                            break;
                        }
                    }
                }
                ok
            } else {
                match hub.skip_email(&skip_request(&email, &decision)).await {
                    Ok(_) => {
                        self.status.lock().expect("status").skipped += 1;
                        true
                    }
                    Err(e) if e.is_rejected() => true,
                    Err(e) => {
                        set(&self.status, "hub_unreachable", Some(e.to_string()));
                        false
                    }
                }
            };
            if !sent {
                done_all = false;
                break;
            }
            let _ = self.with_db(|c| {
                labels::record(
                    c,
                    &email.key(),
                    &s.mailbox,
                    decision.embedding.as_deref(),
                    decision.leaf,
                    decision.by,
                    Utc::now(),
                )?;
                save_cursor(c, &account, m.rowid)
            });
        }
        if done_all && mail.len() < BATCH {
            let _ = self.with_db(|c| save_cursor(c, &account, top));
            set(&self.status, "ok", None);
        }
        if let Err(e) = self.learn(&hub, &s.mailbox).await {
            tracing::warn!(error = %e, "work mail: refit failed");
        }
    }

    /// Refits the scorer when due, with what the user did on the hub.
    async fn learn(&self, hub: &crate::HubClient, mailbox: &str) -> anyhow::Result<()> {
        if !self.with_db(|c| labels::refit_due(c, mailbox, Utc::now()))? {
            return Ok(());
        }
        let prefix = format!("email:{mailbox}:");
        let promoted: Vec<String> = hub
            .skipped(&SkippedQuery {
                days: Some(30),
                limit: Some(500),
            })
            .await?
            .into_iter()
            .filter(|s| s.account == mailbox && s.promoted.is_some())
            .map(|s| format!("{prefix}{}", s.message_id))
            .collect();
        let items = hub
            .inbox(&InboxListQuery {
                state: Some("ready,processing,done,dismissed".into()),
                limit: Some(500),
                ..InboxListQuery::default()
            })
            .await?;
        let mut outcomes: std::collections::BTreeMap<String, labels::Outcome> = Default::default();
        for i in items.iter().filter(|i| i.source_key.starts_with(&prefix)) {
            let o = outcomes
                .entry(i.source_key.clone())
                .or_insert_with(|| labels::Outcome {
                    key: i.source_key.clone(),
                    ..Default::default()
                });
            o.total += 1;
            match i.state {
                atrium_core::inbox::ItemState::Done => o.done += 1,
                atrium_core::inbox::ItemState::Dismissed => {
                    o.dismissed += 1;
                    o.reasons.extend(i.feedback.as_ref().and_then(|f| f.reason));
                }
                _ => {}
            }
        }
        let outcomes: Vec<labels::Outcome> = outcomes.into_values().collect();
        let refit = self.with_db(|c| {
            labels::apply_outcomes(c, &promoted, &outcomes, Utc::now())?;
            labels::refit(c, mailbox, Utc::now())
        })?;
        if let Some(r) = refit {
            tracing::info!(rows = r.rows, holdout = ?r.holdout, activated = r.activated, "work mail scorer refit");
        }
        Ok(())
    }
}

/// `POST /v1/email/classify` on loopback for other tools: an [`Email`] in,
/// a [`Decision`] out; nothing stored. 503 while the models are away.
pub async fn serve(work: Arc<WorkMail>, bind: String) {
    use axum::http::StatusCode;
    use axum::routing::{get, post};
    let app = axum::Router::new()
        .route("/health", get(|| async { "ok" }))
        .route(
            "/v1/email/classify",
            post(
                |axum::extract::State(w): axum::extract::State<Arc<WorkMail>>,
                 axum::Json(email): axum::Json<Email>| async move {
                    match w.classify(&email).await {
                        Ok(d) => Ok(axum::Json(d)),
                        Err(Error::Unavailable(m)) => Err((StatusCode::SERVICE_UNAVAILABLE, m)),
                        Err(e) => Err((StatusCode::BAD_GATEWAY, e.to_string())),
                    }
                },
            ),
        )
        // No token, so no web page may call it (DNS rebinding included).
        .layer(axum::middleware::from_fn(
            crate::ollama_gate::refuse_web_pages,
        ))
        .with_state(work.clone());
    match tokio::net::TcpListener::bind(&bind).await {
        Ok(listener) => {
            work.status.lock().expect("status").endpoint =
                Some(format!("http://{bind}/v1/email/classify"));
            tracing::info!(%bind, "email classifier listening");
            if let Err(e) = axum::serve(listener, app).await {
                tracing::warn!(error = %e, "email classifier stopped");
            }
        }
        Err(e) => tracing::warn!(%bind, error = %e, "email classifier cannot listen"),
    }
}

/// Watches the work account while the app runs, as `edge.yaml` says. The
/// models and the endpoint are read at start; a change to them applies at
/// the next start of the app.
pub async fn run(
    hub: Arc<SharedClient>,
    settings: PathBuf,
    data_dir: PathBuf,
    home: PathBuf,
    status: SharedStatus,
) {
    let first = Settings::load_or_create(&settings)
        .unwrap_or_default()
        .work_mail;
    let mut work = WorkMail::new(&first, hub, &data_dir);
    work.status = status;
    let work = Arc::new(work);
    if !first.endpoint.trim().is_empty() {
        tokio::spawn(serve(work.clone(), first.endpoint.trim().to_owned()));
    }
    let mut failures = (0, 0);
    loop {
        let s = Settings::load_or_create(&settings)
            .unwrap_or_default()
            .work_mail;
        if s.enabled {
            work.pass(&s, &home, &mut failures).await;
        } else {
            set(&work.status, "off", None);
        }
        tokio::time::sleep(EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cursor_only_moves_forward() {
        let dir = tempfile::tempdir().unwrap();
        let conn = open_db(&dir.path().join(DB_FILE)).unwrap();
        assert_eq!(cursor(&conn, "ACC").unwrap(), None);
        save_cursor(&conn, "ACC", 10).unwrap();
        save_cursor(&conn, "ACC", 7).unwrap();
        assert_eq!(cursor(&conn, "ACC").unwrap(), Some(10));
        // Opening again keeps it.
        let conn = open_db(&dir.path().join(DB_FILE)).unwrap();
        assert_eq!(cursor(&conn, "ACC").unwrap(), Some(10));
    }

    #[test]
    fn mail_becomes_an_email_without_leaving_anything_out() {
        let m = Mail {
            rowid: 3,
            message_id: "m1@example.org".into(),
            received_at: "2026-11-13T14:35:09Z".parse().unwrap(),
            from: Some(applemail::Address {
                name: Some("Ada".into()),
                email: "ada@example.org".into(),
            }),
            to: vec![],
            cc: vec![],
            subject: "Plan".into(),
            conversation_id: Some(9),
            apple: applemail::AppleCategory {
                category: Some(0),
                urgent: true,
                ..Default::default()
            },
            body: Some("Can you review it?".into()),
            headers: Default::default(),
        };
        let e = email_of(&m, "work");
        assert_eq!(e.key(), "email:work:m1@example.org");
        assert_eq!(e.thread_id.as_deref(), Some("9"));
        assert!(e.apple.as_ref().unwrap().urgent);
        assert_eq!(e.body, "Can you review it?");
    }
}
