//! Email the hub read from a mailbox (M8), and each mailbox's cursor.
//! Messages are stored whole for the classifier and the Inbox's source
//! pane; after the account's retention window the body is dropped and
//! the metadata stays. Nothing here is ever written back to the mailbox.

use std::collections::BTreeMap;

use atrium_core::api::{MessageAddress, MessageItem, MessageList, MessageListQuery};
use atrium_google::gmail;
use atrium_store::{Db, Migration};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

pub const MIGRATIONS: &[Migration] = &[Migration {
    name: "messages/0001_init",
    sql: "CREATE TABLE messages (
              account TEXT NOT NULL,
              id TEXT NOT NULL,
              source TEXT NOT NULL,
              thread_id TEXT NOT NULL,
              received_at TEXT NOT NULL,
              sender TEXT,
              sender_name TEXT,
              recipients TEXT NOT NULL,
              subject TEXT NOT NULL,
              snippet TEXT NOT NULL,
              labels TEXT NOT NULL,
              headers TEXT NOT NULL,
              attachments TEXT NOT NULL,
              body TEXT,
              body_dropped_at TEXT,
              created_at TEXT NOT NULL,
              PRIMARY KEY (account, id)
          );
          CREATE INDEX messages_received ON messages (received_at);
          CREATE TABLE message_cursors (
              account TEXT PRIMARY KEY,
              email TEXT,
              history_id INTEGER,
              watch_expires_at TEXT,
              watched_at TEXT,
              last_sync_at TEXT,
              last_error TEXT,
              last_error_at TEXT
          );",
}];

/// The connector name in message refs.
pub const GMAIL: &str = "gmail";

/// `gmail:<account>:<id>`.
pub fn message_ref(account: &str, id: &str) -> String {
    format!("{GMAIL}:{account}:{id}")
}

/// The account and id of a [`message_ref`].
pub fn parse_message_ref(r: &str) -> Option<(&str, &str)> {
    let rest = r.strip_prefix(GMAIL)?.strip_prefix(':')?;
    let (account, id) = rest.split_once(':')?;
    (!account.is_empty() && !id.is_empty() && !id.contains(':')).then_some((account, id))
}

fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn parse_ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).map_or(DateTime::UNIX_EPOCH, |t| t.with_timezone(&Utc))
}

#[derive(Default, Serialize, Deserialize)]
struct Recipients {
    #[serde(default)]
    to: Vec<MessageAddress>,
    #[serde(default)]
    cc: Vec<MessageAddress>,
}

fn addr(a: &gmail::Address) -> MessageAddress {
    MessageAddress {
        name: a.name.clone(),
        email: a.email.clone(),
    }
}

/// A stored message with what the classifier reads besides the item: its
/// headers (bulk-mail markers).
#[derive(Debug, Clone)]
pub struct Stored {
    pub item: MessageItem,
    pub headers: BTreeMap<String, String>,
}

/// A mailbox's sync state.
#[derive(Debug, Clone, Default)]
pub struct Cursor {
    pub email: Option<String>,
    pub history_id: Option<u64>,
    pub watch_expires_at: Option<DateTime<Utc>>,
    pub watched_at: Option<DateTime<Utc>>,
    pub last_sync_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub last_error_at: Option<DateTime<Utc>>,
}

#[derive(Clone)]
pub struct Store {
    db: Db,
}

const COLUMNS: &str = "account, id, source, thread_id, received_at, sender, sender_name, \
                       recipients, subject, snippet, labels, headers, attachments, body, body_dropped_at";

