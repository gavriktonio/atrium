//! Suggestions waiting for the user, and what became of them. Each row keeps
//! the AI's original guess next to the draft the user submitted, so accepted
//! captures can later feed the evaluation set (after anonymising).

use chrono::Utc;
use lifehub_core::api::AcceptResponse;
use lifehub_core::model::TaskDraft;
use lifehub_core::suggestion::{Suggestion, SuggestionStatus};
use lifehub_store::{Db, Migration};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        name: "suggestions/0001_init",
        sql: "CREATE TABLE suggestions (
              id TEXT PRIMARY KEY,
              client_id TEXT UNIQUE,
              status TEXT NOT NULL,
              body TEXT NOT NULL,
              guess TEXT,
              accepted_draft TEXT,
              outbox_id INTEGER REFERENCES outbox (id),
              result TEXT,
              created_at TEXT NOT NULL,
              decided_at TEXT
          );
          CREATE INDEX suggestions_status ON suggestions (status, created_at);",
    },
    // Who accepted or dismissed it: an API token's name.
    Migration {
        name: "suggestions/0002_decided_by",
        sql: "ALTER TABLE suggestions ADD COLUMN decided_by TEXT;",
    },
];

/// How the suggestion's guesses were made.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GuessMeta {
    pub provider: Option<String>,
    pub template: Option<String>,
    pub latency_ms: Option<u64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Row {
    pub suggestion: Suggestion,
    pub guess: GuessMeta,
    pub outbox_id: Option<i64>,
    pub result: Option<AcceptResponse>,
}

fn status_str(s: SuggestionStatus) -> &'static str {
    match s {
        SuggestionStatus::Pending => "pending",
        SuggestionStatus::Accepted => "accepted",
        SuggestionStatus::Dismissed => "dismissed",
    }
}

pub fn parse_status(s: &str) -> Option<SuggestionStatus> {
    Some(match s {
        "pending" => SuggestionStatus::Pending,
        "accepted" => SuggestionStatus::Accepted,
        "dismissed" => SuggestionStatus::Dismissed,
        _ => return None,
    })
}

#[derive(Clone)]
pub struct Store {
    db: Db,
}

type RawRow = (String, Option<String>, Option<i64>, Option<String>);

impl Store {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// The suggestion already made for a client's capture id, if any.
    pub fn by_client_id(&self, client_id: Uuid) -> anyhow::Result<Option<Row>> {
        self.by_key(&client_id.to_string())
    }

    /// The suggestion stored under a client key: a capture id, or an
    /// agent's `agent:<principal>:<key>`.
    fn by_key(&self, key: &str) -> anyhow::Result<Option<Row>> {
        let id: Option<String> = self
            .db
            .conn()?
            .query_row(
                "SELECT id FROM suggestions WHERE client_id = ?1",
                [key],
                |r| r.get(0),
            )
            .optional()?;
        match id {
            Some(id) => self.get(id.parse()?),
            None => Ok(None),
        }
    }

    /// Inserts a new suggestion, or returns the one already made for
    /// `client_id` (the edge app retrying a queued capture).
    pub fn insert(
        &self,
        s: &Suggestion,
        client_id: Option<Uuid>,
        guess: &GuessMeta,
    ) -> anyhow::Result<Row> {
        self.insert_keyed(s, client_id.map(|c| c.to_string()).as_deref(), guess)
    }

