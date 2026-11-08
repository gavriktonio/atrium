//! SQLite storage shared by the hub's modules. Each module registers its own
//! migrations under a unique name, and they are applied once, in order.
//!
//! [`outbox`] and [`audit`] are the shared write path: every write to an
//! external system is enqueued in the outbox and recorded in the audit log.

pub mod audit;
pub mod outbox;

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("store lock poisoned")]
    Poisoned,
    #[error("invalid JSON payload: {0}")]
    Json(#[from] serde_json::Error),
    /// The claim is stale: the entry was reclaimed after its lease expired,
    /// or is already done or failed.
    #[error("outbox entry {0} is not claimed by this claim")]
    NotClaimed(i64),
    #[error("integrity check failed: {0}")]
    Integrity(String),
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// A named, append-only migration. Never edit one that has shipped; add a new one.
pub struct Migration {
    /// Globally unique, prefixed by module: `core/0001_init`, `kb/0001_documents`.
    pub name: &'static str,
    pub sql: &'static str,
}

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;
             CREATE TABLE IF NOT EXISTS schema_migrations (
                 name TEXT PRIMARY KEY,
                 applied_at TEXT NOT NULL DEFAULT (datetime('now'))
             );",
        )?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Applies migrations not yet recorded, in the given order.
    pub fn migrate(&self, migrations: &[Migration]) -> Result<()> {
        let mut conn = self.conn()?;
        let tx = conn.transaction()?;
        for m in migrations {
            let done: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE name = ?1)",
                [m.name],
                |row| row.get(0),
            )?;
            if !done {
                tracing::info!(migration = m.name, "applying migration");
                tx.execute_batch(m.sql)?;
                tx.execute("INSERT INTO schema_migrations (name) VALUES (?1)", [m.name])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Writes a consistent copy of the database to `dest` with SQLite's
    /// online backup API, while other connections keep reading and writing.
    /// The copy uses the rollback journal (a single self-contained file) and
    /// is integrity-checked before this returns.
    pub fn backup_to(&self, dest: &Path) -> Result<()> {
        let mut dst = Connection::open(dest)?;
        {
            let conn = self.conn()?;
            let backup = Backup::new(&conn, &mut dst)?;
            backup.run_to_completion(256, Duration::from_millis(10), None)?;
        }
        dst.pragma_update(None, "journal_mode", "DELETE")?;
        integrity_check(&dst)
    }

    /// Blocking access to the connection. Call from `spawn_blocking` in async code.
    pub fn conn(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| StoreError::Poisoned)
    }
}

/// What [`verify`] found in a database file.
#[derive(Debug)]
pub struct VerifyReport {
    /// Applied migrations, in the order they were applied.
    pub migrations: Vec<String>,
}

/// Opens a database file read-only, runs `PRAGMA integrity_check` and lists
/// its applied migrations. Used to test backups without touching them.
pub fn verify(path: &Path) -> Result<VerifyReport> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    integrity_check(&conn)?;
    let mut stmt = conn.prepare("SELECT name FROM schema_migrations ORDER BY rowid")?;
    let migrations = stmt
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(VerifyReport { migrations })
}

fn integrity_check(conn: &Connection) -> Result<()> {
    let result: String = conn.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    if result == "ok" {
        Ok(())
    } else {
        Err(StoreError::Integrity(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_apply_once() {
        let db = Db::open_in_memory().unwrap();
        let m = [Migration {
            name: "test/0001",
            sql: "CREATE TABLE t (x INTEGER);",
        }];
        db.migrate(&m).unwrap();
        db.migrate(&m).unwrap();
        let n: i64 = db
            .conn()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn backup_produces_a_verified_copy() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("live.sqlite")).unwrap();
        db.migrate(&[Migration {
            name: "test/0001",
            sql: "CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (42);",
        }])
        .unwrap();

        let dest = dir.path().join("copy.sqlite");
        db.backup_to(&dest).unwrap();

        let report = verify(&dest).unwrap();
        assert_eq!(report.migrations, ["test/0001"]);
        let copy = Connection::open(&dest).unwrap();
        let x: i64 = copy.query_row("SELECT x FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(x, 42);
        let mode: String = copy
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "delete");
    }
}
