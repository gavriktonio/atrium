//! Personal Gmail on the hub (M8): read-only, as the user through OAuth,
//! near-real-time through a Pub/Sub pull subscription, so the Mac can be
//! off and the hub needs no public endpoint.
//!
//! Each mailbox runs one loop: renew the watch when it is a day old, read
//! what was added since the stored history id, store new messages, queue
//! one `email.classify` job each (local only: they wait for the Mac in
//! [`crate::local_jobs`]) and announce `message.received`; then wait on the
//! subscription (a long pull), or [`POLL`] without one. The cursor moves
//! only after the messages are stored, so a restart never loses mail, and
//! a message or a job is never stored twice.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use atrium_core::api::HubEvent;
use atrium_core::config::{Config, GmailAccount};
use atrium_google::GoogleError;
use atrium_google::gmail::{GmailClient, Message};
use atrium_google::oauth::{GMAIL_SCOPES, OAuthClient, SignIn, UserTokens};
use chrono::Utc;
use clap::Subcommand;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::db;
use crate::events::Bus;
use crate::local_jobs;
use crate::messages::{self, Store};

/// How often a mailbox without a subscription is read.
const POLL: Duration = Duration::from_secs(180);
/// A mailbox with a subscription is still read this often, in case a note
/// was lost.
const SAFETY_POLL: Duration = Duration::from_secs(15 * 60);
/// The watch is renewed when it is older than this (Gmail keeps it 7 days).
const RENEW_WATCH: chrono::Duration = chrono::Duration::hours(24);
/// The wait after a failed round; auth failures wait longer.
const RETRY: Duration = Duration::from_secs(60);
const RETRY_AUTH: Duration = Duration::from_secs(15 * 60);
/// The job kind the classifier handles.
pub const CLASSIFY: &str = "email.classify";

#[derive(Subcommand)]
pub enum GmailCommand {
    /// Sign in as the user in a browser on this machine and print the
    /// refresh token for the account's `refresh_token_env`. Needs no config.
    SignIn {
        /// Env var holding the OAuth client id.
        #[arg(long, default_value = "ATRIUM_GMAIL_CLIENT_ID")]
        client_id_env: String,
        /// Env var holding the OAuth client secret.
        #[arg(long, default_value = "ATRIUM_GMAIL_CLIENT_SECRET")]
        client_secret_env: String,
        /// Print the address to open instead of opening a browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Each mailbox's address, cursor, watch and last error.
    Status,
    /// Read new mail once (and renew the watch if due).
    Sync {
        /// The account id; default every one.
        account: Option<String>,
    },
}

/// One mailbox.
pub struct Mailbox {
    pub config: GmailAccount,
    client: GmailClient,
    store: Store,
    jobs: local_jobs::Queue,
    events: Bus,
}

/// What one round read.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Round {
    pub new: usize,
    /// The cursor was too old and recent mail was listed instead.
    pub resynced: bool,
}

impl Mailbox {
    pub fn new(
        config: GmailAccount,
        client: GmailClient,
        store: Store,
        jobs: local_jobs::Queue,
        events: Bus,
    ) -> Self {
        Self {
            config,
            client,
            store,
            jobs,
            events,
        }
    }

    /// A mailbox from its config, with its secrets from the environment.
    pub fn open(
        config: &GmailAccount,
        store: Store,
        jobs: local_jobs::Queue,
        events: Bus,
    ) -> anyhow::Result<Self> {
        let secret = |env: &str| atrium_core::config::secret(env).map_err(anyhow::Error::from);
        let oauth = OAuthClient::new(
            &secret(&config.client_id_env)?,
            &secret(&config.client_secret_env)?,
        );
        let http = reqwest::Client::new();
        let tokens = UserTokens::new(oauth, &secret(&config.refresh_token_env)?, http.clone());
        Ok(Self::new(
            config.clone(),
            GmailClient::new(tokens, http),
            store,
            jobs,
            events,
        ))
    }

    fn account(&self) -> &str {
        &self.config.id
    }

    /// A Gmail search for the watched labels received in the last `days`.
    fn recent_query(&self, days: u32) -> String {
        let labels: Vec<String> = self
            .config
            .labels
            .iter()
            .map(|l| format!("label:{}", l.to_lowercase()))
            .collect();
        format!("{{{}}} newer_than:{}d", labels.join(" "), days.max(1))
    }

