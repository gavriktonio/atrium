//! The crawl's own bookkeeping in the hub's database: what each Notion page
//! and database looked like when last read (`knowledge_nodes`), the
//! knowledge sources and how their last crawl went (`knowledge_sources`),
//! and the incremental pass's cursor per account (`knowledge_cursors`).

use std::collections::HashMap;

use atrium_notion::content::ChildRef;
use atrium_store::{Db, Migration};
use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        name: "knowledge/0001_pages",
        sql: "CREATE TABLE knowledge_pages (
                  document_id TEXT PRIMARY KEY,
                  account TEXT NOT NULL,
                  page_id TEXT NOT NULL,
                  project TEXT NOT NULL,
                  last_edited TEXT NOT NULL,
                  render_version INTEGER NOT NULL,
                  ingested_at TEXT NOT NULL DEFAULT (datetime('now'))
              );",
    },
    Migration {
        name: "knowledge/0002_sources",
        sql: "DROP TABLE knowledge_pages;
              CREATE TABLE knowledge_nodes (
                  account TEXT NOT NULL,
                  node_id TEXT NOT NULL,
                  -- page | row | database
                  kind TEXT NOT NULL,
                  title TEXT NOT NULL DEFAULT '',
                  last_edited TEXT,
                  render_version INTEGER,
                  -- pages and rows: their child pages and databases (JSON);
                  -- databases: their rows' page ids (JSON).
                  children TEXT NOT NULL DEFAULT '[]',
                  data_sources TEXT NOT NULL DEFAULT '[]',
                  -- Where the last crawl placed it (JSON), if anywhere.
                  placement TEXT,
                  seen_at TEXT NOT NULL DEFAULT (datetime('now')),
                  PRIMARY KEY (account, node_id)
              );
              CREATE TABLE knowledge_sources (
                  id TEXT PRIMARY KEY,
                  account TEXT NOT NULL,
                  -- project | config | database
                  origin TEXT NOT NULL,
                  -- The source as configured (JSON), to tell when it changed.
                  spec TEXT NOT NULL,
                  -- ok | disabled | problem | unreadable | failed
                  state TEXT NOT NULL,
                  message TEXT,
                  limit_hit TEXT,
                  root_kind TEXT,
                  last_crawl TEXT,
                  updated_at TEXT NOT NULL DEFAULT (datetime('now'))
              );
              CREATE TABLE knowledge_cursors (
                  account TEXT PRIMARY KEY,
                  cursor TEXT NOT NULL
              );",
    },
];

/// The kind of document a page makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocKind {
    Page,
    /// A database row.
    Row,
}

impl DocKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DocKind::Page => "page",
            DocKind::Row => "row",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbRef {
    pub id: String,
    pub name: String,
}

/// Where a document sits: its source, depth below the source's root, the
/// document it is under, its breadcrumb path (titles from the source's
/// root down to itself) and, for a row, its database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placement {
    pub source: String,
    pub depth: usize,
    pub parent: Option<String>,
    pub path: Vec<String>,
    #[serde(default)]
    pub database: Option<DbRef>,
    pub kind: DocKind,
}

impl Placement {
    /// This placement as proposed to a page before its title is known:
    /// the path without its last segment.
    pub fn proposal(&self) -> Placement {
        let mut p = self.clone();
        p.path.pop();
        p
    }
}

/// A page, row or database as last read.
#[derive(Debug, Clone, Default)]
pub struct Node {
    pub kind: String,
    pub title: String,
    pub last_edited: Option<String>,
    pub render_version: Option<u32>,
    pub children: Vec<ChildRef>,
    /// Databases: their rows.
    pub rows: Vec<String>,
    pub data_sources: Vec<String>,
    pub placement: Option<Placement>,
}

pub type Nodes = HashMap<(String, String), Node>;

