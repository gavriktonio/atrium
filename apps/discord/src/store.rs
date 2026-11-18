//! The bot's state in SQLite: who may DM it, which Codex session each
//! conversation continues, deletes waiting for a confirmation, and a log of
//! every run and CLI call (who asked, what the agent ran). The hub's audit
//! log records the writes themselves.

use std::path::Path;

use atrium_store::{Db, Migration};
use rusqlite::{OptionalExtension, params};

const MIGRATIONS: &[Migration] = &[Migration {
    name: "discord/0001_state",
    sql: "CREATE TABLE dm_access (
              user_id INTEGER PRIMARY KEY,
              name TEXT NOT NULL,
              status TEXT NOT NULL CHECK (status IN ('pending', 'approved', 'denied')),
              owner_asked INTEGER NOT NULL DEFAULT 0,
              requested_at TEXT NOT NULL DEFAULT (datetime('now')),
              decided_at TEXT
          );
          CREATE TABLE conversations (
              channel_id INTEGER PRIMARY KEY,
              session_id TEXT,
              started_by INTEGER NOT NULL,
              created_at TEXT NOT NULL DEFAULT (datetime('now')),
              updated_at TEXT NOT NULL DEFAULT (datetime('now'))
          );
          CREATE TABLE runs (
              id INTEGER PRIMARY KEY,
              at TEXT NOT NULL DEFAULT (datetime('now')),
              user_id INTEGER NOT NULL,
              user_name TEXT NOT NULL,
              channel_id INTEGER NOT NULL,
              status TEXT NOT NULL DEFAULT 'queued',
              error TEXT,
              input_tokens INTEGER,
              output_tokens INTEGER
          );
          CREATE INDEX runs_user_at ON runs (user_id, at);
          CREATE TABLE tool_calls (
              id INTEGER PRIMARY KEY,
              run_id INTEGER NOT NULL REFERENCES runs (id),
              args TEXT NOT NULL,
              outcome TEXT NOT NULL
          );
          CREATE TABLE deletes (
              id INTEGER PRIMARY KEY,
              run_id INTEGER NOT NULL REFERENCES runs (id),
              requester INTEGER NOT NULL,
              args TEXT NOT NULL,
              status TEXT NOT NULL DEFAULT 'waiting'
                  CHECK (status IN ('waiting', 'running', 'done', 'failed', 'cancelled')),
              result TEXT,
              created_at TEXT NOT NULL DEFAULT (datetime('now')),
              decided_by INTEGER,
              decided_at TEXT
          );",
}];

/// Whether someone may DM the bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmAccess {
    /// Never asked.
    Unknown,
    Pending,
    Approved,
    Denied,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmUser {
    pub user_id: u64,
    pub name: String,
    pub status: DmAccess,
}

/// How a run ended, for the log.
pub struct RunEnd<'a> {
    pub status: &'a str,
    pub error: Option<&'a str>,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// A delete waiting for its confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delete {
    pub requester: u64,
    pub args: Vec<String>,
}

#[derive(Clone)]
pub struct Store {
    db: Db,
}

type Result<T> = std::result::Result<T, atrium_store::StoreError>;

// Discord ids are u64 snowflakes below 2^63, so they fit SQLite's i64.
fn id(v: u64) -> i64 {
    v as i64
}

