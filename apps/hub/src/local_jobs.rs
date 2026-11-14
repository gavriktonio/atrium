//! Local-only AI jobs that wait for the Mac. Email is classified by the
//! Mac's model only (M8), so a job that needs it must survive the Mac
//! being asleep, off or away, and a hub restart in between.
//!
//! Jobs are rows in `local_jobs`, each with a unique key (`email.classify:
//! personal:<message id>`), so queueing one twice is a no-op. A payload
//! holds references (an account and a message id), not content: the
//! content stays where it is stored, under its own retention.
//!
//! One runner takes pending jobs in the order they were queued and hands
//! each to the handler for its kind. A handler that answers
//! [`Error::Unavailable`] (no local model reachable) puts its job back
//! untouched. The rest of the pass goes on with [`Job::offline`] set, so
//! handlers decide what they can without the Mac (bulk mail by its
//! headers) and let the rest wait without trying it again. The runner
//! looks again every [`RECHECK`], or at once when a job is queued.
//! Any other error is retried later with a growing delay, and after
//! [`MAX_ATTEMPTS`] the job is marked failed and kept for a look.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use atrium_core::api::{LocalJobKind, LocalJobsStatus};
use atrium_core::{Error, Result};
use atrium_store::{Db, Migration};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
use tokio::sync::Notify;

use crate::db;

pub const MIGRATIONS: &[Migration] = &[Migration {
    name: "local_jobs/0001_init",
    sql: "CREATE TABLE local_jobs (
              id INTEGER PRIMARY KEY AUTOINCREMENT,
              kind TEXT NOT NULL,
              key TEXT NOT NULL UNIQUE,
              account TEXT,
              payload TEXT NOT NULL,
              state TEXT NOT NULL DEFAULT 'pending',
              attempts INTEGER NOT NULL DEFAULT 0,
              not_before TEXT,
              last_error TEXT,
              result TEXT,
              created_at TEXT NOT NULL,
              finished_at TEXT
          );
          CREATE INDEX local_jobs_state ON local_jobs (state, id);",
}];

/// How often the runner looks for the Mac while jobs wait.
pub const RECHECK: Duration = Duration::from_secs(60);
/// Failures (other than the Mac being away) before a job is marked failed.
pub const MAX_ATTEMPTS: u32 = 5;
/// Finished and failed jobs are forgotten after this many days.
const KEEP_DAYS: i64 = 30;

/// A job taken from the queue.
#[derive(Debug, Clone)]
pub struct Job {
    pub id: i64,
    pub kind: String,
    pub key: String,
    pub account: Option<String>,
    pub payload: Value,
    /// Failed attempts so far.
    pub attempts: u32,
    /// An earlier job of this pass found the local model away: don't try
    /// it again, answer [`Error::Unavailable`] unless the job can be done
    /// without it.
    pub offline: bool,
}

/// Runs the jobs of one kind.
#[async_trait]
pub trait Handler: Send + Sync {
    /// Does the job. [`Error::Unavailable`] means the local model can't be
    /// reached: the job waits, uncounted. The answer is kept with the job.
    async fn run(&self, job: &Job) -> Result<Value>;
}

/// What became of one job, as the runner records it.
#[derive(Debug)]
enum Outcome {
    Done(Value),
    /// The Mac is away: back to pending, nothing counted.
    Waiting,
    Failed(String),
}

#[derive(Default)]
struct Watch {
    waiting_since: Option<DateTime<Utc>>,
    checked_at: Option<DateTime<Utc>>,
}

/// The queue: queueing, status, and (with handlers) the runner.
#[derive(Clone)]
pub struct Queue {
    db: Db,
    wake: Arc<Notify>,
    watch: Arc<Mutex<Watch>>,
    handlers: Arc<RwLock<HashMap<String, Arc<dyn Handler>>>>,
}

fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn parse_ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).map_or(DateTime::UNIX_EPOCH, |t| t.with_timezone(&Utc))
}