    /// Renews the watch when there is a topic and the last one is a day old.
    pub async fn renew_watch(&self) -> anyhow::Result<bool> {
        let Some(topic) = &self.config.topic else {
            return Ok(false);
        };
        let (store, account) = (self.store.clone(), self.account().to_owned());
        let cursor = db::blocking(move || store.cursor(&account)).await?;
        if cursor
            .watched_at
            .is_some_and(|t| Utc::now() - t < RENEW_WATCH)
        {
            return Ok(false);
        }
        let w = self.client.watch(topic, &self.config.labels).await?;
        let (store, account) = (self.store.clone(), self.account().to_owned());
        db::blocking(move || store.watched(&account, w.expiration)).await?;
        tracing::info!(account = %self.config.id, expires = %w.expiration, "gmail watch renewed");
        Ok(true)
    }

    /// Reads what was added since the cursor, stores it, queues it for the
    /// classifier and moves the cursor.
    pub async fn sync(&self) -> anyhow::Result<Round> {
        let (store, account) = (self.store.clone(), self.account().to_owned());
        let cursor = db::blocking(move || store.cursor(&account)).await?;
        let mut round = Round::default();
        let (ids, next, email) = match cursor.history_id {
            Some(start) => match self.client.changes(start, &self.config.labels).await {
                Ok(ch) => (ch.added, ch.history_id, None),
                // Gmail keeps about a week of history.
                Err(e) if e.status() == Some(404) => {
                    tracing::warn!(account = %self.config.id, "gmail cursor too old; listing recent mail");
                    round.resynced = true;
                    self.recent(self.config.backfill_days.max(7)).await?
                }
                Err(e) => return Err(e.into()),
            },
            None => self.recent(self.config.backfill_days).await?,
        };
        for id in &ids {
            if self.take(id).await? {
                round.new += 1;
            }
        }
        let (store, account) = (self.store.clone(), self.account().to_owned());
        db::blocking(move || store.synced(&account, email.as_deref(), next)).await?;
        Ok(round)
    }

    /// The ids of recent mail and the history id to continue from.
    async fn recent(&self, days: u32) -> anyhow::Result<(Vec<String>, u64, Option<String>)> {
        // The profile first: mail arriving while listing is read again from
        // this history id, and skipped as already stored.
        let profile = self.client.profile().await?;
        let ids = if days == 0 {
            Vec::new()
        } else {
            self.client.search(&self.recent_query(days)).await?
        };
        Ok((ids, profile.history_id, Some(profile.email_address)))
    }

    /// Stores one message and queues it, unless it is stored already or
    /// gone. Answers whether it was new.
    async fn take(&self, id: &str) -> anyhow::Result<bool> {
        let (store, account, mid) = (self.store.clone(), self.account().to_owned(), id.to_owned());
        if db::blocking(move || store.has(&account, &mid)).await? {
            return Ok(false);
        }
        let Some(raw) = self.client.message(id).await? else {
            return Ok(false);
        };
        // One message that can't be read (or trips a parser bug) is left
        // out, so it can't hold the cursor back for every message after it.
        let Some(message) = std::panic::catch_unwind(|| Message::parse(&raw))
            .ok()
            .flatten()
        else {
            tracing::warn!(account = %self.config.id, message = %id, "gmail: unreadable message left out");
            return Ok(false);
        };
        let (store, jobs, account) = (
            self.store.clone(),
            self.jobs.clone(),
            self.account().to_owned(),
        );
        let new = db::blocking(move || -> anyhow::Result<bool> {
            let new = store.insert(&account, &message)?;
            // The job carries the reference only; the body stays in `messages`.
            jobs.enqueue(
                CLASSIFY,
                &format!("{CLASSIFY}:{account}:{}", message.id),
                Some(&account),
                &json!({ "account": account, "message": message.id }),
            )?;
            Ok(new)
        })
        .await?;
        if new {
            self.events.emit(HubEvent::MessageReceived {
                message: messages::message_ref(self.account(), id),
                account: self.account().to_owned(),
            });
        }
        Ok(new)
    }

    /// Drops bodies older than the retention window.
    async fn drop_old_bodies(&self) -> anyhow::Result<usize> {
        let before = Utc::now() - chrono::Duration::days(i64::from(self.config.retention_days));
        let (store, account) = (self.store.clone(), self.account().to_owned());
        db::blocking(move || store.drop_bodies(&account, before)).await
    }

    async fn round(&self) -> anyhow::Result<Round> {
        self.renew_watch().await?;
        let round = self.sync().await?;
        if round.new > 0 {
            tracing::info!(account = %self.config.id, new = round.new, "gmail: new mail");
        }
        Ok(round)
    }