    /// Like [`Self::insert`], with any string key (agents' idempotency
    /// keys, namespaced by the caller so they never match a capture id).
    /// When the key already had a suggestion, that one is returned (with
    /// another id than `s`).
    pub fn insert_keyed(
        &self,
        s: &Suggestion,
        client_id: Option<&str>,
        guess: &GuessMeta,
    ) -> anyhow::Result<Row> {
        if let Some(cid) = client_id
            && let Some(row) = self.by_key(cid)?
        {
            return Ok(row);
        }
        let conn = self.db.conn()?;
        let inserted = conn.execute(
            "INSERT INTO suggestions (id, client_id, status, body, guess, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (client_id) DO NOTHING",
            params![
                s.id.to_string(),
                client_id,
                status_str(s.status),
                serde_json::to_string(s)?,
                serde_json::to_string(guess)?,
                s.created_at.to_rfc3339(),
            ],
        )?;
        drop(conn);
        if inserted == 0
            && let Some(cid) = client_id
        {
            // A concurrent request for the same capture won.
            return self
                .by_key(cid)?
                .ok_or_else(|| anyhow::anyhow!("suggestion for client id {cid} vanished"));
        }
        Ok(Row {
            suggestion: s.clone(),
            guess: guess.clone(),
            outbox_id: None,
            result: None,
        })
    }

