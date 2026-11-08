//! Outbox: the single write path to external systems (Notion, Google, email).
//!
//! A write is enqueued with an idempotency key, so enqueueing the same intent
//! twice is a no-op. A worker claims due entries with a lease, performs the
//! write, then calls [`Outbox::complete`] (which records the audit row in the
//! same transaction) or [`Outbox::fail`] (which schedules a retry with
//! exponential backoff, or gives up). Entries whose lease expires, e.g.
//! because the hub crashed mid-write, become claimable again, so connectors
//! must make writes idempotent on their side too (for example by checking
//! for an existing object before creating one).

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{OptionalExtension, Row, TransactionBehavior, params};

use crate::audit::{self, AuditRecord};
use crate::{Db, Migration, Result, StoreError};

/// Migrations for the audit log and the outbox. Apply with [`Db::migrate`].
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        name: "hub/0001_audit_log",
        sql: "CREATE TABLE audit_log (
              id INTEGER PRIMARY KEY,
              at TEXT NOT NULL DEFAULT (datetime('now')),
              connector TEXT NOT NULL,
              action TEXT NOT NULL,
              target TEXT,
              detail TEXT
          );",
    },
    Migration {
        name: "hub/0002_outbox",
        sql: "CREATE TABLE outbox (
              id INTEGER PRIMARY KEY,
              idempotency_key TEXT NOT NULL UNIQUE,
              connector TEXT NOT NULL,
              action TEXT NOT NULL,
              payload TEXT NOT NULL,
              status TEXT NOT NULL DEFAULT 'pending'
                  CHECK (status IN ('pending', 'in_flight', 'done', 'failed')),
              attempts INTEGER NOT NULL DEFAULT 0,
              next_attempt_at INTEGER NOT NULL,
              claimed_until INTEGER,
              last_error TEXT,
              created_at TEXT NOT NULL DEFAULT (datetime('now')),
              updated_at TEXT NOT NULL DEFAULT (datetime('now'))
          );
          CREATE INDEX outbox_due ON outbox (status, next_attempt_at);
          ALTER TABLE audit_log ADD COLUMN outbox_id INTEGER REFERENCES outbox (id);",
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Waiting for `next_attempt_at`.
    Pending,
    /// Claimed by a worker until `claimed_until`.
    InFlight,
    Done,
    /// Gave up: permanent error or out of attempts.
    Failed,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InFlight => "in_flight",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    fn parse(s: &str) -> rusqlite::Result<Self> {
        Ok(match s {
            "pending" => Self::Pending,
            "in_flight" => Self::InFlight,
            "done" => Self::Done,
            "failed" => Self::Failed,
            other => {
                return Err(rusqlite::Error::InvalidColumnType(
                    0,
                    format!("unknown outbox status {other}"),
                    rusqlite::types::Type::Text,
                ));
            }
        })
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A write to enqueue.
#[derive(Debug, Clone, Copy)]
pub struct NewEntry<'a> {
    /// Stable for one intent, e.g. `capture:<capture id>:create_task`.
    pub idempotency_key: &'a str,
    /// Connector and account, e.g. `notion:work`.
    pub connector: &'a str,
    /// e.g. `task.create`.
    pub action: &'a str,
    pub payload: &'a serde_json::Value,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub id: i64,
    pub idempotency_key: String,
    pub connector: String,
    pub action: String,
    pub payload: serde_json::Value,
    pub status: Status,
    /// Attempts started so far, including the current one while in flight.
    pub attempts: u32,
    /// Unix seconds.
    pub next_attempt_at: i64,
    pub last_error: Option<String>,
}

const ENTRY_COLUMNS: &str = "id, idempotency_key, connector, action, payload, status, attempts, next_attempt_at, last_error";

impl Entry {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<(Self, String)> {
        Ok((
            Self {
                id: row.get(0)?,
                idempotency_key: row.get(1)?,
                connector: row.get(2)?,
                action: row.get(3)?,
                payload: serde_json::Value::Null,
                status: Status::parse(&row.get::<_, String>(5)?)?,
                attempts: row.get(6)?,
                next_attempt_at: row.get(7)?,
                last_error: row.get(8)?,
            },
            row.get(4)?,
        ))
    }

    fn with_payload((mut entry, payload): (Self, String)) -> Result<Self> {
        entry.payload = serde_json::from_str(&payload)?;
        Ok(entry)
    }
}

/// Result of [`Outbox::enqueue`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enqueued {
    New(i64),
    /// An entry with this idempotency key already existed; nothing was added.
    Existing(i64),
}

impl Enqueued {
    pub fn id(self) -> i64 {
        match self {
            Self::New(id) | Self::Existing(id) => id,
        }
    }
}