    /// Waits for the next reason to read the mailbox: a note on the
    /// subscription (acknowledged once read), or the poll interval.
    async fn wait(&self) -> anyhow::Result<()> {
        let Some(sub) = &self.config.subscription else {
            tokio::time::sleep(POLL).await;
            return Ok(());
        };
        let deadline = tokio::time::Instant::now() + SAFETY_POLL;
        while tokio::time::Instant::now() < deadline {
            let notes = self.client.pull(sub).await?;
            if notes.is_empty() {
                continue;
            }
            // Read first, then acknowledge: a crash in between only means
            // the note comes again.
            self.round().await?;
            let ids: Vec<String> = notes.into_iter().map(|n| n.ack_id).collect();
            self.client.acknowledge(sub, &ids).await?;
        }
        Ok(())
    }

    /// The mailbox's loop.
    pub async fn run(self: Arc<Self>) {
        let mut last_prune = None;
        loop {
            let result = async {
                self.round().await?;
                if last_prune.is_none_or(|t: chrono::DateTime<Utc>| Utc::now() - t > chrono::Duration::hours(24)) {
                    let n = self.drop_old_bodies().await?;
                    if n > 0 {
                        tracing::info!(account = %self.config.id, messages = n, "gmail: old bodies dropped");
                    }
                    last_prune = Some(Utc::now());
                }
                self.wait().await
            }
            .await;
            if let Err(e) = result {
                let auth = e
                    .downcast_ref::<GoogleError>()
                    .is_some_and(|g| matches!(g, GoogleError::Auth(_)));
                tracing::warn!(account = %self.config.id, error = %format!("{e:#}"), "gmail round failed");
                let (store, account, msg) =
                    (self.store.clone(), self.config.id.clone(), format!("{e:#}"));
                let _ = db::blocking(move || store.failed(&account, &msg)).await;
                tokio::time::sleep(if auth { RETRY_AUTH } else { RETRY }).await;
            }
        }
    }
}

/// The mailboxes of the config; one that cannot be opened (a missing
/// secret) is left out with a warning.
pub fn open_all(
    config: &Config,
    store: &Store,
    jobs: &local_jobs::Queue,
    events: &Bus,
) -> Vec<Arc<Mailbox>> {
    config
        .gmail
        .iter()
        .filter_map(
            |a| match Mailbox::open(a, store.clone(), jobs.clone(), events.clone()) {
                Ok(m) => Some(Arc::new(m)),
                Err(e) => {
                    tracing::warn!(account = %a.id, error = %format!("{e:#}"), "gmail unavailable");
                    None
                }
            },
        )
        .collect()
}

/// The browser sign-in: listens on a loopback port for Google's redirect.
async fn sign_in(
    client_id_env: &str,
    client_secret_env: &str,
    no_browser: bool,
) -> anyhow::Result<()> {
    let secret = |env: &str| {
        std::env::var(env).with_context(|| format!("set {env} to the OAuth client's value"))
    };
    let oauth = OAuthClient::new(&secret(client_id_env)?, &secret(client_secret_env)?);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let redirect = format!("http://127.0.0.1:{}/", listener.local_addr()?.port());
    let flow = SignIn::new(&redirect);
    let url = flow.url(&oauth, GMAIL_SCOPES);
    eprintln!("Sign in to the Gmail account Atrium should read:\n\n  {url}\n");
    if !no_browser {
        let opener = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let _ = std::process::Command::new(opener).arg(&url).status();
    }
    let (mut socket, _) = listener.accept().await?;
    let mut buf = vec![0u8; 8192];
    let n = socket.read(&mut buf).await?;
    let request = String::from_utf8_lossy(&buf[..n]);
    let target = request.split_whitespace().nth(1).unwrap_or("/");
    let query = target.split_once('?').map_or("", |(_, q)| q);
    let outcome = match flow.code_from(query) {
        Ok(code) => flow.finish(&oauth, &reqwest::Client::new(), &code).await,
        Err(e) => Err(e),
    };
    let page = if outcome.is_ok() {
        "Signed in. You can close this tab and go back to the terminal."
    } else {
        "Sign-in failed. See the terminal."
    };
    let _ = socket
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
                page.len()
            )
            .as_bytes(),
        )
        .await;
    let refresh = outcome?;
    eprintln!("Refresh token for the account's refresh_token_env (keep it secret):");
    println!("{refresh}");
    Ok(())
}

