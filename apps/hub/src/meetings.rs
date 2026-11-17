//! The local meeting cache: every calendar entry of every mapped Notion
//! calendar and every shown Google calendar, copied by [`crate::calendar`]
//! so reads never wait for a source (ADR 0016). The sources stay the truth;
//! this is only a cache. It also holds the connections' bookkeeping (ADR
//! 0039): what each connection sent to its calendar, with a hash of each
//! body, and the feeds' tokens. The series' occurrences are kept in
//! `series_occurrences` ([`crate::calendar`]).
//!
//! Rows are keyed by the entry's [`SourceRef`]. The columns hold what reads
//! filter on, and `event` the full canonical [`Event`] as JSON. Each write
//! stamps rows with a sequence number, so a full sync drops exactly the rows
//! it did not see ([`Cache::finish_full`]), and a sync response older than a
//! row's `updated_at` never moves it back in time.

use atrium_core::connector::EventChanges;
use atrium_core::model::{AccountId, ContainerRef, Event, EventKind, ProjectId, SourceRef};
use atrium_store::{Db, Migration};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        name: "meetings/0001_cache",
        sql: "CREATE TABLE meetings (
              connector TEXT NOT NULL,
              account TEXT NOT NULL,
              container_id TEXT NOT NULL,
              external_id TEXT NOT NULL,
              title_lower TEXT NOT NULL,
              start TEXT NOT NULL,
              end TEXT NOT NULL,
              kind TEXT,
              project TEXT,
              updated_at TEXT NOT NULL,
              event TEXT NOT NULL,
              seq INTEGER NOT NULL,
              PRIMARY KEY (connector, account, container_id, external_id)
          );
          CREATE INDEX meetings_start ON meetings (start);
          CREATE INDEX meetings_end ON meetings (end);
          CREATE INDEX meetings_container_seq ON meetings (connector, account, container_id, seq);
          CREATE TABLE meeting_seq (
              id INTEGER PRIMARY KEY CHECK (id = 1),
              value INTEGER NOT NULL
          );
          INSERT INTO meeting_seq (id, value) VALUES (1, 0);
          CREATE TABLE meeting_sync_state (
              connector TEXT NOT NULL,
              account TEXT NOT NULL,
              container_id TEXT NOT NULL,
              cursor TEXT,
              last_success_at TEXT,
              last_error TEXT,
              last_error_at TEXT,
              last_full_sync_at TEXT,
              directory TEXT,
              PRIMARY KEY (connector, account, container_id)
          );",
    },
    Migration {
        name: "meetings/0002_projection",
        sql: "CREATE TABLE projection (
              source TEXT PRIMARY KEY,
              google_id TEXT NOT NULL,
              hash TEXT NOT NULL,
              state TEXT NOT NULL CHECK (state IN ('queued', 'sent', 'failed', 'deleting')),
              outbox_id INTEGER,
              error TEXT,
              updated_at TEXT NOT NULL
          );
          CREATE TABLE projection_meta (
              id INTEGER PRIMARY KEY CHECK (id = 1),
              target TEXT,
              checked_at TEXT,
              last_error TEXT
          );
          INSERT INTO projection_meta (id) VALUES (1);",
    },
    // ADR 0039: the projection becomes the connection `config`, one of
    // many. The old tables are left as they were.
    Migration {
        name: "meetings/0003_connections",
        sql: "CREATE TABLE connection_items (
              connection TEXT NOT NULL,
              source TEXT NOT NULL,
              target_id TEXT NOT NULL,
              hash TEXT NOT NULL,
              state TEXT NOT NULL CHECK (state IN ('queued', 'sent', 'failed', 'deleting', 'excluded')),
              sent TEXT,
              outbox_id INTEGER,
              error TEXT,
              updated_at TEXT NOT NULL,
              PRIMARY KEY (connection, source)
          );
          CREATE INDEX connection_items_outbox ON connection_items (outbox_id);
          CREATE TABLE connection_meta (
              connection TEXT PRIMARY KEY,
              target TEXT,
              checked_at TEXT,
              last_error TEXT,
              inbound_at TEXT,
              started_at TEXT,
              link_hash TEXT,
              link_seen INTEGER NOT NULL DEFAULT 0
          );
          CREATE TABLE connection_feeds (
              connection TEXT PRIMARY KEY,
              token_hash TEXT NOT NULL UNIQUE,
              created_at TEXT NOT NULL
          );
          INSERT INTO connection_items (connection, source, target_id, hash, state, outbox_id, error, updated_at)
              SELECT 'config', source, google_id, hash, state, outbox_id, error, updated_at FROM projection;
          INSERT INTO connection_meta (connection, target, checked_at, last_error)
              SELECT 'config', target, checked_at, last_error FROM projection_meta WHERE target IS NOT NULL;",
    },
    Migration {
        name: "meetings/0004_series",
        sql: "CREATE TABLE series_occurrences (
              series TEXT NOT NULL,
              day TEXT NOT NULL,
              calendar TEXT NOT NULL,
              page TEXT,
              state TEXT NOT NULL CHECK (state IN ('queued', 'live', 'removed', 'kept', 'dropped')),
              base TEXT,
              outbox_id INTEGER,
              rev INTEGER NOT NULL DEFAULT 0,
              applied TEXT,
              updated_at TEXT NOT NULL,
              PRIMARY KEY (series, day)
          );
          CREATE INDEX series_occurrences_outbox ON series_occurrences (outbox_id);",
    },
];