/// The wait before retrying a job that failed `attempts` times: 1, 2, 4,
/// 8 minutes, then an hour.
fn backoff(attempts: u32) -> chrono::Duration {
    match attempts {
        0..=4 => chrono::Duration::minutes(1 << attempts.saturating_sub(1)),
        _ => chrono::Duration::hours(1),
    }
}

impl Queue {
    pub fn new(db: Db) -> Self {
        Self {
            db,
            wake: Arc::default(),
            watch: Arc::default(),
            handlers: Arc::default(),
        }
    }

    /// Runs jobs of `kind` with `handler`. Jobs of kinds without one wait.
    #[cfg(test)]
    pub fn with_handler(self, kind: &str, handler: Arc<dyn Handler>) -> Self {
        self.add_handler(kind, handler);
        self
    }

    /// Runs jobs of `kind` with `handler` from now on (every clone).
    pub fn add_handler(&self, kind: &str, handler: Arc<dyn Handler>) {
        self.handlers
            .write()
            .expect("local job handlers")
            .insert(kind.to_owned(), handler);
        self.wake.notify_one();
    }

    fn handler(&self, kind: &str) -> Option<Arc<dyn Handler>> {
        self.handlers
            .read()
            .expect("local job handlers")
            .get(kind)
            .cloned()
    }

    /// Queues a job; answers false when one with this key exists already
    /// (in any state), so a job is never queued twice.
    pub fn enqueue(
        &self,
        kind: &str,
        key: &str,
        account: Option<&str>,
        payload: &Value,
    ) -> anyhow::Result<bool> {
        let n = self.db.conn()?.execute(
            "INSERT INTO local_jobs (kind, key, account, payload, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (key) DO NOTHING",
            params![kind, key, account, payload.to_string(), ts(Utc::now())],
        )?;
        if n > 0 {
            self.wake.notify_one();
        }
        Ok(n > 0)
    }

    /// Jobs left running by a hub that stopped go back to pending.
    fn recover(&self) -> anyhow::Result<usize> {
        Ok(self.db.conn()?.execute(
            "UPDATE local_jobs SET state = 'pending' WHERE state = 'running'",
            [],
        )?)
    }

