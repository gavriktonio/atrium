//! Tasks handed off to agent threads (ADR 0023, 0025). An Atrium app on a
//! desktop starts a T3 thread for a task and records it here, so every
//! device can open the thread from the task. The machines that can start
//! threads report themselves here, any device can ask one of them to hand a
//! task off (a job), and each project can name the repository its
//! hand-offs run in. Nothing here changes Notion.

use std::collections::HashMap;

use atrium_core::api::{
    HandoffJob, HandoffJobRequest, HandoffJobState, HandoffMachine, HandoffMode, MachineReport,
    ProjectRepo, TaskThread, task_ref,
};
use atrium_core::model::SourceRef;
use atrium_store::{Db, Migration};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use rusqlite::{OptionalExtension, params};

/// A machine that reported in the last three minutes is online.
pub const ONLINE_FOR: Duration = Duration::minutes(3);
/// A job nobody claimed in this long fails.
pub const PENDING_FOR: Duration = Duration::minutes(10);
/// A claimed job that didn't finish in this long fails.
pub const CLAIMED_FOR: Duration = Duration::minutes(5);

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        name: "handoffs/0001_init",
        sql: "CREATE TABLE handoffs (
              id INTEGER PRIMARY KEY,
              task TEXT NOT NULL,
              thread_id TEXT NOT NULL,
              link TEXT NOT NULL,
              model TEXT,
              branch TEXT,
              started_at TEXT NOT NULL,
              started_by TEXT NOT NULL
          );
          CREATE INDEX handoffs_task ON handoffs (task, id);",
    },
    Migration {
        name: "handoffs/0002_machines",
        sql: "ALTER TABLE handoffs ADD COLUMN machine TEXT;
          CREATE TABLE handoff_machines (
              id TEXT PRIMARY KEY,
              label TEXT NOT NULL,
              os TEXT NOT NULL,
              report TEXT NOT NULL,
              seen_at TEXT NOT NULL,
              active_at TEXT,
              reported_by TEXT NOT NULL
          );
          CREATE TABLE handoff_repos (
              project TEXT PRIMARY KEY,
              repo TEXT NOT NULL,
              base TEXT NOT NULL,
              set_at TEXT NOT NULL,
              set_by TEXT NOT NULL
          );
          CREATE TABLE handoff_jobs (
              id INTEGER PRIMARY KEY,
              task TEXT NOT NULL,
              account TEXT NOT NULL,
              machine TEXT NOT NULL,
              request TEXT NOT NULL,
              state TEXT NOT NULL,
              error TEXT,
              warning TEXT,
              thread TEXT,
              requested_at TEXT NOT NULL,
              requested_by TEXT NOT NULL,
              updated_at TEXT NOT NULL
          );
          CREATE INDEX handoff_jobs_machine ON handoff_jobs (machine, state);",
    },
];

fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn parse_ts(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_default()
}

fn state_name(s: HandoffJobState) -> &'static str {
    match s {
        HandoffJobState::Pending => "pending",
        HandoffJobState::Claimed => "claimed",
        HandoffJobState::Started => "started",
        HandoffJobState::Failed => "failed",
    }
}

fn parse_state(s: &str) -> HandoffJobState {
    match s {
        "pending" => HandoffJobState::Pending,
        "claimed" => HandoffJobState::Claimed,
        "started" => HandoffJobState::Started,
        _ => HandoffJobState::Failed,
    }
}

/// What a job row keeps of its request.
#[derive(serde::Serialize, serde::Deserialize)]
struct Stored {
    model: String,
    #[serde(default)]
    mode: HandoffMode,
    #[serde(default)]
    note: String,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default = "yes")]
    t3_tools: bool,
}

fn yes() -> bool {
    true
}

/// What a claim answers when the job is no longer pending.
#[derive(Debug, PartialEq)]
pub enum Claim {
    Claimed(Box<HandoffJob>),
    /// Not pending any more (claimed by another run, or expired).
    Gone(HandoffJobState),
    Missing,
}

#[derive(Clone)]
pub struct Handoffs {
    db: Db,
}