/// How to handle a failed attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retry {
    /// Retry with exponential backoff, up to [`RetryPolicy::max_attempts`].
    Backoff,
    /// Retry after a delay the remote asked for (e.g. HTTP 429 `Retry-After`).
    After(Duration),
    /// Permanent error: do not retry.
    Never,
}

#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 8,
            base_delay: Duration::from_secs(30),
            max_delay: Duration::from_secs(3600),
        }
    }
}

impl RetryPolicy {
    /// Delay before the next attempt, after `attempts` failed ones.
    pub fn backoff(&self, attempts: u32) -> Duration {
        let factor = 2u32.saturating_pow(attempts.saturating_sub(1));
        self.base_delay.saturating_mul(factor).min(self.max_delay)
    }
}

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Clone)]
pub struct Outbox {
    db: Db,
    retry: RetryPolicy,
    clock: Clock,
}

fn system_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn secs(d: Duration) -> i64 {
    i64::try_from(d.as_secs()).unwrap_or(i64::MAX)
}

impl Outbox {
    pub fn new(db: Db) -> Self {
        Self {
            db,
            retry: RetryPolicy::default(),
            clock: Arc::new(system_now),
        }
    }

    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// Replaces the clock (unix seconds), for tests.
    pub fn with_clock(mut self, clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    /// Adds a write, due now. Idempotent on `idempotency_key`.
    pub fn enqueue(&self, entry: &NewEntry<'_>) -> Result<Enqueued> {
        let payload = serde_json::to_string(entry.payload)?;
        let conn = self.db.conn()?;
        let inserted = conn.execute(
            "INSERT INTO outbox (idempotency_key, connector, action, payload, next_attempt_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (idempotency_key) DO NOTHING",
            params![
                entry.idempotency_key,
                entry.connector,
                entry.action,
                payload,
                self.now()
            ],
        )?;
        if inserted == 1 {
            return Ok(Enqueued::New(conn.last_insert_rowid()));
        }
        let id = conn.query_row(
            "SELECT id FROM outbox WHERE idempotency_key = ?1",
            [entry.idempotency_key],
            |row| row.get(0),
        )?;
        Ok(Enqueued::Existing(id))
    }

    /// Claims up to `limit` due entries (optionally for one connector) for
    /// `lease`, oldest first, and counts an attempt for each. Entries whose
    /// previous lease expired are claimable again; those already out of
    /// attempts are marked failed instead.
    pub fn claim(
        &self,
        connector: Option<&str>,
        limit: usize,
        lease: Duration,
    ) -> Result<Vec<Entry>> {
        let now = self.now();
        let mut conn = self.db.conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE outbox
             SET status = 'failed', claimed_until = NULL,
                 last_error = coalesce(last_error, 'lease expired'), updated_at = datetime('now')
             WHERE status = 'in_flight' AND claimed_until <= ?1 AND attempts >= ?2
               AND (?3 IS NULL OR connector = ?3)",
            params![now, self.retry.max_attempts, connector],
        )?;
        let mut entries = {
            let mut stmt = tx.prepare(&format!(
                "UPDATE outbox
                 SET status = 'in_flight', attempts = attempts + 1,
                     claimed_until = ?1 + ?2, updated_at = datetime('now')
                 WHERE id IN (
                     SELECT id FROM outbox
                     WHERE ((status = 'pending' AND next_attempt_at <= ?1)
                            OR (status = 'in_flight' AND claimed_until <= ?1))
                       AND (?3 IS NULL OR connector = ?3)
                     ORDER BY next_attempt_at, id
                     LIMIT ?4)
                 RETURNING {ENTRY_COLUMNS}"
            ))?;
            let rows = stmt.query_map(
                params![now, secs(lease), connector, limit as i64],
                Entry::from_row,
            )?;
            rows.map(|row| Entry::with_payload(row?))
                .collect::<Result<Vec<_>>>()?
        };
        tx.commit()?;
        entries.sort_by_key(|e| (e.next_attempt_at, e.id));
        Ok(entries)
    }