    /// Takes the oldest pending job after `after` (an id) of a kind with a
    /// handler, whose retry time has come, and marks it running.
    fn claim(&self, now: DateTime<Utc>, after: i64) -> anyhow::Result<Option<Job>> {
        let kinds = serde_json::to_string(
            &self
                .handlers
                .read()
                .expect("local job handlers")
                .keys()
                .collect::<Vec<_>>(),
        )?;
        let conn = self.db.conn()?;
        let job = conn
            .query_row(
                "UPDATE local_jobs SET state = 'running'
                 WHERE id = (SELECT id FROM local_jobs
                             WHERE state = 'pending' AND id > ?3
                               AND kind IN (SELECT value FROM json_each(?1))
                               AND (not_before IS NULL OR not_before <= ?2)
                             ORDER BY id LIMIT 1)
                 RETURNING id, kind, key, account, payload, attempts",
                params![kinds, ts(now), after],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, u32>(5)?,
                    ))
                },
            )
            .optional()?;
        Ok(match job {
            Some((id, kind, key, account, payload, attempts)) => Some(Job {
                id,
                kind,
                key,
                account,
                payload: serde_json::from_str(&payload)?,
                attempts,
                offline: false,
            }),
            None => None,
        })
    }

    fn record(&self, job: &Job, outcome: &Outcome, now: DateTime<Utc>) -> anyhow::Result<()> {
        let conn = self.db.conn()?;
        match outcome {
            Outcome::Done(result) => conn.execute(
                "UPDATE local_jobs SET state = 'done', result = ?2, last_error = NULL,
                     finished_at = ?3 WHERE id = ?1",
                params![job.id, result.to_string(), ts(now)],
            )?,
            Outcome::Waiting => conn.execute(
                "UPDATE local_jobs SET state = 'pending' WHERE id = ?1",
                [job.id],
            )?,
            Outcome::Failed(error) => {
                let attempts = job.attempts + 1;
                if attempts >= MAX_ATTEMPTS {
                    conn.execute(
                        "UPDATE local_jobs SET state = 'failed', attempts = ?2, last_error = ?3,
                             finished_at = ?4 WHERE id = ?1",
                        params![job.id, attempts, error, ts(now)],
                    )?
                } else {
                    conn.execute(
                        "UPDATE local_jobs SET state = 'pending', attempts = ?2, last_error = ?3,
                             not_before = ?4 WHERE id = ?1",
                        params![job.id, attempts, error, ts(now + backoff(attempts))],
                    )?
                }
            }
        };
        Ok(())
    }

    fn prune(&self, now: DateTime<Utc>) -> anyhow::Result<usize> {
        Ok(self.db.conn()?.execute(
            "DELETE FROM local_jobs WHERE state IN ('done', 'failed') AND finished_at < ?1",
            [ts(now - chrono::Duration::days(KEEP_DAYS))],
        )?)
    }

    /// Pending and failed counts, and whether the jobs are waiting for the Mac.
    pub fn status(&self) -> anyhow::Result<LocalJobsStatus> {
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare(
            "SELECT kind, COUNT(*), MIN(created_at) FROM local_jobs
             WHERE state IN ('pending', 'running') GROUP BY kind ORDER BY MIN(id)",
        )?;
        let kinds: Vec<LocalJobKind> = stmt
            .query_map([], |r| {
                Ok(LocalJobKind {
                    kind: r.get(0)?,
                    pending: r.get::<_, i64>(1)? as usize,
                    oldest: parse_ts(&r.get::<_, String>(2)?),
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let failed = conn.query_row(
            "SELECT COUNT(*) FROM local_jobs WHERE state = 'failed'",
            [],
            |r| r.get::<_, i64>(0),
        )? as usize;
        let watch = self.watch.lock().expect("local jobs watch");
        let pending = kinds.iter().map(|k| k.pending).sum();
        Ok(LocalJobsStatus {
            pending,
            failed,
            kinds,
            waiting_since: watch.waiting_since.filter(|_| pending > 0),
            checked_at: watch.checked_at,
        })
    }

    /// Runs every job that can run now, in order, once each. Answers how
    /// many jobs it finished.
    pub async fn pass(&self) -> usize {
        let mut finished = 0;
        let (mut after, mut away) = (0, false);
        loop {
            let now = Utc::now();
            let queue = self.clone();
            let mut job = match db::blocking(move || queue.claim(now, after)).await {
                Ok(Some(job)) => job,
                Ok(None) => break,
                Err(e) => {
                    tracing::warn!(error = %e, "local jobs: cannot read the queue");
                    break;
                }
            };
            after = job.id;
            job.offline = away;
            let outcome = match self.handler(&job.kind) {
                Some(h) => match h.run(&job).await {
                    Ok(v) => Outcome::Done(v),
                    Err(Error::Unavailable(_)) => Outcome::Waiting,
                    Err(e) => Outcome::Failed(e.to_string()),
                },
                None => Outcome::Waiting,
            };
            match &outcome {
                Outcome::Done(_) => finished += 1,
                Outcome::Failed(e) => {
                    tracing::warn!(kind = %job.kind, key = %job.key, attempt = job.attempts + 1, error = %e, "local job failed")
                }
                Outcome::Waiting => {
                    if !away {
                        tracing::debug!(kind = %job.kind, "local model unreachable; jobs wait");
                    }
                    away = true;
                }
            }
            let (queue, j) = (self.clone(), job.clone());
            if let Err(e) = db::blocking(move || queue.record(&j, &outcome, Utc::now())).await {
                tracing::warn!(key = %job.key, error = %e, "local jobs: cannot record a job");
                break;
            }
        }
        let mut w = self.watch.lock().expect("local jobs watch");
        if away {
            w.waiting_since.get_or_insert(Utc::now());
        } else {
            w.waiting_since = None;
        }
        w.checked_at = Some(Utc::now());
        finished
    }

    /// The runner: recovers jobs cut off by a restart, then runs a pass
    /// whenever a job is queued and every [`RECHECK`].
    pub async fn run(self) {
        let queue = self.clone();
        match db::blocking(move || queue.recover()).await {
            Ok(0) => {}
            Ok(n) => tracing::info!(jobs = n, "local jobs: resumed jobs cut off by a restart"),
            Err(e) => tracing::warn!(error = %e, "local jobs: cannot recover running jobs"),
        }
        loop {
            let finished = self.pass().await;
            if finished > 0 {
                tracing::info!(jobs = finished, "local jobs done");
            }
            let queue = self.clone();
            if let Err(e) = db::blocking(move || queue.prune(Utc::now())).await {
                tracing::warn!(error = %e, "local jobs: cannot prune old jobs");
            }
            tokio::select! {
                () = self.wake.notified() => {}
                () = tokio::time::sleep(RECHECK) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tempfile::TempDir;

    /// Answers like a local model that can be switched off, and records
    /// the keys it ran.
    #[derive(Default)]
    struct Mac {
        away: AtomicBool,
        broken: AtomicBool,
        ran: Mutex<Vec<String>>,
        offline: Mutex<Vec<bool>>,
    }

    #[async_trait]
    impl Handler for Mac {
        async fn run(&self, job: &Job) -> Result<Value> {
            self.offline.lock().unwrap().push(job.offline);
            if self.away.load(Ordering::SeqCst) {
                return Err(Error::Unavailable("queued: no local provider".into()));
            }
            if self.broken.load(Ordering::SeqCst) {
                return Err(Error::Connector {
                    connector: "ollama".into(),
                    message: "boom".into(),
                });
            }
            self.ran.lock().unwrap().push(job.key.clone());
            Ok(serde_json::json!({"n": job.payload["n"]}))
        }
    }

    fn open(dir: &TempDir) -> Db {
        let db = Db::open(&dir.path().join("hub.sqlite")).unwrap();
        db.migrate(MIGRATIONS).unwrap();
        db
    }

    fn state(db: &Db, key: &str) -> (String, u32) {
        db.conn()
            .unwrap()
            .query_row(
                "SELECT state, attempts FROM local_jobs WHERE key = ?1",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    #[tokio::test]
    async fn jobs_wait_for_the_mac_across_a_restart_and_run_once_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let mac = Arc::new(Mac::default());
        mac.away.store(true, Ordering::SeqCst);
        let q = Queue::new(open(&dir)).with_handler("email.classify", mac.clone());
        for n in 1..=3 {
            let key = format!("email.classify:personal:m{n}");
            let payload = serde_json::json!({"n": n});
            assert!(
                q.enqueue("email.classify", &key, Some("personal"), &payload)
                    .unwrap()
            );
        }
        assert!(
            !q.enqueue(
                "email.classify",
                "email.classify:personal:m2",
                None,
                &Value::Null
            )
            .unwrap(),
            "the same key twice is queued once"
        );

        assert_eq!(q.pass().await, 0);
        assert_eq!(
            *mac.offline.lock().unwrap(),
            [false, true, true],
            "after the first wait the others are told the Mac is away"
        );
        let s = q.status().unwrap();
        assert_eq!(s.pending, 3);
        assert_eq!(s.kinds[0].kind, "email.classify");
        assert!(s.waiting_since.is_some(), "waiting for the Mac");
        assert_eq!(
            state(&q.db, "email.classify:personal:m1"),
            ("pending".into(), 0)
        );

        // A hub that stopped mid-job: the row stays running on disk.
        q.db.conn()
            .unwrap()
            .execute(
                "UPDATE local_jobs SET state = 'running' WHERE key LIKE '%m1'",
                [],
            )
            .unwrap();
        drop(q);

        // The hub starts again; the Mac is back.
        mac.away.store(false, Ordering::SeqCst);
        let q = Queue::new(open(&dir)).with_handler("email.classify", mac.clone());
        assert_eq!(q.recover().unwrap(), 1);
        assert_eq!(q.pass().await, 3);
        assert_eq!(
            *mac.ran.lock().unwrap(),
            [
                "email.classify:personal:m1",
                "email.classify:personal:m2",
                "email.classify:personal:m3"
            ]
        );
        let s = q.status().unwrap();
        assert_eq!((s.pending, s.failed), (0, 0));
        assert!(s.waiting_since.is_none());

        // Nothing runs twice.
        assert_eq!(q.pass().await, 0);
        assert!(
            !q.enqueue(
                "email.classify",
                "email.classify:personal:m1",
                None,
                &Value::Null
            )
            .unwrap()
        );
        assert_eq!(mac.ran.lock().unwrap().len(), 3);
        let result: String =
            q.db.conn()
                .unwrap()
                .query_row(
                    "SELECT result FROM local_jobs WHERE key LIKE '%m3'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
        assert_eq!(result, r#"{"n":3}"#);
    }

    #[tokio::test]
    async fn failures_back_off_then_give_up() {
        let dir = tempfile::tempdir().unwrap();
        let mac = Arc::new(Mac::default());
        mac.broken.store(true, Ordering::SeqCst);
        let q = Queue::new(open(&dir)).with_handler("email.classify", mac.clone());
        q.enqueue("email.classify", "k", None, &Value::Null)
            .unwrap();

        assert_eq!(q.pass().await, 0);
        assert_eq!(state(&q.db, "k"), ("pending".into(), 1));
        assert_eq!(q.pass().await, 0, "not before its retry time");
        assert_eq!(state(&q.db, "k"), ("pending".into(), 1));

        for _ in 1..MAX_ATTEMPTS {
            q.db.conn()
                .unwrap()
                .execute("UPDATE local_jobs SET not_before = NULL", [])
                .unwrap();
            q.pass().await;
        }
        assert_eq!(state(&q.db, "k"), ("failed".into(), MAX_ATTEMPTS));
        let s = q.status().unwrap();
        assert_eq!((s.pending, s.failed), (0, 1));
        assert!(s.waiting_since.is_none(), "failing is not waiting");
    }

    #[tokio::test]
    async fn kinds_without_a_handler_wait() {
        let dir = tempfile::tempdir().unwrap();
        let q = Queue::new(open(&dir));
        q.enqueue("email.classify", "k", None, &Value::Null)
            .unwrap();
        assert_eq!(q.pass().await, 0);
        assert_eq!(state(&q.db, "k"), ("pending".into(), 0));
        assert_eq!(q.status().unwrap().pending, 1);
    }

    #[test]
    fn old_finished_jobs_are_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let q = Queue::new(open(&dir));
        q.enqueue("x", "old", None, &Value::Null).unwrap();
        q.enqueue("x", "new", None, &Value::Null).unwrap();
        let long_ago = ts(Utc::now() - chrono::Duration::days(KEEP_DAYS + 1));
        q.db.conn()
            .unwrap()
            .execute(
                "UPDATE local_jobs SET state = 'done', finished_at = ?1 WHERE key = 'old'",
                [long_ago],
            )
            .unwrap();
        assert_eq!(q.prune(Utc::now()).unwrap(), 1);
        assert_eq!(q.status().unwrap().pending, 1);
    }

    #[test]
    fn backoff_grows_then_caps() {
        assert_eq!(backoff(1), chrono::Duration::minutes(1));
        assert_eq!(backoff(2), chrono::Duration::minutes(2));
        assert_eq!(backoff(4), chrono::Duration::minutes(8));
        assert_eq!(backoff(9), chrono::Duration::hours(1));
    }
}
