//! Inbox items and what became of them (ADR 0030). Each row keeps the AI's
//! original guess next to the action the user accepted, so accepted items
//! can later feed the evaluation set (after anonymising). Also the Skipped
//! log: email the classifier found nothing to do in.

use atrium_core::api::AcceptResponse;
use atrium_core::inbox::{
    InboxItem, ItemFeedback, ItemHandoff, ItemKind, ItemState, MeetingNote, NoteSteps,
    SkipEmailRequest, SkippedEmail,
};
use atrium_core::suggestion::{Action, FieldGuess, Origin};
use atrium_store::{Db, Migration};
use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, Row as SqlRow, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        name: "inbox/0001_init",
        sql: "CREATE TABLE inbox_items (
              id TEXT PRIMARY KEY,
              client_key TEXT UNIQUE,
              kind TEXT NOT NULL,
              state TEXT NOT NULL,
              source_key TEXT NOT NULL,
              body TEXT NOT NULL,
              guess TEXT,
              snoozed_until TEXT,
              steps TEXT,
              handoff TEXT,
              returned TEXT,
              accepted TEXT,
              outbox_id INTEGER REFERENCES outbox (id),
              result TEXT,
              added_by TEXT NOT NULL,
              decided_by TEXT,
              created_at TEXT NOT NULL,
              decided_at TEXT
          );
          CREATE INDEX inbox_items_state ON inbox_items (state, created_at);
          CREATE TABLE inbox_skipped (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              account TEXT NOT NULL,
              message_id TEXT NOT NULL,
              thread_id TEXT,
              sender TEXT,
              subject TEXT,
              reason TEXT NOT NULL,
              received_at TEXT,
              created_at TEXT NOT NULL,
              promoted TEXT,
              UNIQUE (account, message_id)
          );",
    },
    // Every suggestion becomes an item with the same id. The suggestions
    // table stays, read-only, until the `suggestions.*` aliases go.
    Migration {
        name: "inbox/0002_from_suggestions",
        sql: "INSERT INTO inbox_items (id, client_key, kind, state, source_key, body, guess,
                  accepted, outbox_id, result, added_by, decided_by, created_at, decided_at)
              SELECT id, client_id, 'suggestion',
                  CASE status WHEN 'pending' THEN 'ready' WHEN 'accepted' THEN 'done'
                      ELSE 'dismissed' END,
                  CASE json_extract(body, '$.origin.kind')
                      WHEN 'agent' THEN 'agent:' || json_extract(body, '$.origin.client')
                      ELSE json_extract(body, '$.origin.kind') || ':' || id END,
                  json_object(
                      'title', coalesce(json_extract(body, '$.action.title'), ''),
                      'action', json(json_extract(body, '$.action')),
                      'source', json(json_extract(body, '$.origin')),
                      'guesses', json(coalesce(json_extract(body, '$.guesses'), '[]'))),
                  guess,
                  CASE WHEN accepted_draft IS NULL THEN NULL
                      ELSE json_patch(accepted_draft, '{\"action\":\"create_task\"}') END,
                  outbox_id, result,
                  CASE json_extract(body, '$.origin.kind')
                      WHEN 'agent' THEN json_extract(body, '$.origin.client')
                      ELSE 'capture' END,
                  decided_by, created_at, decided_at
              FROM suggestions;",
    },
    // Why the user dismissed an item (ADR 0034).
    Migration {
        name: "inbox/0003_feedback",
        sql: "ALTER TABLE inbox_items ADD COLUMN feedback TEXT;",
    },
];

/// How a suggestion's guesses were made.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GuessMeta {
    pub provider: Option<String>,
    pub template: Option<String>,
    pub latency_ms: Option<u64>,
    pub error: Option<String>,
}

/// What an item is, as kept in `body`.
#[derive(Serialize, Deserialize)]
struct Content {
    title: String,
    #[serde(default)]
    action: Option<Action>,
    #[serde(default)]
    note: Option<MeetingNote>,
    source: Origin,
    #[serde(default)]
    guesses: Vec<FieldGuess>,
}