pub fn load_nodes(db: &Db) -> anyhow::Result<Nodes> {
    let conn = db.conn()?;
    let mut stmt = conn.prepare(
        "SELECT account, node_id, kind, title, last_edited, render_version, children,
                data_sources, placement FROM knowledge_nodes",
    )?;
    let rows = stmt.query_map([], |r| {
        let kind: String = r.get(2)?;
        let children: String = r.get(6)?;
        let placement: Option<String> = r.get(8)?;
        let (children, rows) = if kind == "database" {
            (
                Vec::new(),
                serde_json::from_str(&children).unwrap_or_default(),
            )
        } else {
            (
                serde_json::from_str(&children).unwrap_or_default(),
                Vec::new(),
            )
        };
        Ok((
            (r.get::<_, String>(0)?, r.get::<_, String>(1)?),
            Node {
                kind,
                title: r.get(3)?,
                last_edited: r.get(4)?,
                render_version: r.get(5)?,
                children,
                rows,
                data_sources: serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default(),
                placement: placement.and_then(|p| serde_json::from_str(&p).ok()),
            },
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn save_nodes(db: &Db, nodes: &[((String, String), Node)]) -> anyhow::Result<()> {
    let mut conn = db.conn()?;
    let tx = conn.transaction()?;
    for ((account, id), n) in nodes {
        let children = if n.kind == "database" {
            serde_json::to_string(&n.rows)?
        } else {
            serde_json::to_string(&n.children)?
        };
        tx.execute(
            "INSERT INTO knowledge_nodes (account, node_id, kind, title, last_edited, render_version,
                 children, data_sources, placement, seen_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, datetime('now'))
             ON CONFLICT(account, node_id) DO UPDATE SET kind = ?3, title = ?4, last_edited = ?5,
                 render_version = ?6, children = ?7, data_sources = ?8, placement = ?9,
                 seen_at = datetime('now')",
            params![
                account,
                id,
                n.kind,
                n.title,
                n.last_edited,
                n.render_version,
                children,
                serde_json::to_string(&n.data_sources)?,
                n.placement.as_ref().map(serde_json::to_string).transpose()?,
            ],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub fn delete_nodes(db: &Db, keys: &[(String, String)]) -> anyhow::Result<()> {
    let mut conn = db.conn()?;
    let tx = conn.transaction()?;
    for (account, id) in keys {
        tx.execute(
            "DELETE FROM knowledge_nodes WHERE account = ?1 AND node_id = ?2",
            params![account, id],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// One row of `knowledge_sources`.
#[derive(Debug, Clone)]
pub struct SourceRow {
    pub id: String,
    pub account: String,
    pub origin: String,
    pub spec: String,
    pub state: String,
    pub message: Option<String>,
    pub limit_hit: Option<String>,
    pub root_kind: Option<String>,
    pub last_crawl: Option<DateTime<Utc>>,
}

pub fn load_sources(db: &Db) -> anyhow::Result<Vec<SourceRow>> {
    let conn = db.conn()?;
    let mut stmt = conn.prepare(
        "SELECT id, account, origin, spec, state, message, limit_hit, root_kind, last_crawl
         FROM knowledge_sources ORDER BY id",
    )?;
    let rows = stmt.query_map([], |r| {
        let last: Option<String> = r.get(8)?;
        Ok(SourceRow {
            id: r.get(0)?,
            account: r.get(1)?,
            origin: r.get(2)?,
            spec: r.get(3)?,
            state: r.get(4)?,
            message: r.get(5)?,
            limit_hit: r.get(6)?,
            root_kind: r.get(7)?,
            last_crawl: last
                .and_then(|t| DateTime::parse_from_rfc3339(&t).ok())
                .map(|t| t.with_timezone(&Utc)),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Replaces the rows of `rows`' sources; with `prune`, every other source
/// is deleted.
pub fn save_sources(db: &Db, rows: &[SourceRow], prune: bool) -> anyhow::Result<()> {
    let mut conn = db.conn()?;
    let tx = conn.transaction()?;
    if prune {
        tx.execute("DELETE FROM knowledge_sources", [])?;
    }
    for s in rows {
        tx.execute(
            "INSERT INTO knowledge_sources (id, account, origin, spec, state, message, limit_hit,
                 root_kind, last_crawl, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, datetime('now'))
             ON CONFLICT(id) DO UPDATE SET account = ?2, origin = ?3, spec = ?4, state = ?5,
                 message = ?6, limit_hit = ?7, root_kind = ?8, last_crawl = ?9,
                 updated_at = datetime('now')",
            params![
                s.id,
                s.account,
                s.origin,
                s.spec,
                s.state,
                s.message,
                s.limit_hit,
                s.root_kind,
                s.last_crawl.map(|t| t.to_rfc3339()),
            ],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub fn cursor(db: &Db, account: &str) -> anyhow::Result<Option<DateTime<Utc>>> {
    let conn = db.conn()?;
    let c: Option<String> = conn
        .query_row(
            "SELECT cursor FROM knowledge_cursors WHERE account = ?1",
            [account],
            |r| r.get(0),
        )
        .optional()?;
    Ok(c.and_then(|t| DateTime::parse_from_rfc3339(&t).ok())
        .map(|t| t.with_timezone(&Utc)))
}

pub fn set_cursor(db: &Db, account: &str, at: DateTime<Utc>) -> anyhow::Result<()> {
    db.conn()?.execute(
        "INSERT INTO knowledge_cursors (account, cursor) VALUES (?1, ?2)
         ON CONFLICT(account) DO UPDATE SET cursor = ?2",
        params![account, at.to_rfc3339()],
    )?;
    Ok(())
}
