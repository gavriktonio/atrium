//! Audit log: one row for every write lifehub made to an external system.
//! Table created by [`crate::outbox::MIGRATIONS`].

use rusqlite::{Connection, params};

use crate::{Db, Result};

/// What was written, where. `detail` is free-form JSON (ids, diffs, undo hints).
#[derive(Debug, Clone, Copy)]
pub struct AuditRecord<'a> {
    /// Connector and account, e.g. `notion:work`.
    pub connector: &'a str,
    /// e.g. `task.create`, `page.update`.
    pub action: &'a str,
    /// The external object written, e.g. a Notion page id.
    pub target: Option<&'a str>,
    pub detail: Option<&'a serde_json::Value>,
}

/// A row read back from the audit log.
#[derive(Debug, Clone)]
pub struct AuditEntry {
    pub id: i64,
    pub at: String,
    pub connector: String,
    pub action: String,
    pub target: Option<String>,
    pub detail: Option<serde_json::Value>,
    pub outbox_id: Option<i64>,
}

/// Inserts an audit row on an existing connection or transaction, so it can
/// commit atomically with the change it records.
pub fn record(conn: &Connection, rec: &AuditRecord<'_>, outbox_id: Option<i64>) -> Result<i64> {
    let detail = rec.detail.map(serde_json::to_string).transpose()?;
    conn.execute(
        "INSERT INTO audit_log (connector, action, target, detail, outbox_id)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![rec.connector, rec.action, rec.target, detail, outbox_id],
    )?;
    Ok(conn.last_insert_rowid())
}

impl Db {
    /// Records an audit row on its own. Writes that go through the outbox are
    /// audited by [`crate::outbox::Outbox::complete`] instead.
    pub fn audit(&self, rec: &AuditRecord<'_>) -> Result<i64> {
        record(&*self.conn()?, rec, None)
    }

    /// The most recent audit rows, newest first.
    pub fn recent_audit(&self, limit: usize) -> Result<Vec<AuditEntry>> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, at, connector, action, target, detail, outbox_id
             FROM audit_log ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit as i64], |row| {
            Ok((
                AuditEntry {
                    id: row.get(0)?,
                    at: row.get(1)?,
                    connector: row.get(2)?,
                    action: row.get(3)?,
                    target: row.get(4)?,
                    detail: None,
                    outbox_id: row.get(6)?,
                },
                row.get::<_, Option<String>>(5)?,
            ))
        })?;
        rows.map(|row| {
            let (mut entry, detail) = row?;
            entry.detail = detail.as_deref().map(serde_json::from_str).transpose()?;
            Ok(entry)
        })
        .collect()
    }
}