#[derive(Debug, Clone)]
pub struct Row {
    pub item: InboxItem,
    pub guess: GuessMeta,
    pub outbox_id: Option<i64>,
}

/// Which items [`Store::list`] returns.
#[derive(Debug, Clone)]
pub struct Filter {
    pub states: Vec<ItemState>,
    pub kind: Option<ItemKind>,
    pub source_key: Option<String>,
    /// Leave out items snoozed at `now`.
    pub hide_snoozed: bool,
    pub now: DateTime<Utc>,
}

#[derive(Clone)]
pub struct Store {
    db: Db,
}

const COLUMNS: &str = "id, kind, state, source_key, body, guess, snoozed_until, steps, handoff,
    returned, outbox_id, result, added_by, decided_by, created_at, decided_at, feedback";

fn kind_str(k: ItemKind) -> &'static str {
    match k {
        ItemKind::Suggestion => "suggestion",
        ItemKind::MeetingNote => "meeting_note",
    }
}

fn parse_kind(s: &str) -> anyhow::Result<ItemKind> {
    match s {
        "suggestion" => Ok(ItemKind::Suggestion),
        "meeting_note" => Ok(ItemKind::MeetingNote),
        _ => anyhow::bail!("unknown item kind {s:?}"),
    }
}

fn json<T: Serialize>(v: &Option<T>) -> anyhow::Result<Option<String>> {
    v.as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(Into::into)
}

fn time(s: Option<String>) -> anyhow::Result<Option<DateTime<Utc>>> {
    s.map(|s| Ok(DateTime::parse_from_rfc3339(&s)?.with_timezone(&Utc)))
        .transpose()
}

fn parse<T: for<'de> Deserialize<'de>>(s: Option<String>) -> anyhow::Result<Option<T>> {
    s.map(|s| serde_json::from_str(&s))
        .transpose()
        .map_err(Into::into)
}

/// One row of `inbox_items`, in [`COLUMNS`] order.
struct RawItem {
    id: String,
    kind: String,
    state: String,
    source_key: String,
    body: String,
    guess: Option<String>,
    snoozed_until: Option<String>,
    steps: Option<String>,
    handoff: Option<String>,
    returned: Option<String>,
    outbox_id: Option<i64>,
    result: Option<String>,
    added_by: String,
    decided_by: Option<String>,
    created_at: String,
    decided_at: Option<String>,
    feedback: Option<String>,
}

fn read_row(r: &SqlRow) -> rusqlite::Result<RawItem> {
    Ok(RawItem {
        id: r.get(0)?,
        kind: r.get(1)?,
        state: r.get(2)?,
        source_key: r.get(3)?,
        body: r.get(4)?,
        guess: r.get(5)?,
        snoozed_until: r.get(6)?,
        steps: r.get(7)?,
        handoff: r.get(8)?,
        returned: r.get(9)?,
        outbox_id: r.get(10)?,
        result: r.get(11)?,
        added_by: r.get(12)?,
        decided_by: r.get(13)?,
        created_at: r.get(14)?,
        decided_at: r.get(15)?,
        feedback: r.get(16)?,
    })
}

fn decode(r: RawItem) -> anyhow::Result<Row> {
    let content: Content = serde_json::from_str(&r.body)?;
    let item = InboxItem {
        id: r.id.parse()?,
        kind: parse_kind(&r.kind)?,
        title: content.title,
        action: content.action,
        note: content.note,
        source: content.source,
        source_key: r.source_key,
        guesses: content.guesses,
        state: ItemState::parse(&r.state)
            .ok_or_else(|| anyhow::anyhow!("unknown item state {:?}", r.state))?,
        snoozed_until: time(r.snoozed_until)?,
        steps: parse(r.steps)?,
        handoff: parse(r.handoff)?,
        returned: r.returned,
        account: None,
        added_by: r.added_by,
        created_at: time(Some(r.created_at))?.unwrap_or_default(),
        decided_at: time(r.decided_at)?,
        decided_by: r.decided_by,
        result: parse(r.result)?,
        feedback: parse(r.feedback)?,
    };
    Ok(Row {
        item,
        guess: parse(r.guess)?.unwrap_or_default(),
        outbox_id: r.outbox_id,
    })
}