    pub fn get(&self, id: Uuid) -> anyhow::Result<Option<Row>> {
        let conn = self.db.conn()?;
        let raw: Option<(String, RawRow)> = conn
            .query_row(
                "SELECT status, body, guess, outbox_id, result FROM suggestions WHERE id = ?1",
                [id.to_string()],
                |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))),
            )
            .optional()?;
        raw.map(|(status, raw)| decode(&status, raw)).transpose()
    }

    /// Newest first: the first `limit` suggestions with `status` that `keep`
    /// accepts (e.g. those the caller may see).
    pub fn list(
        &self,
        status: SuggestionStatus,
        limit: usize,
        keep: impl Fn(&Suggestion) -> bool,
    ) -> anyhow::Result<Vec<Suggestion>> {
        let conn = self.db.conn()?;
        let mut stmt = conn
            .prepare("SELECT body FROM suggestions WHERE status = ?1 ORDER BY created_at DESC")?;
        let mut rows = stmt.query([status_str(status)])?;
        let mut out = Vec::new();
        while out.len() < limit
            && let Some(row) = rows.next()?
        {
            let mut s: Suggestion = serde_json::from_str(&row.get::<_, String>(0)?)?;
            s.status = status;
            if keep(&s) {
                out.push(s);
            }
        }
        Ok(out)
    }

    /// Marks a pending suggestion accepted by `by` with the submitted draft
    /// and the outbox entry that writes it. Returns false if it was not
    /// pending.
    /// Marks a pending suggestion accepted with its queued write. Runs on
    /// the caller's connection, inside the transaction that queues the write
    /// ([`crate::notion::Hub::queue_with`]); `false` if it was decided
    /// meanwhile.
    pub fn accept_on(
        conn: &rusqlite::Connection,
        id: Uuid,
        draft: &TaskDraft,
        outbox_id: i64,
        by: &str,
    ) -> lifehub_store::Result<bool> {
        let n = conn.execute(
            "UPDATE suggestions SET status = 'accepted', accepted_draft = ?2, outbox_id = ?3,
                 decided_at = ?4, decided_by = ?5
             WHERE id = ?1 AND status = 'pending'",
            params![
                id.to_string(),
                serde_json::to_string(draft)?,
                outbox_id,
                Utc::now().to_rfc3339(),
                by
            ],
        )?;
        Ok(n == 1)
    }

    pub fn set_result(&self, id: Uuid, result: &AcceptResponse) -> anyhow::Result<()> {
        self.db.conn()?.execute(
            "UPDATE suggestions SET result = ?2 WHERE id = ?1",
            params![id.to_string(), serde_json::to_string(result)?],
        )?;
        Ok(())
    }

    /// Marks a pending suggestion dismissed by `by`. Returns false if it was
    /// not pending.
    pub fn dismiss(&self, id: Uuid, by: &str) -> anyhow::Result<bool> {
        let n = self.db.conn()?.execute(
            "UPDATE suggestions SET status = 'dismissed', decided_at = ?2, decided_by = ?3
             WHERE id = ?1 AND status = 'pending'",
            params![id.to_string(), Utc::now().to_rfc3339(), by],
        )?;
        Ok(n == 1)
    }

    /// Who accepted or dismissed the suggestion, if it was decided.
    #[cfg(test)]
    pub fn decided_by(&self, id: Uuid) -> anyhow::Result<Option<String>> {
        Ok(self
            .db
            .conn()?
            .query_row(
                "SELECT decided_by FROM suggestions WHERE id = ?1",
                [id.to_string()],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    /// The task URL recorded in the audit log when an outbox entry was sent.
    pub fn sent_url(&self, outbox_id: i64) -> anyhow::Result<Option<String>> {
        Ok(self.sent(outbox_id)?.and_then(|(_, url)| url))
    }

    /// The external id and URL of the task an outbox entry wrote, from the
    /// audit log.
    pub fn sent(&self, outbox_id: i64) -> anyhow::Result<Option<(Option<String>, Option<String>)>> {
        let row: Option<(Option<String>, Option<String>)> = self
            .db
            .conn()?
            .query_row(
                "SELECT target, detail FROM audit_log WHERE outbox_id = ?1
                 ORDER BY id DESC LIMIT 1",
                [outbox_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.map(|(target, detail)| {
            let url = detail
                .and_then(|d| serde_json::from_str::<serde_json::Value>(&d).ok())
                .and_then(|d| d["url"].as_str().map(str::to_owned));
            (target, url)
        }))
    }
}

fn decode(status: &str, (body, guess, outbox_id, result): RawRow) -> anyhow::Result<Row> {
    let mut suggestion: Suggestion = serde_json::from_str(&body)?;
    suggestion.status =
        parse_status(status).ok_or_else(|| anyhow::anyhow!("unknown status {status:?}"))?;
    Ok(Row {
        suggestion,
        guess: guess
            .map(|g| serde_json::from_str(&g))
            .transpose()?
            .unwrap_or_default(),
        outbox_id,
        result: result.map(|r| serde_json::from_str(&r)).transpose()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lifehub_core::suggestion::{Action, Origin};

    fn store() -> Store {
        let db = Db::open_in_memory().unwrap();
        db.migrate(lifehub_store::outbox::MIGRATIONS).unwrap();
        db.migrate(MIGRATIONS).unwrap();
        Store::new(db)
    }

    fn suggestion() -> Suggestion {
        Suggestion {
            id: Uuid::new_v4(),
            action: Action::CreateTask(TaskDraft {
                title: "t".into(),
                ..TaskDraft::default()
            }),
            origin: Origin::Agent {
                client: "test".into(),
            },
            guesses: vec![],
            status: SuggestionStatus::Pending,
            created_at: Utc::now(),
        }
    }

    #[test]
    fn same_client_id_returns_the_first_suggestion() {
        let st = store();
        let cid = Uuid::new_v4();
        let a = st
            .insert(&suggestion(), Some(cid), &GuessMeta::default())
            .unwrap();
        let b = st
            .insert(&suggestion(), Some(cid), &GuessMeta::default())
            .unwrap();
        assert_eq!(a.suggestion.id, b.suggestion.id);
        assert_eq!(
            st.list(SuggestionStatus::Pending, 10, |_| true)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn decisions_only_apply_to_pending_suggestions() {
        let st = store();
        let s = st
            .insert(&suggestion(), None, &GuessMeta::default())
            .unwrap()
            .suggestion;
        assert_eq!(st.decided_by(s.id).unwrap(), None);
        assert!(st.dismiss(s.id, "edge").unwrap());
        assert!(!st.dismiss(s.id, "hermes").unwrap());
        let row = st.get(s.id).unwrap().unwrap();
        assert_eq!(row.suggestion.status, SuggestionStatus::Dismissed);
        assert_eq!(st.decided_by(s.id).unwrap().as_deref(), Some("edge"));
        assert!(st.get(Uuid::new_v4()).unwrap().is_none());
    }
}