impl Handoffs {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// Records a hand-off of `task`; it becomes the task's latest thread.
    pub fn add(&self, task: &SourceRef, thread: &TaskThread) -> anyhow::Result<()> {
        self.db.conn()?.execute(
            "INSERT INTO handoffs (task, thread_id, link, model, branch, started_at, started_by, machine)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                task_ref(task),
                thread.thread_id,
                thread.link,
                thread.model,
                thread.branch,
                ts(thread.started_at),
                thread.started_by,
                thread.machine,
            ],
        )?;
        Ok(())
    }

    // ---- Machines ----

    /// Records a machine's report; answers it as the machine now is.
    pub fn report(
        &self,
        id: &str,
        r: &MachineReport,
        by: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<HandoffMachine> {
        let report = serde_json::json!({ "models": r.models, "places": r.places });
        self.db.conn()?.execute(
            "INSERT INTO handoff_machines (id, label, os, report, seen_at, active_at, reported_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (id) DO UPDATE SET label = ?2, os = ?3, report = ?4, seen_at = ?5,
               active_at = COALESCE(?6, active_at), reported_by = ?7",
            params![
                id,
                r.label,
                r.os,
                report.to_string(),
                ts(now),
                r.active_at.map(ts),
                by
            ],
        )?;
        self.machine(id, now)?
            .ok_or_else(|| anyhow::anyhow!("machine {id} vanished"))
    }

    pub fn machine(&self, id: &str, now: DateTime<Utc>) -> anyhow::Result<Option<HandoffMachine>> {
        Ok(self.machines(now)?.into_iter().find(|m| m.id == id))
    }

    /// Every machine: online ones first, then by when they were last used.
    pub fn machines(&self, now: DateTime<Utc>) -> anyhow::Result<Vec<HandoffMachine>> {
        let conn = self.db.conn()?;
        let mut stmt =
            conn.prepare("SELECT id, label, os, report, seen_at, active_at FROM handoff_machines")?;
        let mut out: Vec<HandoffMachine> = stmt
            .query_map([], |r| {
                let report: String = r.get(3)?;
                let seen_at = parse_ts(&r.get::<_, String>(4)?);
                let active: Option<String> = r.get(5)?;
                let v: serde_json::Value = serde_json::from_str(&report).unwrap_or_default();
                Ok(HandoffMachine {
                    id: r.get(0)?,
                    label: r.get(1)?,
                    os: r.get(2)?,
                    models: serde_json::from_value(v["models"].clone()).unwrap_or_default(),
                    places: serde_json::from_value(v["places"].clone()).unwrap_or_default(),
                    seen_at,
                    active_at: active.as_deref().map(parse_ts),
                    online: now - seen_at <= ONLINE_FOR,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        out.sort_by(|a, b| {
            b.online
                .cmp(&a.online)
                .then(b.active_at.cmp(&a.active_at))
                .then(b.seen_at.cmp(&a.seen_at))
        });
        Ok(out)
    }

    // ---- Project repositories ----

    /// The repository of every project that has one, by project id.
    pub fn repos(&self) -> anyhow::Result<HashMap<String, ProjectRepo>> {
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare("SELECT project, repo, base FROM handoff_repos")?;
        let out = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    ProjectRepo {
                        repo: r.get(1)?,
                        base: r.get(2)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(out)
    }

    /// Sets (or with None clears) a project's repository; answers whether
    /// anything changed.
    pub fn set_repo(
        &self,
        project: &str,
        repo: Option<&ProjectRepo>,
        by: &str,
    ) -> anyhow::Result<bool> {
        let conn = self.db.conn()?;
        let n = match repo {
            Some(r) => conn.execute(
                "INSERT INTO handoff_repos (project, repo, base, set_at, set_by)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (project) DO UPDATE SET repo = ?2, base = ?3, set_at = ?4, set_by = ?5
                 WHERE repo != ?2 OR base != ?3",
                params![project, r.repo, r.base, ts(Utc::now()), by],
            )?,
            None => conn.execute("DELETE FROM handoff_repos WHERE project = ?1", [project])?,
        };
        Ok(n > 0)
    }

    // ---- Jobs ----

    /// Queues a hand-off for `machine` to pick up.
    pub fn request(
        &self,
        task: &SourceRef,
        req: &HandoffJobRequest,
        by: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<i64> {
        let stored = Stored {
            model: req.model.clone(),
            mode: req.mode,
            note: req.note.clone(),
            repo: req.repo.clone(),
            t3_tools: req.t3_tools,
        };
        let conn = self.db.conn()?;
        conn.execute(
            "INSERT INTO handoff_jobs (task, account, machine, request, state, requested_at, requested_by, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?6, ?5)",
            params![
                task_ref(task),
                task.container.account,
                req.machine,
                serde_json::to_string(&stored)?,
                ts(now),
                by
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Queues the hand-off of an inbox item (ADR 0030): its `task` is
    /// `inbox:<id>`, `account` the item's or empty.
    pub fn request_item(
        &self,
        item: uuid::Uuid,
        account: &str,
        req: &HandoffJobRequest,
        by: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<i64> {
        let stored = Stored {
            model: req.model.clone(),
            mode: req.mode,
            note: req.note.clone(),
            repo: None,
            t3_tools: req.t3_tools,
        };
        let conn = self.db.conn()?;
        conn.execute(
            "INSERT INTO handoff_jobs (task, account, machine, request, state, requested_at, requested_by, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?6, ?5)",
            params![
                format!("{ITEM_PREFIX}{item}"),
                account,
                req.machine,
                serde_json::to_string(&stored)?,
                ts(now),
                by
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Fails jobs that waited too long; answers them (id, machine, task,
    /// account), so their change can be announced.
    pub fn expire(&self, now: DateTime<Utc>) -> anyhow::Result<Vec<(i64, String, String, String)>> {
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare(
            "UPDATE handoff_jobs SET state = 'failed', updated_at = ?3,
               error = CASE state WHEN 'pending' THEN 'the machine did not pick it up'
                                  ELSE 'the machine did not say whether it started' END
             WHERE (state = 'pending' AND updated_at < ?1) OR (state = 'claimed' AND updated_at < ?2)
             RETURNING id, machine, task, account",
        )?;
        let out = stmt
            .query_map(
                params![ts(now - PENDING_FOR), ts(now - CLAIMED_FOR), ts(now)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?
            .collect::<rusqlite::Result<_>>()?;
        Ok(out)
    }

    pub fn job(&self, id: i64) -> anyhow::Result<Option<(HandoffJob, String)>> {
        let conn = self.db.conn()?;
        let row = conn
            .query_row(
                "SELECT j.id, j.task, j.machine, COALESCE(m.label, j.machine), j.request, j.state,
                        j.error, j.warning, j.thread, j.requested_at, j.requested_by, j.account
                 FROM handoff_jobs j LEFT JOIN handoff_machines m ON m.id = j.machine
                 WHERE j.id = ?1",
                [id],
                job_row,
            )
            .optional()?;
        Ok(row)
    }

    /// A machine's jobs in `state`, oldest first, with their accounts.
    pub fn jobs(
        &self,
        machine: &str,
        state: HandoffJobState,
    ) -> anyhow::Result<Vec<(HandoffJob, String)>> {
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare(
            "SELECT j.id, j.task, j.machine, COALESCE(m.label, j.machine), j.request, j.state,
                    j.error, j.warning, j.thread, j.requested_at, j.requested_by, j.account
             FROM handoff_jobs j LEFT JOIN handoff_machines m ON m.id = j.machine
             WHERE j.machine = ?1 AND j.state = ?2 ORDER BY j.id",
        )?;
        let out = stmt
            .query_map(params![machine, state_name(state)], job_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(out)
    }

    /// Takes a pending job for its machine to run.
    pub fn claim(&self, id: i64, now: DateTime<Utc>) -> anyhow::Result<Claim> {
        let n = self.db.conn()?.execute(
            "UPDATE handoff_jobs SET state = 'claimed', updated_at = ?2
             WHERE id = ?1 AND state = 'pending'",
            params![id, ts(now)],
        )?;
        Ok(match self.job(id)? {
            None => Claim::Missing,
            Some((job, _)) if n == 1 => Claim::Claimed(Box::new(job)),
            Some((job, _)) => Claim::Gone(job.state),
        })
    }

    /// Ends a claimed job: started (with its thread) or failed.
    pub fn finish(
        &self,
        id: i64,
        thread: Option<&TaskThread>,
        error: Option<&str>,
        warning: Option<&str>,
        now: DateTime<Utc>,
    ) -> anyhow::Result<bool> {
        let state = if thread.is_some() {
            "started"
        } else {
            "failed"
        };
        let n = self.db.conn()?.execute(
            "UPDATE handoff_jobs SET state = ?2, thread = ?3, error = ?4, warning = ?5, updated_at = ?6
             WHERE id = ?1 AND state IN ('claimed', 'pending')",
            params![
                id,
                state,
                thread.map(serde_json::to_string).transpose()?,
                error,
                warning,
                ts(now)
            ],
        )?;
        Ok(n == 1)
    }

    /// The latest thread of each of `tasks` that has one, by task ref.
    pub fn latest<'a>(
        &self,
        tasks: impl IntoIterator<Item = &'a SourceRef>,
    ) -> anyhow::Result<HashMap<String, TaskThread>> {
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare_cached(
            "SELECT thread_id, link, model, branch, started_at, started_by, machine FROM handoffs
             WHERE task = ?1 ORDER BY id DESC LIMIT 1",
        )?;
        let mut out = HashMap::new();
        for t in tasks {
            let r = task_ref(t);
            let found = stmt
                .query_map([&r], |row| {
                    let at: String = row.get(4)?;
                    Ok(TaskThread {
                        thread_id: row.get(0)?,
                        link: row.get(1)?,
                        model: row.get(2)?,
                        branch: row.get(3)?,
                        machine: row.get(6)?,
                        started_at: parse_ts(&at),
                        started_by: row.get(5)?,
                    })
                })?
                .next()
                .transpose()?;
            if let Some(thread) = found {
                out.insert(r, thread);
            }
        }
        Ok(out)
    }
}

/// The `task` of a job that hands off an inbox item.
pub const ITEM_PREFIX: &str = "inbox:";

fn job_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(HandoffJob, String)> {
    let stored: String = r.get(4)?;
    let stored: Stored = serde_json::from_str(&stored).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let thread: Option<String> = r.get(8)?;
    let task: String = r.get(1)?;
    let item = task
        .strip_prefix(ITEM_PREFIX)
        .and_then(|id| id.parse().ok());
    Ok((
        HandoffJob {
            id: r.get(0)?,
            task_ref: task,
            item,
            machine: r.get(2)?,
            machine_label: r.get(3)?,
            model: stored.model,
            mode: stored.mode,
            note: stored.note,
            repo: stored.repo,
            t3_tools: stored.t3_tools,
            state: parse_state(&r.get::<_, String>(5)?),
            error: r.get(6)?,
            warning: r.get(7)?,
            thread: thread.and_then(|t| serde_json::from_str(&t).ok()),
            requested_at: parse_ts(&r.get::<_, String>(9)?),
            requested_by: r.get(10)?,
        },
        r.get(11)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use atrium_core::model::ContainerRef;

    fn task(id: &str) -> SourceRef {
        SourceRef {
            container: ContainerRef {
                connector: "notion".into(),
                account: "personal".into(),
                container_id: "db".into(),
            },
            external_id: id.into(),
        }
    }

    fn thread(id: &str) -> TaskThread {
        TaskThread {
            thread_id: id.into(),
            link: format!("https://app.t3.codes/threads/env/{id}"),
            model: Some("Opus".into()),
            branch: None,
            machine: Some("mac".into()),
            started_at: "2026-11-11T10:00:00Z".parse().unwrap(),
            started_by: "mac".into(),
        }
    }

    #[test]
    fn the_latest_hand_off_of_each_task_wins() {
        let db = Db::open_in_memory().unwrap();
        db.migrate(MIGRATIONS).unwrap();
        let h = Handoffs::new(db);
        let (a, b, c) = (task("a"), task("b"), task("c"));
        h.add(&a, &thread("t1")).unwrap();
        h.add(&a, &thread("t2")).unwrap();
        h.add(&b, &thread("t3")).unwrap();
        let got = h.latest([&a, &b, &c]).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[&task_ref(&a)], thread("t2"));
        assert_eq!(got[&task_ref(&b)].thread_id, "t3");
    }
}

#[cfg(test)]
mod machine_tests {
    use super::*;
    use atrium_core::api::{HandoffModel, HandoffPlace};
    use atrium_core::model::ContainerRef;

    fn handoffs() -> Handoffs {
        let db = Db::open_in_memory().unwrap();
        db.migrate(MIGRATIONS).unwrap();
        Handoffs::new(db)
    }

    fn report(label: &str, active: Option<&str>) -> MachineReport {
        MachineReport {
            label: label.into(),
            os: "macos".into(),
            models: vec![HandoffModel {
                label: "Opus".into(),
                lite: false,
            }],
            places: vec![HandoffPlace {
                repo: "github.com/me/garden".into(),
                path: "/r/garden".into(),
            }],
            active_at: active.map(|a| a.parse().unwrap()),
        }
    }

    #[test]
    fn machines_are_online_for_three_minutes_and_sorted_by_use() {
        let h = handoffs();
        let t0: DateTime<Utc> = "2026-11-11T10:00:00Z".parse().unwrap();
        h.report("a", &report("Mac", Some("2026-11-11T09:00:00Z")), "mac", t0)
            .unwrap();
        let b = h
            .report("b", &report("PC", Some("2026-11-11T09:59:00Z")), "pc", t0)
            .unwrap();
        assert!(b.online);
        assert_eq!(b.places[0].repo, "github.com/me/garden");
        let order: Vec<_> = h.machines(t0).unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(order, ["b", "a"]);
        // A report without activity keeps the last one.
        let later = t0 + Duration::minutes(4);
        h.report("a", &report("Mac", None), "mac", later).unwrap();
        let ms = h.machines(later).unwrap();
        assert_eq!(ms[0].id, "a");
        assert!(!ms[1].online);
        assert_eq!(
            ms[0].active_at,
            Some("2026-11-11T09:00:00Z".parse().unwrap())
        );
    }

    #[test]
    fn repos_are_set_changed_and_cleared() {
        let h = handoffs();
        let r = ProjectRepo {
            repo: "github.com/me/garden".into(),
            base: "main".into(),
        };
        assert!(h.set_repo("garden", Some(&r), "mac").unwrap());
        assert!(!h.set_repo("garden", Some(&r), "mac").unwrap());
        assert_eq!(h.repos().unwrap()["garden"], r);
        assert!(h.set_repo("garden", None, "mac").unwrap());
        assert!(h.repos().unwrap().is_empty());
    }

    #[test]
    fn jobs_are_claimed_once_and_expire() {
        let h = handoffs();
        let t0: DateTime<Utc> = "2026-11-11T10:00:00Z".parse().unwrap();
        h.report("pc", &report("PC", None), "pc", t0).unwrap();
        let task = SourceRef {
            container: ContainerRef {
                connector: "notion".into(),
                account: "personal".into(),
                container_id: "db".into(),
            },
            external_id: "t".into(),
        };
        let req = HandoffJobRequest {
            machine: "pc".into(),
            model: "Opus".into(),
            repo: Some("github.com/me/garden".into()),
            t3_tools: true,
            ..HandoffJobRequest::default()
        };
        let id = h.request(&task, &req, "phone", t0).unwrap();
        let pending = h.jobs("pc", HandoffJobState::Pending).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0.machine_label, "PC");
        assert_eq!(pending[0].1, "personal");
        let Claim::Claimed(job) = h.claim(id, t0).unwrap() else {
            panic!("not claimed");
        };
        assert_eq!(job.state, HandoffJobState::Claimed);
        assert_eq!(
            h.claim(id, t0).unwrap(),
            Claim::Gone(HandoffJobState::Claimed)
        );
        assert_eq!(h.claim(99, t0).unwrap(), Claim::Missing);
        let thread = TaskThread {
            thread_id: "x".into(),
            link: "https://app.t3.codes/threads/e/x".into(),
            model: None,
            branch: None,
            machine: Some("PC".into()),
            started_at: t0,
            started_by: "pc".into(),
        };
        assert!(h.finish(id, Some(&thread), None, None, t0).unwrap());
        assert!(!h.finish(id, None, Some("late"), None, t0).unwrap());
        let (done, _) = h.job(id).unwrap().unwrap();
        assert_eq!(done.state, HandoffJobState::Started);
        assert_eq!(done.thread.unwrap().thread_id, "x");

        let stale = h.request(&task, &req, "phone", t0).unwrap();
        assert!(h.expire(t0 + Duration::minutes(5)).unwrap().is_empty());
        let gone = h.expire(t0 + Duration::minutes(11)).unwrap();
        assert_eq!(gone[0].0, stale);
        let (failed, _) = h.job(stale).unwrap().unwrap();
        assert_eq!(
            failed.error.as_deref(),
            Some("the machine did not pick it up")
        );
    }
}