/// Which cached entries a read returns.
#[derive(Debug, Clone, Default)]
pub struct MeetingFilter {
    /// Only these accounts. Callers enforcing token scopes pass the allowed
    /// accounts; an empty list returns nothing.
    pub accounts: Vec<AccountId>,
    /// Entries ending after this instant.
    pub ends_after: Option<DateTime<Utc>>,
    /// Entries starting before this instant.
    pub starts_before: Option<DateTime<Utc>>,
    pub containers: Vec<ContainerRef>,
    pub project: Option<ProjectId>,
    pub kind: Option<EventKind>,
    /// Case-insensitive substring of the title.
    pub text: Option<String>,
    pub limit: Option<usize>,
}

/// One calendar's sync state.
#[derive(Debug, Clone)]
pub struct SyncState {
    pub container: ContainerRef,
    pub cursor: Option<String>,
    pub last_success_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub last_error_at: Option<DateTime<Utc>>,
    pub last_full_sync_at: Option<DateTime<Utc>>,
    pub directory: Option<String>,
    pub meetings: usize,
}

/// What a connection sent for one Notion entry (ADR 0039).
#[derive(Debug, Clone, PartialEq)]
pub struct ItemRow {
    /// The connection's id (`config` for the config's projection).
    pub connection: String,
    /// The Notion entry's ref.
    pub source: String,
    /// The event's id in the target calendar.
    pub target_id: String,
    pub hash: String,
    pub state: ItemState,
    /// The fields last sent (title, times, place), the base two-way edits
    /// are compared with.
    pub sent: Option<serde_json::Value>,
    pub outbox_id: Option<i64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemState {
    Queued,
    Sent,
    Failed,
    Deleting,
    /// Deleted from this calendar by its owner: never sent again.
    Excluded,
}

impl ItemState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Sent => "sent",
            Self::Failed => "failed",
            Self::Deleting => "deleting",
            Self::Excluded => "excluded",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "sent" => Self::Sent,
            "failed" => Self::Failed,
            "deleting" => Self::Deleting,
            "excluded" => Self::Excluded,
            _ => Self::Queued,
        }
    }
}

/// A connection's own state.
#[derive(Debug, Clone, Default)]
pub struct ConnectionMeta {
    /// The target calendar's ref (Google).
    pub target: Option<String>,
    pub checked_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    /// When two-way edits were last looked for.
    pub inbound_at: Option<DateTime<Utc>>,
    /// When two-way edits were first looked for: events made in the
    /// calendar before then are not taken into Notion.
    pub started_at: Option<DateTime<Utc>>,
    /// A hash of the subscribe link last written to the row.
    pub link_hash: Option<String>,
    /// Whether the row has shown that link since.
    pub link_seen: bool,
}