fn access(status: &str) -> DmAccess {
    match status {
        "approved" => DmAccess::Approved,
        "denied" => DmAccess::Denied,
        _ => DmAccess::Pending,
    }
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        Self::with(Db::open(path)?)
    }

    #[cfg(test)]
    pub fn in_memory() -> Self {
        Self::with(Db::open_in_memory().unwrap()).unwrap()
    }

    fn with(db: Db) -> Result<Self> {
        db.migrate(MIGRATIONS)?;
        Ok(Self { db })
    }

    pub fn dm_access(&self, user_id: u64) -> Result<DmAccess> {
        let status: Option<String> = self
            .db
            .conn()?
            .query_row(
                "SELECT status FROM dm_access WHERE user_id = ?1",
                [id(user_id)],
                |r| r.get(0),
            )
            .optional()?;
        Ok(status.as_deref().map_or(DmAccess::Unknown, access))
    }

    /// Records a request to DM the bot. True while the owner has not been
    /// asked yet, so a failed notification is tried again on the next DM.
    pub fn request_dm(&self, user_id: u64, name: &str) -> Result<bool> {
        let conn = self.db.conn()?;
        conn.execute(
            "INSERT INTO dm_access (user_id, name, status) VALUES (?1, ?2, 'pending')
             ON CONFLICT (user_id) DO NOTHING",
            params![id(user_id), name],
        )?;
        let ask: bool = conn.query_row(
            "SELECT status = 'pending' AND owner_asked = 0 FROM dm_access WHERE user_id = ?1",
            [id(user_id)],
            |r| r.get(0),
        )?;
        Ok(ask)
    }

    /// The owner got the request.
    pub fn owner_asked(&self, user_id: u64) -> Result<()> {
        self.db.conn()?.execute(
            "UPDATE dm_access SET owner_asked = 1 WHERE user_id = ?1",
            [id(user_id)],
        )?;
        Ok(())
    }

    /// The owner's decision. Creates the row when the owner decides
    /// before anyone asked (`atrium-discord dm approve`).
    pub fn decide_dm(&self, user_id: u64, name: Option<&str>, approve: bool) -> Result<()> {
        let status = if approve { "approved" } else { "denied" };
        self.db.conn()?.execute(
            "INSERT INTO dm_access (user_id, name, status, owner_asked, decided_at)
             VALUES (?1, coalesce(?2, ''), ?3, 1, datetime('now'))
             ON CONFLICT (user_id) DO UPDATE SET status = ?3, owner_asked = 1,
                 decided_at = datetime('now'), name = coalesce(?2, name)",
            params![id(user_id), name, status],
        )?;
        Ok(())
    }

    pub fn dm_users(&self) -> Result<Vec<DmUser>> {
        let conn = self.db.conn()?;
        let mut stmt =
            conn.prepare("SELECT user_id, name, status FROM dm_access ORDER BY requested_at")?;
        let rows = stmt.query_map([], |r| {
            let status: String = r.get(2)?;
            Ok(DmUser {
                user_id: r.get::<_, i64>(0)? as u64,
                name: r.get(1)?,
                status: access(&status),
            })
        })?;
        rows.collect::<std::result::Result<_, _>>()
            .map_err(Into::into)
    }

    /// Whether the bot follows this channel (a thread it started or was
    /// asked in, or a DM), and the Codex session to continue there.
    pub fn conversation(&self, channel_id: u64) -> Result<Option<Option<String>>> {
        self.db
            .conn()?
            .query_row(
                "SELECT session_id FROM conversations WHERE channel_id = ?1",
                [id(channel_id)],
                |r| r.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn start_conversation(&self, channel_id: u64, started_by: u64) -> Result<()> {
        self.db.conn()?.execute(
            "INSERT INTO conversations (channel_id, started_by) VALUES (?1, ?2)
             ON CONFLICT (channel_id) DO NOTHING",
            params![id(channel_id), id(started_by)],
        )?;
        Ok(())
    }

    /// Sets the session to continue, or clears it.
    pub fn set_session(&self, channel_id: u64, session_id: Option<&str>) -> Result<()> {
        self.db.conn()?.execute(
            "UPDATE conversations SET session_id = ?2, updated_at = datetime('now')
             WHERE channel_id = ?1",
            params![id(channel_id), session_id],
        )?;
        Ok(())
    }

    /// Admits a message: records its run, unless the person already has
    /// `limit` runs in the last hour (queued ones count). The check and the
    /// insert are one transaction, so a burst cannot pass the limit.
    pub fn admit(
        &self,
        user_id: u64,
        user_name: &str,
        channel_id: u64,
        limit: Option<u32>,
    ) -> Result<Option<i64>> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        if let Some(limit) = limit {
            let n: u32 = tx.query_row(
                "SELECT count(*) FROM runs WHERE user_id = ?1 AND at > datetime('now', '-1 hour')",
                [id(user_id)],
                |r| r.get(0),
            )?;
            if n >= limit {
                return Ok(None);
            }
        }
        tx.execute(
            "INSERT INTO runs (user_id, user_name, channel_id) VALUES (?1, ?2, ?3)",
            params![id(user_id), user_name, id(channel_id)],
        )?;
        let run = tx.last_insert_rowid();
        tx.commit()?;
        Ok(Some(run))
    }

    pub fn tool_call(&self, run_id: i64, args: &[String], outcome: &str) -> Result<()> {
        self.db.conn()?.execute(
            "INSERT INTO tool_calls (run_id, args, outcome) VALUES (?1, ?2, ?3)",
            params![run_id, serde_json::to_string(args)?, outcome],
        )?;
        Ok(())
    }

    pub fn end_run(&self, run_id: i64, end: RunEnd<'_>) -> Result<()> {
        self.db.conn()?.execute(
            "UPDATE runs SET status = ?2, error = ?3, input_tokens = ?4, output_tokens = ?5
             WHERE id = ?1",
            params![
                run_id,
                end.status,
                end.error,
                end.input_tokens as i64,
                end.output_tokens as i64
            ],
        )?;
        Ok(())
    }

    /// Records a delete the agent asked for; it waits for a confirmation.
    pub fn add_delete(&self, run_id: i64, requester: u64, args: &[String]) -> Result<i64> {
        let conn = self.db.conn()?;
        conn.execute(
            "INSERT INTO deletes (run_id, requester, args) VALUES (?1, ?2, ?3)",
            params![run_id, id(requester), serde_json::to_string(args)?],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// A waiting delete, if it still waits.
    pub fn waiting_delete(&self, delete_id: i64) -> Result<Option<Delete>> {
        let row: Option<(i64, String)> = self
            .db
            .conn()?
            .query_row(
                "SELECT requester, args FROM deletes WHERE id = ?1 AND status = 'waiting'",
                [delete_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        row.map(|(requester, args)| {
            Ok(Delete {
                requester: requester as u64,
                args: serde_json::from_str(&args)?,
            })
        })
        .transpose()
    }

    /// Moves a waiting delete on (`running` or `cancelled`). False when it
    /// was no longer waiting, so a second click does nothing.
    pub fn claim_delete(&self, delete_id: i64, status: &str, by: u64) -> Result<bool> {
        let n = self.db.conn()?.execute(
            "UPDATE deletes SET status = ?2, decided_by = ?3, decided_at = datetime('now')
             WHERE id = ?1 AND status = 'waiting'",
            params![delete_id, status, id(by)],
        )?;
        Ok(n == 1)
    }

    pub fn finish_delete(&self, delete_id: i64, ok: bool, result: &str) -> Result<()> {
        self.db.conn()?.execute(
            "UPDATE deletes SET status = ?2, result = ?3 WHERE id = ?1",
            params![delete_id, if ok { "done" } else { "failed" }, result],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_owner_is_asked_until_the_request_reaches_them() {
        let s = Store::in_memory();
        assert_eq!(s.dm_access(7).unwrap(), DmAccess::Unknown);
        assert!(s.request_dm(7, "ivan").unwrap());
        assert!(
            s.request_dm(7, "ivan").unwrap(),
            "not delivered yet: ask again"
        );
        s.owner_asked(7).unwrap();
        assert!(!s.request_dm(7, "ivan").unwrap());
        assert_eq!(s.dm_access(7).unwrap(), DmAccess::Pending);
        s.decide_dm(7, None, true).unwrap();
        assert_eq!(s.dm_access(7).unwrap(), DmAccess::Approved);
        s.decide_dm(7, None, false).unwrap();
        assert_eq!(s.dm_access(7).unwrap(), DmAccess::Denied);
        assert!(
            !s.request_dm(7, "ivan").unwrap(),
            "a denial is not asked again"
        );
        s.decide_dm(9, Some("sam"), true).unwrap();
        let users = s.dm_users().unwrap();
        assert_eq!(users.len(), 2);
        assert_eq!(users[0].name, "ivan");
        assert_eq!(users[1].status, DmAccess::Approved);
    }

    #[test]
    fn conversations_keep_their_session() {
        let s = Store::in_memory();
        assert_eq!(s.conversation(1).unwrap(), None);
        s.start_conversation(1, 7).unwrap();
        assert_eq!(s.conversation(1).unwrap(), Some(None));
        s.set_session(1, Some("abc")).unwrap();
        s.start_conversation(1, 8).unwrap();
        assert_eq!(s.conversation(1).unwrap(), Some(Some("abc".into())));
        s.set_session(1, None).unwrap();
        assert_eq!(s.conversation(1).unwrap(), Some(None));
    }

    #[test]
    fn admission_reserves_the_hourly_quota() {
        let s = Store::in_memory();
        let a = s.admit(7, "ivan", 1, Some(2)).unwrap().unwrap();
        s.tool_call(a, &["today".into()], "ran").unwrap();
        s.end_run(
            a,
            RunEnd {
                status: "ok",
                error: None,
                input_tokens: 10,
                output_tokens: 2,
            },
        )
        .unwrap();
        assert!(s.admit(7, "ivan", 1, Some(2)).unwrap().is_some(), "queued");
        assert!(s.admit(7, "ivan", 1, Some(2)).unwrap().is_none(), "over");
        assert!(s.admit(7, "ivan", 1, None).unwrap().is_some(), "no limit");
        assert!(s.admit(8, "sam", 1, Some(2)).unwrap().is_some());
    }

    #[test]
    fn a_delete_is_confirmed_once() {
        let s = Store::in_memory();
        let run = s.admit(7, "ivan", 1, None).unwrap().unwrap();
        let args = vec!["tasks".to_string(), "delete".into(), "VOP-1".into()];
        let d = s.add_delete(run, 7, &args).unwrap();
        assert_eq!(
            s.waiting_delete(d).unwrap(),
            Some(Delete {
                requester: 7,
                args: args.clone()
            })
        );
        assert!(s.claim_delete(d, "running", 7).unwrap());
        assert!(!s.claim_delete(d, "running", 7).unwrap(), "second click");
        assert_eq!(s.waiting_delete(d).unwrap(), None);
        s.finish_delete(d, true, "deleted").unwrap();
        let other = s.add_delete(run, 7, &args).unwrap();
        assert!(s.claim_delete(other, "cancelled", 7).unwrap());
        assert_eq!(s.waiting_delete(other).unwrap(), None);
    }

    #[test]
    fn large_discord_ids_round_trip() {
        let s = Store::in_memory();
        let big = 1_300_000_000_000_000_000u64;
        s.decide_dm(big, Some("x"), true).unwrap();
        assert_eq!(s.dm_access(big).unwrap(), DmAccess::Approved);
        assert_eq!(s.dm_users().unwrap()[0].user_id, big);
    }
}