fn row(r: &Row) -> rusqlite::Result<Stored> {
    let json = |i: usize| -> rusqlite::Result<String> { r.get(i) };
    let account: String = r.get(0)?;
    let id: String = r.get(1)?;
    let recipients: Recipients = serde_json::from_str(&json(7)?).unwrap_or_default();
    let sender: Option<String> = r.get(5)?;
    Ok(Stored {
        item: MessageItem {
            message_ref: message_ref(&account, &id),
            account,
            source: r.get(2)?,
            thread_id: r.get(3)?,
            received_at: parse_ts(&r.get::<_, String>(4)?),
            from: sender.map(|email| MessageAddress {
                name: r.get(6).ok().flatten(),
                email,
            }),
            to: recipients.to,
            cc: recipients.cc,
            subject: r.get(8)?,
            snippet: r.get(9)?,
            labels: serde_json::from_str(&json(10)?).unwrap_or_default(),
            attachments: serde_json::from_str(&json(12)?).unwrap_or_default(),
            body: r.get(13)?,
            body_dropped: r.get::<_, Option<String>>(14)?.is_some(),
        },
        headers: serde_json::from_str(&json(11)?).unwrap_or_default(),
    })
}

impl Store {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    pub fn has(&self, account: &str, id: &str) -> anyhow::Result<bool> {
        Ok(self.db.conn()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE account = ?1 AND id = ?2)",
            params![account, id],
            |r| r.get(0),
        )?)
    }

    /// Stores a message read from Gmail; answers false if it was there.
    pub fn insert(&self, account: &str, m: &gmail::Message) -> anyhow::Result<bool> {
        let recipients = Recipients {
            to: m.to.iter().map(addr).collect(),
            cc: m.cc.iter().map(addr).collect(),
        };
        let n = self.db.conn()?.execute(
            "INSERT INTO messages (account, id, source, thread_id, received_at, sender,
                 sender_name, recipients, subject, snippet, labels, headers, attachments,
                 body, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
             ON CONFLICT (account, id) DO NOTHING",
            params![
                account,
                m.id,
                GMAIL,
                m.thread_id,
                ts(m.received_at),
                m.from.as_ref().map(|a| a.email.as_str()),
                m.from.as_ref().and_then(|a| a.name.as_deref()),
                serde_json::to_string(&recipients)?,
                m.subject,
                m.snippet,
                serde_json::to_string(&m.labels)?,
                serde_json::to_string(&m.headers)?,
                serde_json::to_string(&m.attachments)?,
                m.body,
                ts(Utc::now()),
            ],
        )?;
        Ok(n > 0)
    }

    pub fn get(&self, account: &str, id: &str) -> anyhow::Result<Option<Stored>> {
        Ok(self
            .db
            .conn()?
            .query_row(
                &format!("SELECT {COLUMNS} FROM messages WHERE account = ?1 AND id = ?2"),
                params![account, id],
                row,
            )
            .optional()?)
    }

    /// Accounts with stored messages.
    pub fn accounts(&self) -> anyhow::Result<Vec<String>> {
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare("SELECT DISTINCT account FROM messages ORDER BY account")?;
        let out = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(out)
    }

    /// Newest first, without bodies, among `accounts`.
    pub fn list(&self, q: &MessageListQuery, accounts: &[String]) -> anyhow::Result<MessageList> {
        let limit = q.limit.unwrap_or(50).clamp(1, 500);
        let text = q.text.as_deref().map(|t| format!("%{}%", t.to_lowercase()));
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM messages
             WHERE account IN (SELECT value FROM json_each(?1))
               AND (?2 IS NULL OR account = ?2)
               AND (?3 IS NULL OR received_at < ?3)
               AND (?4 IS NULL OR lower(subject) LIKE ?4 OR lower(coalesce(sender, '')) LIKE ?4
                    OR lower(coalesce(sender_name, '')) LIKE ?4 OR lower(snippet) LIKE ?4)
             ORDER BY received_at DESC LIMIT ?5"
        ))?;
        let mut messages: Vec<MessageItem> = stmt
            .query_map(
                params![
                    serde_json::to_string(accounts)?,
                    q.account,
                    q.before.map(ts),
                    text,
                    limit as i64 + 1
                ],
                row,
            )?
            .map(|r| {
                r.map(|mut s| {
                    s.item.body = None;
                    s.item
                })
            })
            .collect::<rusqlite::Result<_>>()?;
        let truncated = messages.len() > limit;
        messages.truncate(limit);
        Ok(MessageList {
            messages,
            truncated,
        })
    }

    /// Drops the bodies of `account`'s messages received before `before`.
    pub fn drop_bodies(&self, account: &str, before: DateTime<Utc>) -> anyhow::Result<usize> {
        Ok(self.db.conn()?.execute(
            "UPDATE messages SET body = NULL, body_dropped_at = ?3
             WHERE account = ?1 AND received_at < ?2 AND body_dropped_at IS NULL",
            params![account, ts(before), ts(Utc::now())],
        )?)
    }

    pub fn cursor(&self, account: &str) -> anyhow::Result<Cursor> {
        let opt = |s: Option<String>| s.as_deref().map(parse_ts);
        Ok(self
            .db
            .conn()?
            .query_row(
                "SELECT email, history_id, watch_expires_at, watched_at, last_sync_at,
                     last_error, last_error_at
                 FROM message_cursors WHERE account = ?1",
                [account],
                |r| {
                    Ok(Cursor {
                        email: r.get(0)?,
                        history_id: r.get::<_, Option<i64>>(1)?.map(|h| h as u64),
                        watch_expires_at: opt(r.get(2)?),
                        watched_at: opt(r.get(3)?),
                        last_sync_at: opt(r.get(4)?),
                        last_error: r.get(5)?,
                        last_error_at: opt(r.get(6)?),
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
    }

    fn ensure_cursor(&self, conn: &rusqlite::Connection, account: &str) -> anyhow::Result<()> {
        conn.execute(
            "INSERT INTO message_cursors (account) VALUES (?1) ON CONFLICT DO NOTHING",
            [account],
        )?;
        Ok(())
    }

    /// Records a finished sync: the next history id, and the mailbox's address.
    pub fn synced(
        &self,
        account: &str,
        email: Option<&str>,
        history_id: u64,
    ) -> anyhow::Result<()> {
        let conn = self.db.conn()?;
        self.ensure_cursor(&conn, account)?;
        conn.execute(
            "UPDATE message_cursors SET history_id = ?2, email = coalesce(?3, email),
                 last_sync_at = ?4, last_error = NULL, last_error_at = NULL
             WHERE account = ?1",
            params![account, history_id as i64, email, ts(Utc::now())],
        )?;
        Ok(())
    }

    pub fn watched(&self, account: &str, expires_at: DateTime<Utc>) -> anyhow::Result<()> {
        let conn = self.db.conn()?;
        self.ensure_cursor(&conn, account)?;
        conn.execute(
            "UPDATE message_cursors SET watch_expires_at = ?2, watched_at = ?3 WHERE account = ?1",
            params![account, ts(expires_at), ts(Utc::now())],
        )?;
        Ok(())
    }

    pub fn failed(&self, account: &str, error: &str) -> anyhow::Result<()> {
        let conn = self.db.conn()?;
        self.ensure_cursor(&conn, account)?;
        conn.execute(
            "UPDATE message_cursors SET last_error = ?2, last_error_at = ?3 WHERE account = ?1",
            params![account, error, ts(Utc::now())],
        )?;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn message(id: &str, at: DateTime<Utc>) -> gmail::Message {
        gmail::Message {
            id: id.into(),
            thread_id: format!("t-{id}"),
            history_id: Some(1),
            labels: vec!["INBOX".into()],
            received_at: at,
            from: Some(gmail::Address {
                name: Some("Ada Lovelace".into()),
                email: "ada@example.org".into(),
            }),
            to: vec![gmail::Address {
                name: None,
                email: "me@example.com".into(),
            }],
            cc: vec![],
            subject: format!("Subject {id}"),
            snippet: "Can you send the draft".into(),
            body: "Can you send the draft by Friday?".into(),
            headers: BTreeMap::from([("list-id".to_owned(), "<news.example.org>".to_owned())]),
            attachments: vec![],
        }
    }

    fn store() -> Store {
        let db = Db::open_in_memory().unwrap();
        db.migrate(MIGRATIONS).unwrap();
        Store::new(db)
    }

    #[test]
    fn refs_round_trip() {
        let r = message_ref("personal", "18c0ffee");
        assert_eq!(r, "gmail:personal:18c0ffee");
        assert_eq!(parse_message_ref(&r), Some(("personal", "18c0ffee")));
        for bad in [
            "",
            "gmail:",
            "gmail:a",
            "gmail::x",
            "imap:a:b",
            "gmail:a:b:c",
        ] {
            assert_eq!(parse_message_ref(bad), None, "{bad}");
        }
    }

    #[test]
    fn stores_lists_and_drops_bodies() {
        let s = store();
        let now = Utc::now();
        assert!(
            s.insert("personal", &message("a", now - chrono::Duration::days(100)))
                .unwrap()
        );
        assert!(!s.insert("personal", &message("a", now)).unwrap(), "once");
        s.insert("personal", &message("b", now)).unwrap();
        s.insert("other", &message("c", now)).unwrap();

        let got = s.get("personal", "b").unwrap().unwrap();
        assert_eq!(got.item.message_ref, "gmail:personal:b");
        assert_eq!(
            got.item.from.as_ref().unwrap().name.as_deref(),
            Some("Ada Lovelace")
        );
        assert_eq!(got.item.to[0].email, "me@example.com");
        assert_eq!(
            got.item.body.as_deref(),
            Some("Can you send the draft by Friday?")
        );
        assert_eq!(got.headers["list-id"], "<news.example.org>");

        let all = ["personal".to_owned()];
        let l = s.list(&MessageListQuery::default(), &all).unwrap();
        assert_eq!(
            l.messages
                .iter()
                .map(|m| m.message_ref.as_str())
                .collect::<Vec<_>>(),
            ["gmail:personal:b", "gmail:personal:a"],
            "newest first, only readable accounts"
        );
        assert!(
            l.messages.iter().all(|m| m.body.is_none()),
            "no bodies in lists"
        );
        let q = MessageListQuery {
            text: Some("ADA".into()),
            limit: Some(1),
            ..Default::default()
        };
        let l = s.list(&q, &all).unwrap();
        assert_eq!((l.messages.len(), l.truncated), (1, true));

        assert_eq!(
            s.drop_bodies("personal", now - chrono::Duration::days(90))
                .unwrap(),
            1
        );
        let old = s.get("personal", "a").unwrap().unwrap().item;
        assert!(old.body.is_none() && old.body_dropped);
        assert_eq!(old.subject, "Subject a", "metadata stays");
        assert_eq!(s.accounts().unwrap(), ["other", "personal"]);
    }

    #[test]
    fn cursors_keep_the_history_id_and_errors() {
        let s = store();
        assert!(s.cursor("personal").unwrap().history_id.is_none());
        s.failed("personal", "boom").unwrap();
        assert_eq!(
            s.cursor("personal").unwrap().last_error.as_deref(),
            Some("boom")
        );
        s.synced("personal", Some("me@example.com"), 42).unwrap();
        let c = s.cursor("personal").unwrap();
        assert_eq!(c.history_id, Some(42));
        assert_eq!(c.email.as_deref(), Some("me@example.com"));
        assert!(c.last_error.is_none());
        let exp = Utc::now() + chrono::Duration::days(7);
        s.watched("personal", exp).unwrap();
        let c = s.cursor("personal").unwrap();
        assert_eq!(c.history_id, Some(42), "watching keeps the cursor");
        assert!(c.watched_at.is_some());
    }
}