impl Store {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// The item stored under a client key: a capture id, or an adder's
    /// `agent:<principal>:<key>`.
    pub fn by_key(&self, key: &str) -> anyhow::Result<Option<Row>> {
        let id: Option<String> = self
            .db
            .conn()?
            .query_row(
                "SELECT id FROM inbox_items WHERE client_key = ?1",
                [key],
                |r| r.get(0),
            )
            .optional()?;
        match id {
            Some(id) => self.get(id.parse()?),
            None => Ok(None),
        }
    }

    /// Inserts a new item, or returns the one already stored under
    /// `client_key` (a retried capture or add). Then the returned item has
    /// another id than `item`.
    pub fn insert(
        &self,
        item: &InboxItem,
        client_key: Option<&str>,
        guess: &GuessMeta,
    ) -> anyhow::Result<Row> {
        if let Some(key) = client_key
            && let Some(row) = self.by_key(key)?
        {
            return Ok(row);
        }
        let content = Content {
            title: item.title.clone(),
            action: item.action.clone(),
            note: item.note.clone(),
            source: item.source.clone(),
            guesses: item.guesses.clone(),
        };
        let conn = self.db.conn()?;
        let inserted = conn.execute(
            "INSERT INTO inbox_items (id, client_key, kind, state, source_key, body, guess,
                 snoozed_until, steps, added_by, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT (client_key) DO NOTHING",
            params![
                item.id.to_string(),
                client_key,
                kind_str(item.kind),
                item.state.as_str(),
                item.source_key,
                serde_json::to_string(&content)?,
                serde_json::to_string(guess)?,
                item.snoozed_until.map(|t| t.to_rfc3339()),
                json(&item.steps)?,
                item.added_by,
                item.created_at.to_rfc3339(),
            ],
        )?;
        drop(conn);
        if inserted == 0
            && let Some(key) = client_key
        {
            // A concurrent request with the same key won.
            return self
                .by_key(key)?
                .ok_or_else(|| anyhow::anyhow!("inbox item for key {key} vanished"));
        }
        Ok(Row {
            item: item.clone(),
            guess: guess.clone(),
            outbox_id: None,
        })
    }

