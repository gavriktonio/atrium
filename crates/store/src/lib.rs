//! SQLite storage shared by the hub's modules. Each module registers its own
//! migrations under a unique name, and they are applied once, in order.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::Connection;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("store lock poisoned")]
    Poisoned,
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

    /// Blocking access to the connection. Call from `spawn_blocking` in async code.
    pub fn conn(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| StoreError::Poisoned)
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
}
