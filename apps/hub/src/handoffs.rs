//! Tasks handed off to agent threads (ADR 0023). The Atrium app on the Mac
//! starts a T3 thread for a task and records it here, so every device can
//! open the thread from the task. Nothing here changes Notion.

use std::collections::HashMap;

use atrium_core::api::{TaskThread, task_ref};
use atrium_core::model::SourceRef;
use atrium_store::{Db, Migration};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::params;

pub const MIGRATIONS: &[Migration] = &[Migration {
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
}];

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
            "INSERT INTO handoffs (task, thread_id, link, model, branch, started_at, started_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                task_ref(task),
                thread.thread_id,
                thread.link,
                thread.model,
                thread.branch,
                thread.started_at.to_rfc3339_opts(SecondsFormat::Secs, true),
                thread.started_by,
            ],
        )?;
        Ok(())
    }

    /// The latest thread of each of `tasks` that has one, by task ref.
    pub fn latest<'a>(
        &self,
        tasks: impl IntoIterator<Item = &'a SourceRef>,
    ) -> anyhow::Result<HashMap<String, TaskThread>> {
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare_cached(
            "SELECT thread_id, link, model, branch, started_at, started_by FROM handoffs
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
                        started_at: DateTime::parse_from_rfc3339(&at)
                            .map(|d| d.with_timezone(&Utc))
                            .unwrap_or_default(),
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