    pub fn get(&self, id: Uuid) -> anyhow::Result<Option<Row>> {
        let conn = self.db.conn()?;
        let raw = conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM inbox_items WHERE id = ?1"),
                [id.to_string()],
                read_row,
            )
            .optional()?;
        raw.map(decode).transpose()
    }

    /// Newest first: the first `limit` items `filter` and `keep` accept
    /// (e.g. those the caller may see).
    pub fn list(
        &self,
        filter: &Filter,
        limit: usize,
        keep: impl Fn(&InboxItem) -> bool,
    ) -> anyhow::Result<Vec<InboxItem>> {
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM inbox_items ORDER BY created_at DESC, id"
        ))?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while out.len() < limit
            && let Some(row) = rows.next()?
        {
            let item = decode(read_row(row)?)?.item;
            let wanted = filter.states.contains(&item.state)
                && filter.kind.is_none_or(|k| k == item.kind)
                && filter
                    .source_key
                    .as_ref()
                    .is_none_or(|k| *k == item.source_key)
                && !(filter.hide_snoozed && item.is_snoozed(filter.now));
            if wanted && keep(&item) {
                out.push(item);
            }
        }
        Ok(out)
    }

    /// Moves an item from one of `from` to `to` as `by`; false if it was in
    /// none of them. Done and dismissed record who decided and when.
    pub fn transition(
        &self,
        id: Uuid,
        from: &[ItemState],
        to: ItemState,
        by: &str,
    ) -> anyhow::Result<bool> {
        let conn = self.db.conn()?;
        Ok(Self::transition_on(&conn, id, from, to, by)?)
    }

    /// [`Self::transition`] on the caller's connection, inside its
    /// transaction.
    pub fn transition_on(
        conn: &rusqlite::Connection,
        id: Uuid,
        from: &[ItemState],
        to: ItemState,
        by: &str,
    ) -> atrium_store::Result<bool> {
        let decided = matches!(to, ItemState::Done | ItemState::Dismissed);
        let from: Vec<&str> = from.iter().map(|s| s.as_str()).collect();
        let n = conn.execute(
            "UPDATE inbox_items SET state = ?2,
                 decided_at = CASE WHEN ?3 THEN ?4 ELSE decided_at END,
                 decided_by = CASE WHEN ?3 THEN ?5 ELSE decided_by END
             WHERE id = ?1 AND state IN (SELECT value FROM json_each(?6))",
            params![
                id.to_string(),
                to.as_str(),
                decided,
                Utc::now().to_rfc3339(),
                by,
                serde_json::to_string(&from)?,
            ],
        )?;
        Ok(n == 1)
    }

    /// Marks an item done with the action that was written and the outbox
    /// entry that writes it, on the caller's connection (inside the
    /// transaction that queues the write); false if it was not in `from`.
    pub fn accept_on(
        conn: &rusqlite::Connection,
        id: Uuid,
        from: &[ItemState],
        accepted: &Action,
        outbox_id: i64,
        by: &str,
    ) -> atrium_store::Result<bool> {
        if !Self::transition_on(conn, id, from, ItemState::Done, by)? {
            return Ok(false);
        }
        conn.execute(
            "UPDATE inbox_items SET accepted = ?2, outbox_id = ?3 WHERE id = ?1",
            params![id.to_string(), serde_json::to_string(accepted)?, outbox_id],
        )?;
        Ok(true)
    }

    /// Records the write of an item already marked done.
    pub fn set_written(
        &self,
        id: Uuid,
        accepted: &Action,
        outbox_id: i64,
        result: &AcceptResponse,
    ) -> anyhow::Result<()> {
        self.db.conn()?.execute(
            "UPDATE inbox_items SET accepted = ?2, outbox_id = ?3, result = ?4 WHERE id = ?1",
            params![
                id.to_string(),
                serde_json::to_string(accepted)?,
                outbox_id,
                serde_json::to_string(result)?
            ],
        )?;
        Ok(())
    }

    /// Puts an item marked done back, when its write was refused before it
    /// was queued.
    pub fn undo_done(&self, id: Uuid, to: ItemState) -> anyhow::Result<()> {
        self.db.conn()?.execute(
            "UPDATE inbox_items SET state = ?2, decided_at = NULL, decided_by = NULL
             WHERE id = ?1 AND state = 'done' AND outbox_id IS NULL",
            params![id.to_string(), to.as_str()],
        )?;
        Ok(())
    }

    pub fn set_result(&self, id: Uuid, result: &AcceptResponse) -> anyhow::Result<()> {
        self.db.conn()?.execute(
            "UPDATE inbox_items SET result = ?2 WHERE id = ?1",
            params![id.to_string(), serde_json::to_string(result)?],
        )?;
        Ok(())
    }

    /// Records why the user turned an item down, replacing what was said
    /// before (None clears it); false if there is no such item.
    pub fn set_feedback(&self, id: Uuid, feedback: Option<&ItemFeedback>) -> anyhow::Result<bool> {
        let n = self.db.conn()?.execute(
            "UPDATE inbox_items SET feedback = ?2 WHERE id = ?1",
            params![id.to_string(), json(&feedback)?],
        )?;
        Ok(n == 1)
    }

    /// Snoozes a ready item until `until` (None: back now); false if it is
    /// not ready.
    pub fn snooze(&self, id: Uuid, until: Option<DateTime<Utc>>) -> anyhow::Result<bool> {
        let n = self.db.conn()?.execute(
            "UPDATE inbox_items SET snoozed_until = ?2 WHERE id = ?1 AND state = 'ready'",
            params![id.to_string(), until.map(|t| t.to_rfc3339())],
        )?;
        Ok(n == 1)
    }

    /// Hands a ready item off; false if it is not ready. A suggestion
    /// leaves the Inbox; a meeting note stays, being processed, unless an
    /// agent is processing it already. A note processed before is
    /// processed again, and a done one comes back to the Inbox for it.
    pub fn hand_off(&self, id: Uuid, h: &ItemHandoff) -> anyhow::Result<bool> {
        let n = self.db.conn()?.execute(
            "UPDATE inbox_items SET state = 'processing', handoff = ?2, returned = NULL,
                 snoozed_until = NULL
             WHERE id = ?1 AND state = 'ready' AND kind = 'suggestion'",
            params![id.to_string(), serde_json::to_string(h)?],
        )?;
        if n == 1 {
            return Ok(true);
        }
        let started = self.edit_note(id, |item| {
            let steps = item.steps.get_or_insert_with(NoteSteps::default);
            if !matches!(item.state, ItemState::Ready | ItemState::Done)
                || steps.processing_since.is_some()
            {
                return false;
            }
            steps.processing_since = Some(h.at);
            item.state = ItemState::Ready;
            item.handoff = Some(h.clone());
            item.returned = None;
            item.snoozed_until = None;
            true
        })?;
        Ok(started.is_some_and(|(done, _)| done))
    }

    /// Gives a handed-off item back to the Inbox; false if it is not being
    /// processed. A note being processed stops being processed, and is
    /// done again if it was pushed and processed before.
    pub fn give_back(&self, id: Uuid, reason: &str) -> anyhow::Result<bool> {
        let n = self.db.conn()?.execute(
            "UPDATE inbox_items SET state = 'ready', returned = ?2
             WHERE id = ?1 AND state = 'processing'",
            params![id.to_string(), reason],
        )?;
        if n == 1 {
            return Ok(true);
        }
        let stopped = self.edit_note(id, |item| {
            let Some(steps) = item.steps.as_mut().filter(|s| s.processing_since.is_some()) else {
                return false;
            };
            if item.state != ItemState::Ready {
                return false;
            }
            steps.processing_since = None;
            if steps.pushed_at.is_some() && steps.processed_at.is_some() {
                item.state = ItemState::Done;
            }
            item.returned = Some(reason.to_owned());
            true
        })?;
        Ok(stopped.is_some_and(|(done, _)| done))
    }

    /// Changes a meeting note and its steps in one transaction: `edit`
    /// gets the item (title, note, state, steps, handoff, returned), and returns
    /// false to leave it as it was. None if it is not a meeting note.
    pub fn edit_note(
        &self,
        id: Uuid,
        edit: impl FnOnce(&mut InboxItem) -> bool,
    ) -> anyhow::Result<Option<(bool, Row)>> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let raw = tx
            .query_row(
                &format!("SELECT {COLUMNS} FROM inbox_items WHERE id = ?1"),
                [id.to_string()],
                read_row,
            )
            .optional()?;
        let Some(row) = raw.map(decode).transpose()? else {
            return Ok(None);
        };
        if row.item.kind != ItemKind::MeetingNote {
            return Ok(None);
        }
        let mut item = row.item.clone();
        if !edit(&mut item) {
            return Ok(Some((false, row)));
        }
        let content = Content {
            title: item.title.clone(),
            action: None,
            note: item.note.clone(),
            source: item.source.clone(),
            guesses: item.guesses.clone(),
        };
        tx.execute(
            "UPDATE inbox_items SET body = ?2, steps = ?3, handoff = ?4, returned = ?5,
                 snoozed_until = ?6, state = ?7
             WHERE id = ?1",
            params![
                id.to_string(),
                serde_json::to_string(&content)?,
                json(&item.steps)?,
                json(&item.handoff)?,
                item.returned,
                item.snoozed_until.map(|t| t.to_rfc3339()),
                item.state.as_str(),
            ],
        )?;
        tx.commit()?;
        Ok(Some((
            true,
            Row {
                item,
                guess: row.guess,
                outbox_id: row.outbox_id,
            },
        )))
    }

    /// How many suggestions with `source_key` were added at `since` or
    /// later: what processing a note made.
    pub fn made_since(&self, source_key: &str, since: DateTime<Utc>) -> anyhow::Result<u32> {
        let n: i64 = self.db.conn()?.query_row(
            "SELECT count(*) FROM inbox_items
             WHERE source_key = ?1 AND kind = 'suggestion' AND created_at >= ?2",
            params![source_key, since.to_rfc3339()],
            |r| r.get(0),
        )?;
        Ok(u32::try_from(n).unwrap_or(u32::MAX))
    }

    /// Ready items whose snooze ended in `(after, until]`.
    pub fn woken(
        &self,
        after: DateTime<Utc>,
        until: DateTime<Utc>,
    ) -> anyhow::Result<Vec<InboxItem>> {
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM inbox_items
             WHERE state = 'ready' AND snoozed_until > ?1 AND snoozed_until <= ?2"
        ))?;
        let rows = stmt.query_map([after.to_rfc3339(), until.to_rfc3339()], read_row)?;
        rows.map(|r| Ok(decode(r?)?.item)).collect()
    }

    /// Who decided the item, if it was decided.
    #[cfg(test)]
    pub fn decided_by(&self, id: Uuid) -> anyhow::Result<Option<String>> {
        Ok(self.get(id)?.and_then(|r| r.item.decided_by))
    }

    /// The task URL recorded in the audit log when an outbox entry was sent.
    pub fn sent_url(&self, outbox_id: i64) -> anyhow::Result<Option<String>> {
        Ok(self.sent(outbox_id)?.and_then(|(_, url)| url))
    }

    /// The external id and URL of what an outbox entry wrote, from the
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

    // ---- The Skipped log ----

    /// Adds a skipped email, or returns the one already logged for it.
    pub fn skip(&self, req: &SkipEmailRequest) -> anyhow::Result<SkippedEmail> {
        let conn = self.db.conn()?;
        conn.execute(
            "INSERT INTO inbox_skipped (account, message_id, thread_id, sender, subject, reason,
                 received_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (account, message_id) DO NOTHING",
            params![
                req.account,
                req.message_id,
                req.thread_id,
                req.from,
                req.subject,
                req.reason,
                req.received_at.map(|t| t.to_rfc3339()),
                Utc::now().to_rfc3339(),
            ],
        )?;
        let id: i64 = conn.query_row(
            "SELECT id FROM inbox_skipped WHERE account = ?1 AND message_id = ?2",
            params![req.account, req.message_id],
            |r| r.get(0),
        )?;
        drop(conn);
        self.skipped_one(id)?
            .ok_or_else(|| anyhow::anyhow!("skipped email {id} vanished"))
    }

    pub fn skipped_one(&self, id: i64) -> anyhow::Result<Option<SkippedEmail>> {
        let conn = self.db.conn()?;
        conn.query_row(
            "SELECT id, account, message_id, thread_id, sender, subject, reason, received_at,
                 created_at, promoted
             FROM inbox_skipped WHERE id = ?1",
            [id],
            skipped_row,
        )
        .optional()?
        .map(decode_skipped)
        .transpose()
    }

    /// Newest first, at most `limit`, logged after `since`.
    pub fn skipped(&self, since: DateTime<Utc>, limit: usize) -> anyhow::Result<Vec<SkippedEmail>> {
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, account, message_id, thread_id, sender, subject, reason, received_at,
                 created_at, promoted
             FROM inbox_skipped WHERE created_at > ?1 ORDER BY created_at DESC, id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![since.to_rfc3339(), limit as i64], skipped_row)?;
        rows.map(|r| decode_skipped(r?)).collect()
    }

    /// Records the item made from a skipped email; false if it was promoted
    /// already.
    pub fn promoted(&self, id: i64, item: Uuid) -> anyhow::Result<bool> {
        let n = self.db.conn()?.execute(
            "UPDATE inbox_skipped SET promoted = ?2 WHERE id = ?1 AND promoted IS NULL",
            params![id, item.to_string()],
        )?;
        Ok(n == 1)
    }

    /// Drops skipped emails logged before `before`; returns how many.
    pub fn forget_skipped(&self, before: DateTime<Utc>) -> anyhow::Result<usize> {
        Ok(self.db.conn()?.execute(
            "DELETE FROM inbox_skipped WHERE created_at < ?1",
            [before.to_rfc3339()],
        )?)
    }
}