    /// Marks a claimed entry done and records the write in the audit log,
    /// atomically.
    pub fn complete(&self, id: i64, audit: &AuditRecord<'_>) -> Result<()> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        let updated = tx.execute(
            "UPDATE outbox
             SET status = 'done', claimed_until = NULL, updated_at = datetime('now')
             WHERE id = ?1 AND status = 'in_flight'",
            [id],
        )?;
        if updated == 0 {
            return Err(StoreError::NotClaimed(id));
        }
        audit::record(&tx, audit, Some(id))?;
        tx.commit()?;
        Ok(())
    }

    /// Records a failed attempt on a claimed entry and returns its new status:
    /// [`Status::Pending`] if it will be retried, [`Status::Failed`] if not.
    pub fn fail(&self, id: i64, error: &str, retry: Retry) -> Result<Status> {
        let now = self.now();
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        let attempts: Option<u32> = tx
            .query_row(
                "SELECT attempts FROM outbox WHERE id = ?1 AND status = 'in_flight'",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        let attempts = attempts.ok_or(StoreError::NotClaimed(id))?;
        let delay = match retry {
            _ if attempts >= self.retry.max_attempts => None,
            Retry::Never => None,
            Retry::Backoff => Some(self.retry.backoff(attempts)),
            Retry::After(d) => Some(d),
        };
        let (status, next) = match delay {
            Some(d) => (Status::Pending, now.saturating_add(secs(d))),
            None => (Status::Failed, now),
        };
        tx.execute(
            "UPDATE outbox
             SET status = ?2, next_attempt_at = ?3, claimed_until = NULL,
                 last_error = ?4, updated_at = datetime('now')
             WHERE id = ?1",
            params![id, status.as_str(), next, error],
        )?;
        tx.commit()?;
        Ok(status)
    }

    pub fn get(&self, id: i64) -> Result<Option<Entry>> {
        let conn = self.db.conn()?;
        conn.query_row(
            &format!("SELECT {ENTRY_COLUMNS} FROM outbox WHERE id = ?1"),
            [id],
            Entry::from_row,
        )
        .optional()?
        .map(Entry::with_payload)
        .transpose()
    }

    /// Number of entries per status, for health and metrics.
    pub fn counts(&self) -> Result<Vec<(Status, i64)>> {
        let conn = self.db.conn()?;
        let mut stmt =
            conn.prepare("SELECT status, COUNT(*) FROM outbox GROUP BY status ORDER BY status")?;
        let rows = stmt.query_map([], |row| {
            Ok((Status::parse(&row.get::<_, String>(0)?)?, row.get(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicI64, Ordering};

    use serde_json::json;

    use super::*;

    const LEASE: Duration = Duration::from_secs(60);

    fn setup() -> (Outbox, Arc<AtomicI64>) {
        let db = Db::open_in_memory().unwrap();
        db.migrate(MIGRATIONS).unwrap();
        let now = Arc::new(AtomicI64::new(1_000_000));
        let clock = now.clone();
        let outbox = Outbox::new(db)
            .with_retry(RetryPolicy {
                max_attempts: 3,
                base_delay: Duration::from_secs(10),
                max_delay: Duration::from_secs(25),
            })
            .with_clock(move || clock.load(Ordering::SeqCst));
        (outbox, now)
    }

    fn entry<'a>(key: &'a str, payload: &'a serde_json::Value) -> NewEntry<'a> {
        NewEntry {
            idempotency_key: key,
            connector: "notion:work",
            action: "task.create",
            payload,
        }
    }

    #[test]
    fn enqueue_is_idempotent() {
        let (outbox, _) = setup();
        let payload = json!({ "title": "Write the runbook" });
        let first = outbox.enqueue(&entry("k1", &payload)).unwrap();
        let second = outbox
            .enqueue(&entry("k1", &json!({ "other": true })))
            .unwrap();
        assert!(matches!(first, Enqueued::New(_)));
        assert_eq!(second, Enqueued::Existing(first.id()));
        let stored = outbox.get(first.id()).unwrap().unwrap();
        assert_eq!(stored.payload, payload);
        assert_eq!(stored.status, Status::Pending);
    }

    #[test]
    fn claim_complete_writes_audit() {
        let (outbox, _) = setup();
        let id = outbox
            .enqueue(&entry("k1", &json!({ "title": "t" })))
            .unwrap()
            .id();

        let claimed = outbox.claim(None, 10, LEASE).unwrap();
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].status, Status::InFlight);
        assert_eq!(claimed[0].attempts, 1);
        assert!(outbox.claim(None, 10, LEASE).unwrap().is_empty());

        let detail = json!({ "page_id": "abc" });
        outbox
            .complete(
                id,
                &AuditRecord {
                    connector: "notion:work",
                    action: "task.create",
                    target: Some("abc"),
                    detail: Some(&detail),
                },
            )
            .unwrap();
        assert_eq!(outbox.get(id).unwrap().unwrap().status, Status::Done);

        let audit = outbox.db.recent_audit(10).unwrap();
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].outbox_id, Some(id));
        assert_eq!(audit[0].detail.as_ref(), Some(&detail));

        // Completing twice is an error and adds no second audit row.
        let again = outbox.complete(
            id,
            &AuditRecord {
                connector: "notion:work",
                action: "task.create",
                target: None,
                detail: None,
            },
        );
        assert!(matches!(again, Err(StoreError::NotClaimed(_))));
        assert_eq!(outbox.db.recent_audit(10).unwrap().len(), 1);
    }

    #[test]
    fn claim_filters_by_connector_and_limit() {
        let (outbox, _) = setup();
        let p = json!({});
        outbox.enqueue(&entry("a", &p)).unwrap();
        outbox.enqueue(&entry("b", &p)).unwrap();
        outbox
            .enqueue(&NewEntry {
                connector: "google:personal",
                ..entry("c", &p)
            })
            .unwrap();

        assert!(outbox.claim(Some("gmail"), 10, LEASE).unwrap().is_empty());
        let first = outbox.claim(Some("notion:work"), 1, LEASE).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].idempotency_key, "a");
        let rest = outbox.claim(Some("notion:work"), 10, LEASE).unwrap();
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].idempotency_key, "b");
        assert_eq!(outbox.claim(None, 10, LEASE).unwrap().len(), 1);
    }

    #[test]
    fn fail_backs_off_then_gives_up() {
        let (outbox, now) = setup();
        let id = outbox.enqueue(&entry("k", &json!({}))).unwrap().id();

        // Attempt 1 fails: retry after 10 s.
        outbox.claim(None, 10, LEASE).unwrap();
        assert_eq!(
            outbox.fail(id, "502", Retry::Backoff).unwrap(),
            Status::Pending
        );
        assert!(outbox.claim(None, 10, LEASE).unwrap().is_empty());
        now.fetch_add(10, Ordering::SeqCst);

        // Attempt 2 is rate limited: retry when the remote asked.
        assert_eq!(outbox.claim(None, 10, LEASE).unwrap().len(), 1);
        assert_eq!(
            outbox
                .fail(id, "429", Retry::After(Duration::from_secs(5)))
                .unwrap(),
            Status::Pending
        );
        let e = outbox.get(id).unwrap().unwrap();
        assert_eq!(e.next_attempt_at, now.load(Ordering::SeqCst) + 5);
        assert_eq!(e.last_error.as_deref(), Some("429"));
        now.fetch_add(5, Ordering::SeqCst);

        // Attempt 3 is the last allowed.
        assert_eq!(outbox.claim(None, 10, LEASE).unwrap()[0].attempts, 3);
        assert_eq!(
            outbox.fail(id, "502", Retry::Backoff).unwrap(),
            Status::Failed
        );
        now.fetch_add(3600, Ordering::SeqCst);
        assert!(outbox.claim(None, 10, LEASE).unwrap().is_empty());
        assert!(matches!(
            outbox.fail(id, "x", Retry::Backoff),
            Err(StoreError::NotClaimed(_))
        ));
    }

    #[test]
    fn permanent_failure_is_not_retried() {
        let (outbox, _) = setup();
        let id = outbox.enqueue(&entry("k", &json!({}))).unwrap().id();
        outbox.claim(None, 10, LEASE).unwrap();
        assert_eq!(
            outbox.fail(id, "400 invalid", Retry::Never).unwrap(),
            Status::Failed
        );
        assert_eq!(outbox.counts().unwrap(), [(Status::Failed, 1)]);
    }

    #[test]
    fn expired_lease_is_reclaimed_until_out_of_attempts() {
        let (outbox, now) = setup();
        let id = outbox.enqueue(&entry("k", &json!({}))).unwrap().id();
        for attempt in 1..=3 {
            let claimed = outbox.claim(None, 10, LEASE).unwrap();
            assert_eq!(claimed[0].attempts, attempt);
            // Lease still held: nothing to claim.
            assert!(outbox.claim(None, 10, LEASE).unwrap().is_empty());
            now.fetch_add(60, Ordering::SeqCst);
        }
        assert!(outbox.claim(None, 10, LEASE).unwrap().is_empty());
        let e = outbox.get(id).unwrap().unwrap();
        assert_eq!(e.status, Status::Failed);
        assert_eq!(e.last_error.as_deref(), Some("lease expired"));
    }

    #[test]
    fn backoff_is_capped() {
        let p = RetryPolicy {
            max_attempts: 10,
            base_delay: Duration::from_secs(30),
            max_delay: Duration::from_secs(3600),
        };
        assert_eq!(p.backoff(1), Duration::from_secs(30));
        assert_eq!(p.backoff(2), Duration::from_secs(60));
        assert_eq!(p.backoff(5), Duration::from_secs(480));
        assert_eq!(p.backoff(40), Duration::from_secs(3600));
    }
}