pub async fn run(
    cmd: GmailCommand,
    config: Option<&Config>,
    db: Option<atrium_store::Db>,
) -> anyhow::Result<()> {
    if let GmailCommand::SignIn {
        client_id_env,
        client_secret_env,
        no_browser,
    } = &cmd
    {
        return sign_in(client_id_env, client_secret_env, *no_browser).await;
    }
    let (config, db) = (
        config.context("this command needs the hub config")?,
        db.context("this command needs the database")?,
    );
    let store = Store::new(db.clone());
    match cmd {
        GmailCommand::SignIn { .. } => unreachable!("handled above"),
        GmailCommand::Status => {
            if config.gmail.is_empty() {
                println!("no gmail accounts in the config");
            }
            for a in &config.gmail {
                let c = store.cursor(&a.id)?;
                let t = |t: Option<chrono::DateTime<Utc>>| {
                    t.map_or_else(|| "-".into(), |t| t.format("%Y-%m-%d %H:%M").to_string())
                };
                println!(
                    "{}: {}  history {}  synced {}  watch until {}  {}",
                    a.id,
                    c.email.as_deref().unwrap_or("(not synced yet)"),
                    c.history_id.map_or_else(|| "-".into(), |h| h.to_string()),
                    t(c.last_sync_at),
                    if a.topic.is_some() {
                        t(c.watch_expires_at)
                    } else {
                        "(polling)".into()
                    },
                    c.last_error
                        .map(|e| format!("error at {}: {e}", t(c.last_error_at)))
                        .unwrap_or_default(),
                );
            }
        }
        GmailCommand::Sync { account } => {
            let jobs = local_jobs::Queue::new(db);
            for m in open_all(config, &store, &jobs, &Bus::default()) {
                if account.as_ref().is_some_and(|a| a != &m.config.id) {
                    continue;
                }
                m.renew_watch().await?;
                let r = m.sync().await?;
                println!(
                    "{}: {} new{}",
                    m.config.id,
                    r.new,
                    if r.resynced {
                        " (cursor was too old; read recent mail)"
                    } else {
                        ""
                    }
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use atrium_store::Db;
    use base64::Engine;
    use serde_json::Value;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn account() -> GmailAccount {
        GmailAccount {
            id: "personal".into(),
            client_id_env: "A".into(),
            client_secret_env: "B".into(),
            refresh_token_env: "C".into(),
            topic: None,
            subscription: None,
            labels: vec!["INBOX".into()],
            backfill_days: 2,
            retention_days: 90,
            calendar: None,
        }
    }

    fn raw(id: &str) -> Value {
        let body =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode("Please review the plan.");
        json!({
            "id": id, "threadId": "t", "historyId": "1", "internalDate": "1763100000000",
            "labelIds": ["INBOX"], "snippet": "Please review",
            "payload": {"mimeType": "text/plain",
                "headers": [{"name": "From", "value": "Ada <ada@example.org>"}, {"name": "Subject", "value": "Plan"}],
                "body": {"data": body}}
        })
    }

    async fn mailbox(server: &MockServer, db: &Db) -> (Mailbox, Bus) {
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"access_token": "t"})))
            .mount(server)
            .await;
        let oauth = OAuthClient::new("id", "s").with_token_uri(&format!("{}/token", server.uri()));
        let client = GmailClient::new(
            UserTokens::new(oauth, "r", reqwest::Client::new()),
            reqwest::Client::new(),
        )
        .with_base(&server.uri());
        let bus = Bus::default();
        let m = Mailbox::new(
            account(),
            client,
            Store::new(db.clone()),
            local_jobs::Queue::new(db.clone()),
            bus.clone(),
        );
        (m, bus)
    }

    fn db() -> Db {
        let db = Db::open_in_memory().unwrap();
        db.migrate(messages::MIGRATIONS).unwrap();
        db.migrate(local_jobs::MIGRATIONS).unwrap();
        db
    }

    #[tokio::test]
    async fn first_run_backfills_then_follows_history_once_each() {
        let server = MockServer::start().await;
        let db = db();
        let (m, bus) = mailbox(&server, &db).await;
        let mut events = bus.subscribe();
        Mock::given(method("GET"))
            .and(path("/users/me/profile"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"emailAddress": "me@example.com", "historyId": "100"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/me/messages"))
            .and(query_param("q", "{label:inbox} newer_than:2d"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"messages": [{"id": "m1"}]})),
            )
            .mount(&server)
            .await;
        for id in ["m1", "m2"] {
            Mock::given(method("GET"))
                .and(path(format!("/users/me/messages/{id}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(raw(id)))
                .mount(&server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/users/me/history"))
            .and(query_param("startHistoryId", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "history": [{"messagesAdded": [
                    {"message": {"id": "m1", "labelIds": ["INBOX"]}},
                    {"message": {"id": "m2", "labelIds": ["INBOX"]}}
                ]}],
                "historyId": "110"
            })))
            .mount(&server)
            .await;

        assert_eq!(
            m.sync().await.unwrap(),
            Round {
                new: 1,
                resynced: false
            }
        );
        let c = Store::new(db.clone()).cursor("personal").unwrap();
        assert_eq!(
            (c.history_id, c.email.as_deref()),
            (Some(100), Some("me@example.com"))
        );
        assert_eq!(
            events.next().await,
            Some(HubEvent::MessageReceived {
                message: "gmail:personal:m1".into(),
                account: "personal".into()
            })
        );

        // History repeats m1; only m2 is new.
        assert_eq!(m.sync().await.unwrap().new, 1);
        assert_eq!(
            Store::new(db.clone())
                .cursor("personal")
                .unwrap()
                .history_id,
            Some(110)
        );
        let stored = Store::new(db.clone())
            .get("personal", "m2")
            .unwrap()
            .unwrap();
        assert_eq!(stored.item.body.as_deref(), Some("Please review the plan."));

        let s = local_jobs::Queue::new(db.clone()).status().unwrap();
        assert_eq!(
            s.pending, 2,
            "one classify job per message, waiting for the Mac"
        );
        assert_eq!(s.kinds[0].kind, CLASSIFY);
    }

    #[tokio::test]
    async fn an_unreadable_message_does_not_hold_the_cursor_back() {
        let server = MockServer::start().await;
        let db = db();
        let (m, _) = mailbox(&server, &db).await;
        Store::new(db.clone())
            .synced("personal", None, 100)
            .unwrap();
        Mock::given(method("GET"))
            .and(path("/users/me/history"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "history": [{"messagesAdded": [
                    {"message": {"id": "bad", "labelIds": ["INBOX"]}},
                    {"message": {"id": "m2", "labelIds": ["INBOX"]}}
                ]}],
                "historyId": "110"
            })))
            .mount(&server)
            .await;
        // No id: Message::parse can't read it.
        Mock::given(method("GET"))
            .and(path("/users/me/messages/bad"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"payload": {}})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/me/messages/m2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(raw("m2")))
            .mount(&server)
            .await;
        assert_eq!(m.sync().await.unwrap().new, 1);
        let store = Store::new(db);
        assert_eq!(store.cursor("personal").unwrap().history_id, Some(110));
        assert!(store.get("personal", "m2").unwrap().is_some());
    }

    #[tokio::test]
    async fn a_too_old_cursor_reads_recent_mail_again() {
        let server = MockServer::start().await;
        let db = db();
        let (m, _) = mailbox(&server, &db).await;
        Store::new(db.clone()).synced("personal", None, 5).unwrap();
        Mock::given(method("GET"))
            .and(path("/users/me/history"))
            .respond_with(
                ResponseTemplate::new(404).set_body_json(json!({"error": {"message": "nf"}})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/me/profile"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"emailAddress": "me@example.com", "historyId": "900"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/me/messages"))
            .and(query_param("q", "{label:inbox} newer_than:7d"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&server)
            .await;
        assert_eq!(
            m.sync().await.unwrap(),
            Round {
                new: 0,
                resynced: true
            }
        );
        assert_eq!(
            Store::new(db).cursor("personal").unwrap().history_id,
            Some(900)
        );
    }

    #[tokio::test]
    async fn the_watch_is_renewed_daily() {
        let server = MockServer::start().await;
        let db = db();
        let (mut m, _) = mailbox(&server, &db).await;
        assert!(!m.renew_watch().await.unwrap(), "no topic, no watch");
        m.config.topic = Some("projects/p/topics/t".into());
        m.config.subscription = Some("projects/p/subscriptions/s".into());
        Mock::given(method("POST"))
            .and(path("/users/me/watch"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"historyId": "1", "expiration": "1763700000000"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        assert!(m.renew_watch().await.unwrap());
        assert!(
            !m.renew_watch().await.unwrap(),
            "renewed less than a day ago"
        );
    }
}