/// The hash a feed token or link is kept as.
pub fn secret_hash(secret: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(secret.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Writes a connection item on `conn` (also inside an outbox transaction).
pub fn put_item_row(conn: &Connection, row: &ItemRow) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO connection_items (connection, source, target_id, hash, state, sent, outbox_id, error, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT (connection, source) DO UPDATE SET target_id = excluded.target_id,
             hash = excluded.hash, state = excluded.state, sent = excluded.sent,
             outbox_id = excluded.outbox_id, error = excluded.error, updated_at = excluded.updated_at",
        params![
            row.connection,
            row.source,
            row.target_id,
            row.hash,
            row.state.as_str(),
            row.sent.as_ref().map(serde_json::Value::to_string),
            row.outbox_id,
            row.error,
            ts(Utc::now())
        ],
    )?;
    Ok(())
}

/// The cache's write sequence at one point in time (see [`Cache::mark`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark(i64);

#[derive(Clone)]
pub struct Cache {
    db: Db,
}

pub fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn parse_ts(s: Option<String>) -> Option<DateTime<Utc>> {
    s.and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
        .map(|t| t.with_timezone(&Utc))
}

fn kind_str(k: Option<EventKind>) -> Option<String> {
    k.and_then(|k| serde_json::to_value(k).ok())
        .and_then(|v| v.as_str().map(str::to_owned))
}

fn next_seq(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row(
        "UPDATE meeting_seq SET value = value + 1 WHERE id = 1 RETURNING value",
        [],
        |r| r.get(0),
    )
}

/// Writes one entry unless the cached copy is newer. Returns whether the
/// row changed; the row's sequence number is stamped either way.
fn upsert_row(conn: &Connection, e: &Event, seq: i64) -> anyhow::Result<bool> {
    let c = &e.source.container;
    let key = params![c.connector, c.account, c.container_id, e.source.external_id];
    let current: Option<(String, String)> = conn
        .query_row(
            "SELECT event, updated_at FROM meetings
             WHERE connector = ?1 AND account = ?2 AND container_id = ?3 AND external_id = ?4",
            key,
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let json = serde_json::to_string(e)?;
    if let Some((old, updated)) = &current {
        let older = parse_ts(Some(updated.clone())).is_some_and(|u| u > e.updated_at);
        if older || *old == json {
            conn.execute(
                "UPDATE meetings SET seq = ?5
                 WHERE connector = ?1 AND account = ?2 AND container_id = ?3 AND external_id = ?4",
                params![
                    c.connector,
                    c.account,
                    c.container_id,
                    e.source.external_id,
                    seq
                ],
            )?;
            return Ok(false);
        }
    }
    conn.execute(
        "INSERT INTO meetings (connector, account, container_id, external_id, title_lower,
             start, end, kind, project, updated_at, event, seq)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT (connector, account, container_id, external_id) DO UPDATE SET
             title_lower = excluded.title_lower, start = excluded.start, end = excluded.end,
             kind = excluded.kind, project = excluded.project, updated_at = excluded.updated_at,
             event = excluded.event, seq = excluded.seq",
        params![
            c.connector,
            c.account,
            c.container_id,
            e.source.external_id,
            e.title.to_lowercase(),
            ts(e.start),
            ts(e.end),
            kind_str(e.kind),
            e.project,
            ts(e.updated_at),
            json,
            seq
        ],
    )?;
    Ok(true)
}

fn remove_row(conn: &Connection, s: &SourceRef) -> rusqlite::Result<usize> {
    let c = &s.container;
    conn.execute(
        "DELETE FROM meetings
         WHERE connector = ?1 AND account = ?2 AND container_id = ?3 AND external_id = ?4",
        params![c.connector, c.account, c.container_id, s.external_id],
    )
}

fn ensure_state(conn: &Connection, c: &ContainerRef) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT OR IGNORE INTO meeting_sync_state (connector, account, container_id)
         VALUES (?1, ?2, ?3)",
        params![c.connector, c.account, c.container_id],
    )
}