type SkippedRaw = (
    i64,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    Option<String>,
    String,
    Option<String>,
);

fn skipped_row(r: &SqlRow) -> rusqlite::Result<SkippedRaw> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
        r.get(8)?,
        r.get(9)?,
    ))
}

fn decode_skipped(
    (id, account, message_id, thread_id, from, subject, reason, received, created, promoted): SkippedRaw,
) -> anyhow::Result<SkippedEmail> {
    Ok(SkippedEmail {
        id,
        account,
        message_id,
        thread_id,
        from,
        subject,
        reason,
        received_at: time(received)?,
        created_at: time(Some(created))?.unwrap_or_default(),
        promoted: promoted.map(|p| p.parse()).transpose()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use atrium_core::model::TaskDraft;

    fn store() -> Store {
        let db = Db::open_in_memory().unwrap();
        db.migrate(atrium_store::outbox::MIGRATIONS).unwrap();
        db.migrate(crate::suggestions::MIGRATIONS).unwrap();
        db.migrate(MIGRATIONS).unwrap();
        Store::new(db)
    }

    fn item() -> InboxItem {
        InboxItem {
            id: Uuid::new_v4(),
            kind: ItemKind::Suggestion,
            title: "t".into(),
            action: Some(Action::CreateTask(TaskDraft {
                title: "t".into(),
                ..TaskDraft::default()
            })),
            note: None,
            source: Origin::Agent {
                client: "test".into(),
            },
            source_key: "agent:test".into(),
            guesses: vec![],
            state: ItemState::Ready,
            snoozed_until: None,
            steps: None,
            handoff: None,
            returned: None,
            account: None,
            added_by: "test".into(),
            created_at: Utc::now(),
            decided_at: None,
            decided_by: None,
            result: None,
            feedback: None,
        }
    }

    fn ready(now: DateTime<Utc>) -> Filter {
        Filter {
            states: vec![ItemState::Ready],
            kind: None,
            source_key: None,
            hide_snoozed: false,
            now,
        }
    }

    #[test]
    fn the_same_key_returns_the_first_item() {
        let st = store();
        let a = st
            .insert(&item(), Some("k"), &GuessMeta::default())
            .unwrap();
        let b = st
            .insert(&item(), Some("k"), &GuessMeta::default())
            .unwrap();
        assert_eq!(a.item.id, b.item.id);
        assert_eq!(st.list(&ready(Utc::now()), 10, |_| true).unwrap().len(), 1);
    }

    #[test]
    fn transitions_only_apply_from_the_states_named() {
        let st = store();
        let id = st
            .insert(&item(), None, &GuessMeta::default())
            .unwrap()
            .item
            .id;
        assert!(
            st.transition(id, &[ItemState::Ready], ItemState::Dismissed, "edge")
                .unwrap()
        );
        assert!(
            !st.transition(id, &[ItemState::Ready], ItemState::Done, "hermes")
                .unwrap()
        );
        let row = st.get(id).unwrap().unwrap();
        assert_eq!(row.item.state, ItemState::Dismissed);
        assert_eq!(row.item.decided_by.as_deref(), Some("edge"));
        assert!(row.item.decided_at.is_some());
        assert!(st.get(Uuid::new_v4()).unwrap().is_none());
    }

    #[test]
    fn snoozed_items_can_be_left_out_and_wake_up() {
        let st = store();
        let now = Utc::now();
        let id = st
            .insert(&item(), None, &GuessMeta::default())
            .unwrap()
            .item
            .id;
        let until = now + chrono::Duration::hours(1);
        assert!(st.snooze(id, Some(until)).unwrap());
        let mut f = ready(now);
        assert_eq!(st.list(&f, 10, |_| true).unwrap().len(), 1);
        f.hide_snoozed = true;
        assert!(st.list(&f, 10, |_| true).unwrap().is_empty());
        assert!(st.woken(now, now).unwrap().is_empty());
        let woke = st.woken(now, until).unwrap();
        assert_eq!(woke.len(), 1);
        assert_eq!(woke[0].snoozed_until, Some(until));
    }

    #[test]
    fn a_handed_off_item_can_be_given_back() {
        let st = store();
        let id = st
            .insert(&item(), None, &GuessMeta::default())
            .unwrap()
            .item
            .id;
        let h = ItemHandoff {
            comment: "due Monday".into(),
            thread_id: None,
            link: None,
            machine: None,
            model: None,
            by: "edge".into(),
            at: Utc::now(),
        };
        assert!(st.hand_off(id, &h).unwrap());
        assert!(!st.hand_off(id, &h).unwrap());
        assert_eq!(
            st.get(id).unwrap().unwrap().item.state,
            ItemState::Processing
        );
        assert!(st.give_back(id, "no such task").unwrap());
        let row = st.get(id).unwrap().unwrap();
        assert_eq!(row.item.state, ItemState::Ready);
        assert_eq!(row.item.returned.as_deref(), Some("no such task"));
        assert_eq!(row.item.handoff.unwrap().comment, "due Monday");
    }

    #[test]
    fn suggestions_are_copied_in() {
        let db = Db::open_in_memory().unwrap();
        db.migrate(atrium_store::outbox::MIGRATIONS).unwrap();
        db.migrate(crate::suggestions::MIGRATIONS).unwrap();
        let body = serde_json::json!({
            "id": "0b3f0000-0000-4000-8000-000000000001",
            "action": { "action": "create_task", "title": "Profile the cache", "target": null,
                        "status": null, "priority": null, "due": null, "project": "pixengine",
                        "assignees": [], "body": null, "source_link": null },
            "origin": { "kind": "agent", "client": "hermes" },
            "guesses": [],
            "status": "pending",
            "created_at": "2026-11-10T09:00:00Z"
        });
        db.conn()
            .unwrap()
            .execute(
                "INSERT INTO suggestions (id, client_id, status, body, created_at)
                 VALUES ('0b3f0000-0000-4000-8000-000000000001', 'agent:hermes:k', 'pending', ?1,
                         '2026-11-10T09:00:00Z')",
                [body.to_string()],
            )
            .unwrap();
        db.migrate(MIGRATIONS).unwrap();
        let st = Store::new(db);
        let row = st.by_key("agent:hermes:k").unwrap().unwrap();
        assert_eq!(row.item.title, "Profile the cache");
        assert_eq!(row.item.state, ItemState::Ready);
        assert_eq!(row.item.source_key, "agent:hermes");
        assert_eq!(row.item.added_by, "hermes");
        let Some(Action::CreateTask(d)) = &row.item.action else {
            panic!("{:?}", row.item.action);
        };
        assert_eq!(d.project.as_deref(), Some("pixengine"));
    }

    #[test]
    fn skipped_email_is_logged_once_and_promoted_once() {
        let st = store();
        let req = SkipEmailRequest {
            account: "personal".into(),
            message_id: "m1".into(),
            reason: "newsletter".into(),
            subject: Some("Ten bulbs".into()),
            ..SkipEmailRequest::default()
        };
        let a = st.skip(&req).unwrap();
        let b = st.skip(&req).unwrap();
        assert_eq!(a.id, b.id);
        let since = Utc::now() - chrono::Duration::days(1);
        assert_eq!(st.skipped(since, 10).unwrap().len(), 1);
        let item = Uuid::new_v4();
        assert!(st.promoted(a.id, item).unwrap());
        assert!(!st.promoted(a.id, Uuid::new_v4()).unwrap());
        assert_eq!(st.skipped_one(a.id).unwrap().unwrap().promoted, Some(item));
    }
}
