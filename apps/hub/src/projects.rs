//! Projects the user archived. The flag lives on the hub, so every device
//! and agent sees the same, and it never changes Notion: an archived
//! project is only hidden. Reads leave archived projects (their tasks,
//! calendar entries and pages) out unless the caller asks for them with
//! `include_archived` or names the project.

use std::collections::BTreeSet;

use atrium_core::model::ProjectId;
use atrium_store::{Db, Migration};
use chrono::{SecondsFormat, Utc};
use rusqlite::params;

pub const MIGRATIONS: &[Migration] = &[Migration {
    name: "projects/0001_archived",
    sql: "CREATE TABLE projects_archived (
              project TEXT PRIMARY KEY,
              archived_at TEXT NOT NULL,
              archived_by TEXT NOT NULL
          );",
}];

#[derive(Clone)]
pub struct Archive {
    db: Db,
}

impl Archive {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// The ids of archived projects.
    pub fn ids(&self) -> anyhow::Result<BTreeSet<ProjectId>> {
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare("SELECT project FROM projects_archived")?;
        let ids = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// Archives or restores `project`, recording who archived it. Answers
    /// whether anything changed.
    pub fn set(&self, project: &str, archived: bool, by: &str) -> anyhow::Result<bool> {
        let conn = self.db.conn()?;
        let n = if archived {
            conn.execute(
                "INSERT INTO projects_archived (project, archived_at, archived_by)
                 VALUES (?1, ?2, ?3) ON CONFLICT (project) DO NOTHING",
                params![
                    project,
                    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
                    by
                ],
            )?
        } else {
            conn.execute(
                "DELETE FROM projects_archived WHERE project = ?1",
                [project],
            )?
        };
        Ok(n > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archiving_and_restoring_say_whether_they_changed_anything() {
        let db = Db::open_in_memory().unwrap();
        db.migrate(MIGRATIONS).unwrap();
        let a = Archive::new(db);
        assert!(a.ids().unwrap().is_empty());
        assert!(a.set("old", true, "pixel").unwrap());
        assert!(!a.set("old", true, "mac").unwrap(), "already archived");
        assert_eq!(a.ids().unwrap(), BTreeSet::from(["old".to_owned()]));
        assert!(a.set("old", false, "mac").unwrap());
        assert!(!a.set("old", false, "mac").unwrap());
        assert!(a.ids().unwrap().is_empty());
    }
}