impl Cache {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// Applies one batch of a container's changes and stores its cursor.
    /// Returns how many rows changed.
    pub fn apply(
        &self,
        c: &ContainerRef,
        batch: &EventChanges,
        _mark: Mark,
    ) -> anyhow::Result<usize> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        let seq = next_seq(&tx)?;
        let mut changed = 0;
        for e in &batch.upserted {
            if e.source.container != *c {
                anyhow::bail!("an entry of {:?} in a batch for {c:?}", e.source.container);
            }
            changed += usize::from(upsert_row(&tx, e, seq)?);
        }
        for r in &batch.removed {
            changed += remove_row(&tx, r)?;
        }
        ensure_state(&tx, c)?;
        tx.execute(
            "UPDATE meeting_sync_state SET cursor = ?4
             WHERE connector = ?1 AND account = ?2 AND container_id = ?3",
            params![c.connector, c.account, c.container_id, batch.cursor],
        )?;
        tx.commit()?;
        Ok(changed)
    }

    /// Caches an entry the hub wrote.
    pub fn upsert(&self, e: &Event) -> anyhow::Result<bool> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        let seq = next_seq(&tx)?;
        let changed = upsert_row(&tx, e, seq)?;
        tx.commit()?;
        Ok(changed)
    }

    /// Drops an entry the hub deleted.
    pub fn remove(&self, s: &SourceRef) -> anyhow::Result<bool> {
        Ok(remove_row(&*self.db.conn()?, s)? > 0)
    }

    pub fn get(&self, s: &SourceRef) -> anyhow::Result<Option<Event>> {
        let c = &s.container;
        let json: Option<String> = self
            .db
            .conn()?
            .query_row(
                "SELECT event FROM meetings
                 WHERE connector = ?1 AND account = ?2 AND container_id = ?3 AND external_id = ?4",
                params![c.connector, c.account, c.container_id, s.external_id],
                |r| r.get(0),
            )
            .optional()?;
        json.map(|j| Ok(serde_json::from_str(&j)?)).transpose()
    }

    /// Matching entries, earliest start first, and whether more matched
    /// than `limit`.
    pub fn query(&self, f: &MeetingFilter) -> anyhow::Result<(Vec<Event>, bool)> {
        if f.accounts.is_empty() {
            return Ok((Vec::new(), false));
        }
        let mut sql = String::from("SELECT event FROM meetings WHERE 1 = 1");
        let mut p: Vec<SqlValue> = Vec::new();
        let marks = vec!["?"; f.accounts.len()].join(", ");
        sql.push_str(&format!(" AND account IN ({marks})"));
        p.extend(f.accounts.iter().map(|a| SqlValue::Text(a.clone())));
        if let Some(t) = f.ends_after {
            sql.push_str(" AND end > ?");
            p.push(SqlValue::Text(ts(t)));
        }
        if let Some(t) = f.starts_before {
            sql.push_str(" AND start < ?");
            p.push(SqlValue::Text(ts(t)));
        }
        if !f.containers.is_empty() {
            let any: Vec<String> = f
                .containers
                .iter()
                .map(|c| {
                    p.extend([
                        SqlValue::Text(c.connector.clone()),
                        SqlValue::Text(c.account.clone()),
                        SqlValue::Text(c.container_id.clone()),
                    ]);
                    "(connector = ? AND account = ? AND container_id = ?)".to_owned()
                })
                .collect();
            sql.push_str(&format!(" AND ({})", any.join(" OR ")));
        }
        if let Some(pr) = &f.project {
            sql.push_str(" AND project = ?");
            p.push(SqlValue::Text(pr.clone()));
        }
        if let Some(k) = kind_str(f.kind) {
            sql.push_str(" AND kind = ?");
            p.push(SqlValue::Text(k));
        }
        sql.push_str(" ORDER BY start, end, title_lower");
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(p), |r| r.get::<_, String>(0))?;
        let text = f.text.as_ref().map(|t| t.to_lowercase());
        let limit = f.limit.unwrap_or(usize::MAX);
        let mut out = Vec::new();
        let mut truncated = false;
        for row in rows {
            let e: Event = serde_json::from_str(&row?)?;
            if text
                .as_ref()
                .is_some_and(|t| !e.title.to_lowercase().contains(t))
            {
                continue;
            }
            if out.len() == limit {
                truncated = true;
                break;
            }
            out.push(e);
        }
        Ok((out, truncated))
    }

    /// The current write sequence. Rows a full sync writes afterwards are
    /// newer than the mark; [`Self::finish_full`] drops the rest.
    pub fn mark(&self) -> anyhow::Result<Mark> {
        Ok(Mark(self.db.conn()?.query_row(
            "SELECT value FROM meeting_seq WHERE id = 1",
            [],
            |r| r.get(0),
        )?))
    }

    pub fn finish_incremental(&self, c: &ContainerRef, now: DateTime<Utc>) -> anyhow::Result<()> {
        let conn = self.db.conn()?;
        ensure_state(&conn, c)?;
        conn.execute(
            "UPDATE meeting_sync_state SET last_success_at = ?4, last_error = NULL, last_error_at = NULL
             WHERE connector = ?1 AND account = ?2 AND container_id = ?3",
            params![c.connector, c.account, c.container_id, ts(now)],
        )?;
        Ok(())
    }

    /// Ends a full sync: drops the container's rows not written since
    /// `mark` and returns how many.
    pub fn finish_full(
        &self,
        c: &ContainerRef,
        mark: Mark,
        directory: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<usize> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        let gone = tx.execute(
            "DELETE FROM meetings
             WHERE connector = ?1 AND account = ?2 AND container_id = ?3 AND seq <= ?4",
            params![c.connector, c.account, c.container_id, mark.0],
        )?;
        ensure_state(&tx, c)?;
        tx.execute(
            "UPDATE meeting_sync_state SET last_success_at = ?4, last_full_sync_at = ?4,
                 last_error = NULL, last_error_at = NULL, directory = ?5
             WHERE connector = ?1 AND account = ?2 AND container_id = ?3",
            params![c.connector, c.account, c.container_id, ts(now), directory],
        )?;
        tx.commit()?;
        Ok(gone)
    }

    pub fn record_error(
        &self,
        c: &ContainerRef,
        error: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        let conn = self.db.conn()?;
        ensure_state(&conn, c)?;
        conn.execute(
            "UPDATE meeting_sync_state SET last_error = ?4, last_error_at = ?5
             WHERE connector = ?1 AND account = ?2 AND container_id = ?3",
            params![c.connector, c.account, c.container_id, error, ts(now)],
        )?;
        Ok(())
    }

    pub fn state(&self, c: &ContainerRef) -> anyhow::Result<Option<SyncState>> {
        Ok(self.states()?.into_iter().find(|s| s.container == *c))
    }

    pub fn states(&self) -> anyhow::Result<Vec<SyncState>> {
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare(
            "SELECT s.connector, s.account, s.container_id, s.cursor, s.last_success_at,
                    s.last_error, s.last_error_at, s.last_full_sync_at, s.directory,
                    (SELECT COUNT(*) FROM meetings m WHERE m.connector = s.connector
                       AND m.account = s.account AND m.container_id = s.container_id)
             FROM meeting_sync_state s ORDER BY s.connector, s.account, s.container_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(SyncState {
                container: ContainerRef {
                    connector: r.get(0)?,
                    account: r.get(1)?,
                    container_id: r.get(2)?,
                },
                cursor: r.get(3)?,
                last_success_at: parse_ts(r.get(4)?),
                last_error: r.get(5)?,
                last_error_at: parse_ts(r.get(6)?),
                last_full_sync_at: parse_ts(r.get(7)?),
                directory: r.get(8)?,
                meetings: r.get::<_, i64>(9)? as usize,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Drops the rows and sync state of `connector`'s containers that are
    /// not in `keep` (no longer mapped or shown). Returns the dropped ones.
    pub fn retain_containers(
        &self,
        connector: &str,
        keep: &[ContainerRef],
    ) -> anyhow::Result<Vec<ContainerRef>> {
        let gone: Vec<ContainerRef> = self
            .states()?
            .into_iter()
            .map(|s| s.container)
            .filter(|c| c.connector == connector && !keep.contains(c))
            .collect();
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        for c in &gone {
            let key = params![c.connector, c.account, c.container_id];
            tx.execute(
                "DELETE FROM meetings WHERE connector = ?1 AND account = ?2 AND container_id = ?3",
                key,
            )?;
            tx.execute(
                "DELETE FROM meeting_sync_state WHERE connector = ?1 AND account = ?2 AND container_id = ?3",
                key,
            )?;
        }
        tx.commit()?;
        Ok(gone)
    }

    /// The store under the cache, for the calendar jobs' own tables.
    pub fn db(&self) -> &Db {
        &self.db
    }

    // ---- Connections' bookkeeping (ADR 0039) ----

    /// A connection's items (every connection's when None).
    pub fn items(&self, connection: Option<&str>) -> anyhow::Result<Vec<ItemRow>> {
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare(
            "SELECT connection, source, target_id, hash, state, sent, outbox_id, error
             FROM connection_items WHERE ?1 IS NULL OR connection = ?1 ORDER BY connection, source",
        )?;
        let rows = stmt.query_map([connection], |r| {
            Ok(ItemRow {
                connection: r.get(0)?,
                source: r.get(1)?,
                target_id: r.get(2)?,
                hash: r.get(3)?,
                state: ItemState::parse(&r.get::<_, String>(4)?),
                sent: r
                    .get::<_, Option<String>>(5)?
                    .and_then(|s| serde_json::from_str(&s).ok()),
                outbox_id: r.get(6)?,
                error: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn put_item(&self, row: &ItemRow) -> anyhow::Result<()> {
        put_item_row(&*self.db.conn()?, row)?;
        Ok(())
    }

    /// Records the outcome of a connection write, if the row still waits
    /// for that outbox entry (a newer change may have replaced it).
    pub fn item_sent(&self, outbox_id: i64, ok: bool, error: Option<&str>) -> anyhow::Result<()> {
        let conn = self.db.conn()?;
        let state: Option<String> = conn
            .query_row(
                "SELECT state FROM connection_items WHERE outbox_id = ?1",
                [outbox_id],
                |r| r.get(0),
            )
            .optional()?;
        match (state.as_deref().map(ItemState::parse), ok) {
            (Some(ItemState::Deleting), true) => {
                conn.execute(
                    "DELETE FROM connection_items WHERE outbox_id = ?1",
                    [outbox_id],
                )?;
            }
            (Some(ItemState::Excluded), _) => {}
            (Some(_), true) => {
                conn.execute(
                    "UPDATE connection_items SET state = 'sent', error = NULL, updated_at = ?2 WHERE outbox_id = ?1",
                    params![outbox_id, ts(Utc::now())],
                )?;
            }
            (Some(_), false) => {
                conn.execute(
                    "UPDATE connection_items SET state = 'failed', error = ?2, updated_at = ?3 WHERE outbox_id = ?1",
                    params![outbox_id, error, ts(Utc::now())],
                )?;
            }
            (None, _) => {}
        }
        Ok(())
    }

    pub fn forget_item(&self, connection: &str, source: &str) -> anyhow::Result<()> {
        self.db.conn()?.execute(
            "DELETE FROM connection_items WHERE connection = ?1 AND source = ?2",
            [connection, source],
        )?;
        Ok(())
    }

    /// Marks an item deleted from its calendar by the calendar's owner.
    pub fn exclude_item(&self, connection: &str, source: &str) -> anyhow::Result<()> {
        self.db.conn()?.execute(
            "UPDATE connection_items SET state = 'excluded', outbox_id = NULL, updated_at = ?3
             WHERE connection = ?1 AND source = ?2",
            params![connection, source, ts(Utc::now())],
        )?;
        Ok(())
    }

    pub fn connection_meta(&self, connection: &str) -> anyhow::Result<ConnectionMeta> {
        Ok(self
            .db
            .conn()?
            .query_row(
                "SELECT target, checked_at, last_error, inbound_at, started_at, link_hash, link_seen
                 FROM connection_meta WHERE connection = ?1",
                [connection],
                |r| {
                    Ok(ConnectionMeta {
                        target: r.get(0)?,
                        checked_at: parse_ts(r.get(1)?),
                        last_error: r.get(2)?,
                        inbound_at: parse_ts(r.get(3)?),
                        started_at: parse_ts(r.get(4)?),
                        link_hash: r.get(5)?,
                        link_seen: r.get(6)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
    }

    /// Every connection with items or state.
    pub fn connection_ids(&self) -> anyhow::Result<Vec<String>> {
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare(
            "SELECT connection FROM connection_meta UNION SELECT connection FROM connection_items",
        )?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Sets a connection's target. A new target starts with no items: the
    /// old calendar's events are left where they are.
    pub fn set_connection_target(&self, connection: &str, target: &str) -> anyhow::Result<bool> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        let old: Option<String> = tx
            .query_row(
                "SELECT target FROM connection_meta WHERE connection = ?1",
                [connection],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let changed = old.as_deref() != Some(target);
        if changed {
            tx.execute(
                "DELETE FROM connection_items WHERE connection = ?1",
                [connection],
            )?;
            tx.execute(
                "INSERT INTO connection_meta (connection, target) VALUES (?1, ?2)
                 ON CONFLICT (connection) DO UPDATE SET target = excluded.target,
                     checked_at = NULL, last_error = NULL, inbound_at = NULL, started_at = NULL",
                [connection, target],
            )?;
        }
        tx.commit()?;
        Ok(changed && old.is_some())
    }

    pub fn set_connection_status(
        &self,
        connection: &str,
        checked_at: Option<DateTime<Utc>>,
        last_error: Option<&str>,
    ) -> anyhow::Result<()> {
        let conn = self.db.conn()?;
        conn.execute(
            "INSERT INTO connection_meta (connection) VALUES (?1) ON CONFLICT (connection) DO NOTHING",
            [connection],
        )?;
        if let Some(t) = checked_at {
            conn.execute(
                "UPDATE connection_meta SET checked_at = ?2 WHERE connection = ?1",
                [connection, &ts(t)],
            )?;
        }
        conn.execute(
            "UPDATE connection_meta SET last_error = ?2 WHERE connection = ?1",
            params![connection, last_error],
        )?;
        Ok(())
    }

    /// Records a look for two-way edits; the first one also starts the
    /// connection's two-way life.
    pub fn set_inbound_at(&self, connection: &str, at: DateTime<Utc>) -> anyhow::Result<()> {
        let conn = self.db.conn()?;
        conn.execute(
            "INSERT INTO connection_meta (connection, inbound_at, started_at) VALUES (?1, ?2, ?2)
             ON CONFLICT (connection) DO UPDATE SET inbound_at = excluded.inbound_at,
                 started_at = coalesce(connection_meta.started_at, excluded.started_at)",
            [connection, &ts(at)],
        )?;
        Ok(())
    }

    /// Records the subscribe link just queued for the row (not seen yet).
    pub fn set_link(&self, connection: &str, link: &str) -> anyhow::Result<()> {
        let conn = self.db.conn()?;
        conn.execute(
            "INSERT INTO connection_meta (connection, link_hash, link_seen) VALUES (?1, ?2, 0)
             ON CONFLICT (connection) DO UPDATE SET link_hash = excluded.link_hash, link_seen = 0",
            [connection, &secret_hash(link)],
        )?;
        Ok(())
    }

    /// The row shows the link Atrium wrote.
    pub fn set_link_seen(&self, connection: &str) -> anyhow::Result<()> {
        self.db.conn()?.execute(
            "UPDATE connection_meta SET link_seen = 1 WHERE connection = ?1",
            [connection],
        )?;
        Ok(())
    }

    /// Forgets a connection that is gone, with its items and feed.
    pub fn drop_connection(&self, connection: &str) -> anyhow::Result<()> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        for table in ["connection_items", "connection_meta", "connection_feeds"] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE connection = ?1"),
                [connection],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Whether a connection has a feed token.
    pub fn has_feed(&self, connection: &str) -> anyhow::Result<bool> {
        Ok(self
            .db
            .conn()?
            .query_row(
                "SELECT 1 FROM connection_feeds WHERE connection = ?1",
                [connection],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Gives a connection a new feed token (the old one stops working).
    /// Only its hash is kept.
    pub fn set_feed_token(&self, connection: &str, token: &str) -> anyhow::Result<()> {
        self.db.conn()?.execute(
            "INSERT INTO connection_feeds (connection, token_hash, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT (connection) DO UPDATE SET token_hash = excluded.token_hash,
                 created_at = excluded.created_at",
            [connection, &secret_hash(token), &ts(Utc::now())],
        )?;
        Ok(())
    }

    /// The connection a feed token belongs to.
    pub fn feed_connection(&self, token: &str) -> anyhow::Result<Option<String>> {
        Ok(self
            .db
            .conn()?
            .query_row(
                "SELECT connection FROM connection_feeds WHERE token_hash = ?1",
                [secret_hash(token)],
                |r| r.get(0),
            )
            .optional()?)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::Map;

    pub fn cache() -> Cache {
        let db = Db::open_in_memory().unwrap();
        db.migrate(MIGRATIONS).unwrap();
        Cache::new(db)
    }

    pub fn container(connector: &str, account: &str, id: &str) -> ContainerRef {
        ContainerRef {
            connector: connector.into(),
            account: account.into(),
            container_id: id.into(),
        }
    }

    pub fn t(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    pub fn event(c: &ContainerRef, id: &str, title: &str, start: &str, end: &str) -> Event {
        Event {
            source: SourceRef {
                container: c.clone(),
                external_id: id.into(),
            },
            title: title.into(),
            start: t(start),
            end: t(end),
            all_day: false,
            kind: Some(EventKind::Meeting),
            project: None,
            attendees: vec![],
            location: None,
            url: None,
            updated_at: t("2026-11-01T00:00:00Z"),
            series: None,
            extra: Map::new(),
        }
    }

    fn changes(upserted: Vec<Event>, removed: Vec<SourceRef>) -> EventChanges {
        EventChanges {
            upserted,
            removed,
            cursor: "c1".into(),
        }
    }

    #[test]
    fn windows_filters_and_full_syncs() {
        let cache = cache();
        let c = container("notion", "work", "cal");
        let mark = cache.mark().unwrap();
        let a = event(
            &c,
            "a",
            "Standup",
            "2026-11-12T09:00:00Z",
            "2026-11-12T09:15:00Z",
        );
        let mut b = event(
            &c,
            "b",
            "Planning",
            "2026-11-13T09:00:00Z",
            "2026-11-13T10:00:00Z",
        );
        b.project = Some("vopus".into());
        let old = event(
            &c,
            "old",
            "Old",
            "2026-10-01T09:00:00Z",
            "2026-10-01T10:00:00Z",
        );
        assert_eq!(
            cache
                .apply(&c, &changes(vec![a.clone(), b.clone(), old], vec![]), mark)
                .unwrap(),
            3
        );
        let all = |f: MeetingFilter| {
            cache
                .query(&MeetingFilter {
                    accounts: vec!["work".into()],
                    ..f
                })
                .unwrap()
        };
        let (window, _) = all(MeetingFilter {
            ends_after: Some(t("2026-11-12T00:00:00Z")),
            starts_before: Some(t("2026-11-14T00:00:00Z")),
            ..MeetingFilter::default()
        });
        let titles: Vec<_> = window.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, ["Standup", "Planning"]);
        assert_eq!(
            all(MeetingFilter {
                project: Some("vopus".into()),
                ..MeetingFilter::default()
            })
            .0
            .len(),
            1
        );
        assert_eq!(
            all(MeetingFilter {
                text: Some("STAND".into()),
                ..MeetingFilter::default()
            })
            .0
            .len(),
            1
        );
        let (one, truncated) = all(MeetingFilter {
            limit: Some(1),
            ..MeetingFilter::default()
        });
        assert!(truncated && one.len() == 1);
        assert!(
            cache.query(&MeetingFilter::default()).unwrap().0.is_empty(),
            "no accounts, nothing"
        );

        // A full sync that sees only `a` drops the rest.
        let mark = cache.mark().unwrap();
        cache.apply(&c, &changes(vec![a], vec![]), mark).unwrap();
        assert_eq!(
            cache
                .finish_full(&c, mark, "d", t("2026-11-12T00:00:00Z"))
                .unwrap(),
            2
        );
        assert_eq!(cache.states().unwrap()[0].meetings, 1);
        assert_eq!(cache.retain_containers("notion", &[]).unwrap(), [c]);
        assert!(cache.states().unwrap().is_empty());
    }

    #[test]
    fn an_older_sync_response_never_undoes_a_newer_row() {
        let cache = cache();
        let c = container("notion", "work", "cal");
        let mut newer = event(
            &c,
            "a",
            "Moved",
            "2026-11-12T10:00:00Z",
            "2026-11-12T11:00:00Z",
        );
        newer.updated_at = t("2026-11-05T00:00:00Z");
        cache.upsert(&newer).unwrap();
        let stale = event(
            &c,
            "a",
            "Before",
            "2026-11-12T09:00:00Z",
            "2026-11-12T10:00:00Z",
        );
        let mark = cache.mark().unwrap();
        assert_eq!(
            cache
                .apply(&c, &changes(vec![stale], vec![]), mark)
                .unwrap(),
            0
        );
        assert_eq!(cache.get(&newer.source).unwrap().unwrap().title, "Moved");
        // ...and the row counts as seen by a full sync.
        assert_eq!(cache.finish_full(&c, mark, "d", Utc::now()).unwrap(), 0);
    }

    #[test]
    fn connection_items_follow_their_outbox_entries() {
        let cache = cache();
        assert!(
            !cache
                .set_connection_target("config", "google:personal:cal")
                .unwrap()
        );
        let row = ItemRow {
            connection: "config".into(),
            source: "notion:work:cal:a".into(),
            target_id: "atrium1".into(),
            hash: "h1".into(),
            state: ItemState::Queued,
            sent: Some(serde_json::json!({ "title": "A" })),
            outbox_id: Some(7),
            error: None,
        };
        cache.put_item(&row).unwrap();
        cache.item_sent(7, true, None).unwrap();
        let items = cache.items(Some("config")).unwrap();
        assert_eq!(items[0].state, ItemState::Sent);
        assert_eq!(items[0].sent, row.sent);
        cache
            .put_item(&ItemRow {
                state: ItemState::Deleting,
                outbox_id: Some(8),
                ..row.clone()
            })
            .unwrap();
        cache.item_sent(7, false, Some("late")).unwrap();
        assert_eq!(
            cache.items(None).unwrap()[0].state,
            ItemState::Deleting,
            "stale outcome ignored"
        );
        cache.item_sent(8, true, None).unwrap();
        assert!(cache.items(None).unwrap().is_empty());
        // Another connection's items are its own.
        cache.put_item(&row).unwrap();
        cache
            .put_item(&ItemRow {
                connection: "row".into(),
                outbox_id: None,
                ..row.clone()
            })
            .unwrap();
        cache.exclude_item("row", &row.source).unwrap();
        assert_eq!(
            cache.items(Some("row")).unwrap()[0].state,
            ItemState::Excluded
        );
        assert!(
            cache
                .set_connection_target("config", "google:personal:other")
                .unwrap()
        );
        assert!(cache.items(Some("config")).unwrap().is_empty());
        assert_eq!(cache.items(None).unwrap().len(), 1);
        // Feeds: a token finds its connection until it is replaced.
        cache.set_feed_token("row", "t1").unwrap();
        assert_eq!(cache.feed_connection("t1").unwrap().as_deref(), Some("row"));
        cache.set_feed_token("row", "t2").unwrap();
        assert_eq!(cache.feed_connection("t1").unwrap(), None);
        cache.drop_connection("row").unwrap();
        assert_eq!(cache.feed_connection("t2").unwrap(), None);
        assert!(cache.items(None).unwrap().is_empty());
    }

    #[test]
    fn the_projection_moves_to_the_config_connection() {
        let db = Db::open_in_memory().unwrap();
        db.migrate(&MIGRATIONS[..2]).unwrap();
        db.conn()
            .unwrap()
            .execute_batch(
                "INSERT INTO projection (source, google_id, hash, state, updated_at)
                 VALUES ('notion:work:cal:a', 'atrium1', 'h', 'sent', '2026-11-01T00:00:00Z');
                 UPDATE projection_meta SET target = 'google:personal:cal';",
            )
            .unwrap();
        db.migrate(MIGRATIONS).unwrap();
        let cache = Cache::new(db);
        let items = cache.items(Some("config")).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(
            (items[0].target_id.as_str(), items[0].state),
            ("atrium1", ItemState::Sent)
        );
        assert_eq!(
            cache.connection_meta("config").unwrap().target.as_deref(),
            Some("google:personal:cal")
        );
        assert!(
            !cache
                .set_connection_target("config", "google:personal:cal")
                .unwrap()
        );
    }
}
