//! The local task cache: every task of every mapped data source, copied by
//! [`crate::sync`] so reads such as `today` never wait for Notion. Notion
//! stays the source of truth (ADR 0001); this is only a cache.
//!
//! Rows are keyed by the task's [`SourceRef`]. The columns hold the fields
//! reads filter on, and `task` the full canonical [`Task`] as JSON, so
//! nothing is lost. Each write stamps rows with a sequence number, so a full
//! sync can drop exactly the rows it did not see (see [`Cache::finish_full`]),
//! and the hub's own writes also record theirs in `local_seq`, so a sync
//! response fetched before such a write cannot undo it (see [`Cache::apply`]).
//!
//! Each task also gets a short key, `<prefix>-<n>` (`VOP-42`): `n` counts up
//! per database and is never reused, the prefix names the database. Keys
//! live in their own tables, which the cache never deletes from, so a task
//! keeps its key through edits, project moves, a remapped database or a
//! full resync, and a deleted task's key never moves to another task. A
//! database is numbered at the end of its first full pass, oldest task
//! first; later tasks get the next number as they arrive.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, bail};
use atrium_core::api::{PropertyInfo, StatusOption};
use atrium_core::config::Config;
use atrium_core::connector::{Cursor, TaskChanges};
use atrium_core::model::{
    AccountId, ContainerRef, PersonId, ProjectId, SourceRef, Task, TaskSize, TaskStatus,
};
use atrium_store::{Db, Migration};
use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use clap::Subcommand;
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde::{Deserialize, Serialize};

use crate::registry::Registry;

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        name: "tasks/0001_cache",
        sql: "CREATE TABLE tasks (
              connector TEXT NOT NULL,
              account TEXT NOT NULL,
              container_id TEXT NOT NULL,
              external_id TEXT NOT NULL,
              title TEXT NOT NULL,
              title_lower TEXT NOT NULL,
              status TEXT,
              priority TEXT,
              due TEXT,
              project TEXT,
              assignees TEXT NOT NULL,
              url TEXT,
              updated_at TEXT NOT NULL,
              task TEXT NOT NULL,
              seq INTEGER NOT NULL,
              PRIMARY KEY (connector, account, container_id, external_id)
          );
          CREATE INDEX tasks_due ON tasks (due, updated_at);
          CREATE INDEX tasks_container_seq ON tasks (connector, account, container_id, seq);
          CREATE TABLE task_seq (
              id INTEGER PRIMARY KEY CHECK (id = 1),
              value INTEGER NOT NULL
          );
          INSERT INTO task_seq (id, value) VALUES (1, 0);
          CREATE TABLE task_sync_state (
              connector TEXT NOT NULL,
              account TEXT NOT NULL,
              container_id TEXT NOT NULL,
              cursor TEXT,
              maps_assignee INTEGER,
              last_success_at TEXT,
              last_error TEXT,
              last_error_at TEXT,
              last_full_sync_at TEXT,
              directory TEXT,
              PRIMARY KEY (connector, account, container_id)
          );",
    },
    // The sequence number of the hub's own last write to the row (NULL if
    // the hub never wrote it), so a sync pass that started earlier leaves
    // it alone.
    Migration {
        name: "tasks/0002_local_seq",
        sql: "ALTER TABLE tasks ADD COLUMN local_seq INTEGER;",
    },
    // Task keys (see the module docs). `title` is the task's latest title,
    // for messages about a key whose task is gone.
    Migration {
        name: "tasks/0003_keys",
        sql: "CREATE TABLE task_keys (
              connector TEXT NOT NULL,
              account TEXT NOT NULL,
              container_id TEXT NOT NULL,
              external_id TEXT NOT NULL,
              n INTEGER NOT NULL,
              title TEXT NOT NULL,
              PRIMARY KEY (connector, account, container_id, external_id),
              UNIQUE (connector, account, container_id, n)
          );
          CREATE TABLE task_key_spaces (
              connector TEXT NOT NULL,
              account TEXT NOT NULL,
              container_id TEXT NOT NULL,
              next_n INTEGER NOT NULL DEFAULT 1,
              ready INTEGER NOT NULL DEFAULT 0,
              PRIMARY KEY (connector, account, container_id)
          );
          CREATE TABLE task_key_prefixes (
              prefix TEXT PRIMARY KEY COLLATE NOCASE,
              connector TEXT NOT NULL,
              account TEXT NOT NULL,
              container_id TEXT NOT NULL,
              is_primary INTEGER NOT NULL
          );",
    },
    // The database's status options and properties ([`Fields`], JSON),
    // from its last successful sync.
    Migration {
        name: "tasks/0004_fields",
        sql: "ALTER TABLE task_sync_state ADD COLUMN fields TEXT;",
    },
];

/// What the hub knows of a database's fields: its status options and
/// properties, as its mapping reads them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Fields {
    #[serde(default)]
    pub statuses: Vec<StatusOption>,
    #[serde(default)]
    pub properties: Vec<PropertyInfo>,
}

/// A database's key prefix (`VOP`). Old prefixes stay as aliases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyPrefix {
    pub prefix: String,
    pub container: ContainerRef,
    pub primary: bool,
}

/// A database whose tasks need a key prefix: its name, and the prefix its
/// mapping asks for, if any.
#[derive(Debug, Clone)]
pub struct PrefixWant {
    pub container: ContainerRef,
    pub name: String,
    pub explicit: Option<String>,
}

/// The task a key's number stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keyed {
    pub source: SourceRef,
    /// Its latest title.
    pub title: String,
    /// Still in the cache (not deleted or trashed in its source).
    pub live: bool,
}

/// Whether `p` can be a key prefix: 1–6 ASCII letters.
pub fn valid_prefix(p: &str) -> bool {
    (1..=6).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphabetic())
}

/// Prefixes to try for a database called `name`: its first 3, 4, 5 and 6
/// letters, then the first 3 plus B, C, ... Z.
fn prefix_candidates(name: &str) -> Vec<String> {
    let letters: String = name
        .chars()
        .filter(char::is_ascii_alphabetic)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let letters = if letters.is_empty() {
        "T".to_owned()
    } else {
        letters
    };
    let base: String = letters.chars().take(3).collect();
    let mut out: Vec<String> = (3..=6)
        .filter(|&n| n <= letters.len())
        .map(|n| letters[..n].to_owned())
        .collect();
    if out.is_empty() {
        out.push(letters);
    }
    out.extend(('B'..='Z').map(|c| format!("{base}{c}")));
    out
}

/// Which cached tasks a read returns. Every field narrows the result; the
/// defaults return all open tasks.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskFilter {
    /// Only these accounts (empty = all). Callers enforcing per-account
    /// token scopes must pass the allowed accounts, never an empty list.
    pub accounts: Vec<AccountId>,
    /// Only these containers (empty = all).
    pub containers: Vec<ContainerRef>,
    pub project: Option<ProjectId>,
    /// Leave out tasks of these projects (archived ones).
    pub exclude_projects: Vec<ProjectId>,
    /// Tasks whose assignees include this person.
    pub assignee: Option<PersonId>,
    pub due_on_or_before: Option<NaiveDate>,
    pub due_on_or_after: Option<NaiveDate>,
    /// `Some(true)`: only tasks with a due date; `Some(false)`: only without.
    pub has_due: Option<bool>,
    /// Done and cancelled tasks are left out unless this is set.
    pub include_done: bool,
    /// Case-insensitive substring of the title.
    pub text: Option<String>,
    /// Only tasks of this size.
    pub size: Option<TaskSize>,
    /// Only the subtasks of this task.
    pub parent: Option<SourceRef>,
    /// Only tasks without a parent.
    pub top_level: bool,
    /// `Some(true)`: only tasks a still open task blocks; `Some(false)`:
    /// only tasks nothing open blocks (ADR 0028).
    pub blocked: Option<bool>,
    pub limit: Option<usize>,
}

/// One container's sync state, for diagnostics.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct SyncStatus {
    pub container: ContainerRef,
    pub cursor: Option<Cursor>,
    /// Whether the container's mapping has an assignee field (`None` until
    /// the first successful sync).
    pub maps_assignee: Option<bool>,
    pub last_success_at: Option<DateTime<Utc>>,
    /// The error of the last attempt; cleared by the next success.
    pub last_error: Option<String>,
    pub last_error_at: Option<DateTime<Utc>>,
    pub last_full_sync_at: Option<DateTime<Utc>>,
    /// Fingerprint of the people/project directory the last full sync
    /// resolved assignees and projects with.
    pub directory: Option<String>,
    /// Cached tasks in the container.
    pub tasks: usize,
}

/// The cache's write sequence at one point in time (see [`Cache::mark`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark(i64);

#[derive(Clone)]
pub struct Cache {
    db: Db,
}

fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn parse_ts(s: Option<String>) -> Option<DateTime<Utc>> {
    s.and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
        .map(|t| t.with_timezone(&Utc))
}

/// A canonical enum as its serde name (`in_progress`, `high`, ...).
fn enum_str<T: Serialize>(v: &Option<T>) -> anyhow::Result<Option<String>> {
    v.as_ref()
        .map(|v| match serde_json::to_value(v)? {
            serde_json::Value::String(s) => Ok(s),
            other => bail!("unexpected enum value {other}"),
        })
        .transpose()
}

fn next_seq(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row(
        "UPDATE task_seq SET value = value + 1 WHERE id = 1 RETURNING value",
        [],
        |r| r.get(0),
    )
}

/// How far the hub follows parents and subtasks, in case a relation loops.
pub const MAX_DEPTH: usize = 32;

/// The cached task, inside the caller's transaction.
fn row(conn: &Connection, s: &SourceRef) -> anyhow::Result<Option<Task>> {
    let c = &s.container;
    let json: Option<String> = conn
        .query_row(
            "SELECT task FROM tasks
             WHERE connector = ?1 AND account = ?2 AND container_id = ?3 AND external_id = ?4",
            params![c.connector, c.account, c.container_id, s.external_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(json.and_then(|j| serde_json::from_str(&j).ok()))
}

/// Changes a cached task in place, as `writer`; false when it is not
/// cached, or when a sync's change did not apply (see [`upsert_row`]).
fn edit(
    conn: &Connection,
    s: &SourceRef,
    seq: i64,
    writer: Writer,
    f: impl FnOnce(&mut Task),
) -> anyhow::Result<bool> {
    let Some(mut t) = row(conn, s)? else {
        return Ok(false);
    };
    f(&mut t);
    let wrote = upsert_row(conn, &t, seq, writer)?;
    Ok(wrote || matches!(writer, Writer::Hub))
}

/// After `source` changed from `old` to `new` (None when absent), makes
/// the tasks on the other side of its dependencies agree with it, as
/// Notion's two-way relation does (ADR 0028): a task it no longer names
/// lets go of it, one it now names takes it. Notion does not count that
/// other side as an edit, so a sync never fetches it; the sync applies
/// this too. Returns the tasks that changed.
fn link_dependencies(
    conn: &Connection,
    source: &SourceRef,
    old: Option<&Task>,
    new: Option<&Task>,
    seq: i64,
    writer: Writer,
) -> anyhow::Result<Vec<SourceRef>> {
    let id = source.external_id.as_str();
    let at = |id: &str| SourceRef {
        container: source.container.clone(),
        external_id: id.to_owned(),
    };
    let mut out = Vec::new();
    let side = |t: Option<&Task>, blocked_by: bool| -> Vec<String> {
        t.map_or_else(Vec::new, |t| {
            if blocked_by {
                t.blocked_by.clone()
            } else {
                t.blocking.clone()
            }
        })
    };
    for blocked_by in [true, false] {
        let (had, has) = (side(old, blocked_by), side(new, blocked_by));
        // The side of the other task that names this one.
        fn other(t: &mut Task, blocked_by: bool) -> &mut Vec<String> {
            if blocked_by {
                &mut t.blocking
            } else {
                &mut t.blocked_by
            }
        }
        for x in had.iter().filter(|x| !has.contains(x)) {
            if edit(conn, &at(x), seq, writer, |t| {
                other(t, blocked_by).retain(|y| y != id)
            })? && !out.contains(&at(x))
            {
                out.push(at(x));
            }
        }
        for x in has.iter().filter(|x| !had.contains(x)) {
            let added = edit(conn, &at(x), seq, writer, |t| {
                let o = other(t, blocked_by);
                if !o.iter().any(|y| y == id) {
                    o.push(id.to_owned());
                }
            })?;
            if added && !out.contains(&at(x)) {
                out.push(at(x));
            }
        }
    }
    Ok(out)
}

/// After the hub wrote a task (`new`, None when deleted), makes its old
/// and new parent and its old and new subtasks agree with it, as Notion's
/// two-way relation does. Returns every other task whose subtask tree
/// changed: those, and the tasks above the task.
fn relink(
    conn: &Connection,
    source: &SourceRef,
    old: Option<&Task>,
    new: Option<&Task>,
    seq: i64,
) -> anyhow::Result<Vec<SourceRef>> {
    let id = source.external_id.as_str();
    let at = |id: &str| SourceRef {
        container: source.container.clone(),
        external_id: id.to_owned(),
    };
    let mut out = Vec::new();
    let (was, now) = (
        old.and_then(|t| t.parent.as_deref()),
        new.and_then(|t| t.parent.as_deref()),
    );
    if was != now {
        if let Some(p) = was
            && edit(conn, &at(p), seq, Writer::Hub, |t| {
                t.subtasks.retain(|x| x != id)
            })?
        {
            out.push(at(p));
        }
        if let Some(p) = now
            && edit(conn, &at(p), seq, Writer::Hub, |t| {
                if !t.subtasks.iter().any(|x| x == id) {
                    t.subtasks.push(id.to_owned());
                }
            })?
        {
            out.push(at(p));
        }
    }
    let (had, has) = (
        old.map_or(&[][..], |t| &t.subtasks[..]),
        new.map_or(&[][..], |t| &t.subtasks[..]),
    );
    for s in had.iter().filter(|s| !has.contains(s)) {
        if edit(conn, &at(s), seq, Writer::Hub, |t| {
            if t.parent.as_deref() == Some(id) {
                t.parent = None;
            }
        })? {
            out.push(at(s));
        }
    }
    for s in has.iter().filter(|s| !had.contains(s)) {
        // A subtask has one parent: it leaves the one it had.
        if let Some(p) = row(conn, &at(s))?.and_then(|t| t.parent)
            && p != id
            && edit(conn, &at(&p), seq, Writer::Hub, |t| {
                t.subtasks.retain(|x| x != s)
            })?
        {
            out.push(at(&p));
        }
        if edit(conn, &at(s), seq, Writer::Hub, |t| {
            t.parent = Some(id.to_owned())
        })? {
            out.push(at(s));
        }
    }
    for x in link_dependencies(conn, source, old, new, seq, Writer::Hub)? {
        if !out.contains(&x) {
            out.push(x);
        }
    }
    // Finishing or reopening it blocks or frees the tasks it holds up.
    let closed = |t: Option<&Task>| {
        t.is_some_and(|t| matches!(t.status, Some(TaskStatus::Done | TaskStatus::Cancelled)))
    };
    if closed(old) != closed(new) {
        for x in new.map_or(&[][..], |t| &t.blocking[..]) {
            if !out.contains(&at(x)) {
                out.push(at(x));
            }
        }
    }
    // Every task above it counts its progress anew.
    for start in [was, now].into_iter().flatten() {
        let mut next = Some(start.to_owned());
        for _ in 0..MAX_DEPTH {
            let Some(p) = next.take().filter(|p| p != id) else {
                break;
            };
            let s = at(&p);
            next = row(conn, &s)?.and_then(|t| t.parent);
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }
    out.retain(|s| s != source);
    Ok(out)
}

/// Who writes a row: the hub after its own write, or a sync pass.
#[derive(Clone, Copy)]
enum Writer {
    Hub,
    /// A sync pass that started at this mark.
    Sync(Mark),
}

/// Writes one task. A row only moves forward in time: an older copy (e.g.
/// a sync page fetched before the hub's own write) does not replace a newer
/// one, but still gets the new `seq`, since the task was seen.
///
/// Notion's edit times are only precise to the minute, so an equal time
/// with other content usually means a newer edit and replaces the row,
/// except over a hub write made after the sync pass started: that pass may
/// have fetched the page before the write, so only a strictly newer copy
/// replaces it. Returns whether the task's content changed (new, or
/// different).
fn upsert_row(conn: &Connection, task: &Task, seq: i64, writer: Writer) -> anyhow::Result<bool> {
    let s = &task.source;
    let c = &s.container;
    conn.execute(
        "UPDATE tasks SET seq = ?5
         WHERE connector = ?1 AND account = ?2 AND container_id = ?3 AND external_id = ?4",
        params![c.connector, c.account, c.container_id, s.external_id, seq],
    )?;
    let (local_seq, pass_start) = match writer {
        Writer::Hub => (Some(seq), None),
        Writer::Sync(Mark(start)) => (None, Some(start)),
    };
    let changed = conn.execute(
        "INSERT INTO tasks (connector, account, container_id, external_id, title, title_lower,
                            status, priority, due, project, assignees, url, updated_at, task, seq,
                            local_seq)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
         ON CONFLICT (connector, account, container_id, external_id) DO UPDATE SET
             title = excluded.title, title_lower = excluded.title_lower,
             status = excluded.status, priority = excluded.priority, due = excluded.due,
             project = excluded.project, assignees = excluded.assignees, url = excluded.url,
             updated_at = excluded.updated_at, task = excluded.task, seq = excluded.seq,
             local_seq = COALESCE(excluded.local_seq, tasks.local_seq)
         WHERE excluded.updated_at > tasks.updated_at
            OR (excluded.updated_at = tasks.updated_at AND excluded.task IS NOT tasks.task
                AND (?17 IS NULL OR tasks.local_seq IS NULL OR tasks.local_seq <= ?17))",
        params![
            c.connector,
            c.account,
            c.container_id,
            s.external_id,
            task.title,
            task.title.to_lowercase(),
            enum_str(&task.status)?,
            enum_str(&task.priority)?,
            task.due.map(|d| d.to_string()),
            task.project,
            serde_json::to_string(&task.assignees)?,
            task.url,
            ts(task.updated_at),
            serde_json::to_string(task)?,
            seq,
            local_seq,
            pass_start,
        ],
    )?;
    if let Writer::Hub = writer {
        // Stamped even when the content is unchanged, so a sync response
        // fetched before this write still cannot replace it.
        conn.execute(
            "UPDATE tasks SET local_seq = ?5
             WHERE connector = ?1 AND account = ?2 AND container_id = ?3 AND external_id = ?4",
            params![c.connector, c.account, c.container_id, s.external_id, seq],
        )?;
    }
    key_task(conn, task, changed > 0)?;
    Ok(changed > 0)
}

/// Keeps `task`'s key current, inside the caller's transaction: refreshes
/// its title when the content changed, and gives it the next number if it
/// has none and its database is numbered.
fn key_task(conn: &Connection, task: &Task, changed: bool) -> rusqlite::Result<()> {
    let s = &task.source;
    let c = &s.container;
    let keyed = conn
        .query_row(
            "SELECT 1 FROM task_keys
             WHERE connector = ?1 AND account = ?2 AND container_id = ?3 AND external_id = ?4",
            params![c.connector, c.account, c.container_id, s.external_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if keyed {
        if changed {
            conn.execute(
                "UPDATE task_keys SET title = ?5
                 WHERE connector = ?1 AND account = ?2 AND container_id = ?3 AND external_id = ?4",
                params![
                    c.connector,
                    c.account,
                    c.container_id,
                    s.external_id,
                    task.title
                ],
            )?;
        }
        return Ok(());
    }
    let n: Option<i64> = conn
        .query_row(
            "UPDATE task_key_spaces SET next_n = next_n + 1
             WHERE connector = ?1 AND account = ?2 AND container_id = ?3 AND ready = 1
             RETURNING next_n - 1",
            params![c.connector, c.account, c.container_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(n) = n {
        conn.execute(
            "INSERT INTO task_keys (connector, account, container_id, external_id, n, title)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                c.connector,
                c.account,
                c.container_id,
                s.external_id,
                n,
                task.title
            ],
        )?;
    }
    Ok(())
}

/// Numbers every unkeyed task of `c`, oldest first (by creation time, then
/// id), and marks the database numbered, so later tasks are keyed as they
/// arrive. Run at the end of each full pass; a no-op once all have keys.
fn number_container(conn: &Connection, c: &ContainerRef) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO task_key_spaces (connector, account, container_id) VALUES (?1, ?2, ?3)
         ON CONFLICT DO NOTHING",
        params![c.connector, c.account, c.container_id],
    )?;
    let unkeyed: Vec<(String, String)> = {
        let mut stmt = conn.prepare(
            "SELECT t.external_id, t.title FROM tasks t
             WHERE t.connector = ?1 AND t.account = ?2 AND t.container_id = ?3
               AND NOT EXISTS (SELECT 1 FROM task_keys k
                               WHERE k.connector = t.connector AND k.account = t.account
                                 AND k.container_id = t.container_id
                                 AND k.external_id = t.external_id)
             ORDER BY julianday(json_extract(t.task, '$.created_at')) IS NULL,
                      julianday(json_extract(t.task, '$.created_at')), t.external_id",
        )?;
        stmt.query_map(params![c.connector, c.account, c.container_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    let mut n: i64 = conn.query_row(
        "SELECT next_n FROM task_key_spaces
         WHERE connector = ?1 AND account = ?2 AND container_id = ?3",
        params![c.connector, c.account, c.container_id],
        |r| r.get(0),
    )?;
    for (external_id, title) in unkeyed {
        conn.execute(
            "INSERT INTO task_keys (connector, account, container_id, external_id, n, title)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                c.connector,
                c.account,
                c.container_id,
                external_id,
                n,
                title
            ],
        )?;
        n += 1;
    }
    conn.execute(
        "UPDATE task_key_spaces SET next_n = ?4, ready = 1
         WHERE connector = ?1 AND account = ?2 AND container_id = ?3",
        params![c.connector, c.account, c.container_id, n],
    )?;
    Ok(())
}

fn ensure_state(conn: &Connection, c: &ContainerRef) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT INTO task_sync_state (connector, account, container_id) VALUES (?1, ?2, ?3)
         ON CONFLICT DO NOTHING",
        params![c.connector, c.account, c.container_id],
    )
}

/// SQL conditions and their parameters, joined with AND.
#[derive(Default)]
struct Where {
    clauses: Vec<String>,
    params: Vec<SqlValue>,
}

impl Where {
    fn push(&mut self, clause: &str, params: impl IntoIterator<Item = SqlValue>) {
        self.clauses.push(clause.to_owned());
        self.params.extend(params);
    }

    fn text(s: &str) -> SqlValue {
        SqlValue::Text(s.to_owned())
    }

    fn accounts(&mut self, accounts: &[AccountId]) {
        if !accounts.is_empty() {
            let marks = vec!["?"; accounts.len()].join(", ");
            self.push(
                &format!("t.account IN ({marks})"),
                accounts.iter().map(|a| Self::text(a)),
            );
        }
    }

    fn exclude_projects(&mut self, projects: &[ProjectId]) {
        if !projects.is_empty() {
            let marks = vec!["?"; projects.len()].join(", ");
            self.push(
                &format!("(t.project IS NULL OR t.project NOT IN ({marks}))"),
                projects.iter().map(|p| Self::text(p)),
            );
        }
    }

    fn open(&mut self) {
        self.push(
            "(t.status IS NULL OR t.status NOT IN ('done', 'cancelled'))",
            [],
        );
    }

    fn sql(&self) -> String {
        if self.clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", self.clauses.join(" AND "))
        }
    }
}

impl Cache {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// Applies one batch of changes to `container` in one transaction:
    /// upserts, removals and the new cursor. `pass_start` is the [`Mark`]
    /// taken before the sync pass fetched anything: rows the hub wrote
    /// since then are only replaced by a strictly newer copy, and never
    /// removed (see [`upsert_row`]). Returns how many cached tasks actually
    /// changed (added, edited or removed).
    pub fn apply(
        &self,
        container: &ContainerRef,
        changes: &TaskChanges,
        pass_start: Mark,
    ) -> anyhow::Result<usize> {
        let outside = changes
            .upserted
            .iter()
            .map(|t| &t.source)
            .chain(&changes.removed)
            .find(|s| &s.container != container);
        if let Some(s) = outside {
            bail!("{s:?} is not in container {container:?}");
        }
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        let seq = next_seq(&tx)?;
        let mut changed = 0;
        let mut relatives = Vec::new();
        for task in &changes.upserted {
            let old = row(&tx, &task.source)?;
            let writer = Writer::Sync(pass_start);
            if upsert_row(&tx, task, seq, writer)? {
                changed += 1;
                for x in
                    link_dependencies(&tx, &task.source, old.as_ref(), Some(task), seq, writer)?
                {
                    if !relatives.contains(&x) {
                        relatives.push(x);
                    }
                }
            }
        }
        changed += relatives.len();
        for s in &changes.removed {
            changed += tx.execute(
                "DELETE FROM tasks
                 WHERE connector = ?1 AND account = ?2 AND container_id = ?3 AND external_id = ?4
                   AND (local_seq IS NULL OR local_seq <= ?5)",
                params![
                    container.connector,
                    container.account,
                    container.container_id,
                    s.external_id,
                    pass_start.0
                ],
            )?;
        }
        ensure_state(&tx, container)?;
        tx.execute(
            "UPDATE task_sync_state SET cursor = ?4
             WHERE connector = ?1 AND account = ?2 AND container_id = ?3",
            params![
                container.connector,
                container.account,
                container.container_id,
                changes.cursor
            ],
        )?;
        tx.commit()?;
        Ok(changed)
    }

    /// Writes one task as the hub's own write, leaving its relatives as
    /// they are; the hub's writes use [`Cache::upsert_linked`].
    #[cfg(test)]
    pub fn upsert(&self, task: &Task) -> anyhow::Result<()> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        let seq = next_seq(&tx)?;
        upsert_row(&tx, task, seq, Writer::Hub)?;
        tx.commit()?;
        Ok(())
    }

    /// Writes one task right after the hub created or updated it, so it is
    /// visible before the next sync, and makes its parent and subtasks agree
    /// with it (see [`relink`]). Returns the other tasks that changed with
    /// it, or whose progress did.
    pub fn upsert_linked(&self, task: &Task) -> anyhow::Result<Vec<SourceRef>> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        let old = row(&tx, &task.source)?;
        let seq = next_seq(&tx)?;
        upsert_row(&tx, task, seq, Writer::Hub)?;
        let relatives = relink(&tx, &task.source, old.as_ref(), Some(task), seq)?;
        tx.commit()?;
        Ok(relatives)
    }

    /// Drops one task right after the hub deleted it, and takes it out of
    /// its parent's subtasks and its subtasks' parent. Returns the tasks that changed with it.
    pub fn remove_linked(&self, source: &SourceRef) -> anyhow::Result<Vec<SourceRef>> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        let old = row(&tx, source)?;
        let c = &source.container;
        tx.execute(
            "DELETE FROM tasks
             WHERE connector = ?1 AND account = ?2 AND container_id = ?3 AND external_id = ?4",
            params![c.connector, c.account, c.container_id, source.external_id],
        )?;
        let seq = next_seq(&tx)?;
        let relatives = relink(&tx, source, old.as_ref(), None, seq)?;
        tx.commit()?;
        Ok(relatives)
    }

    /// The cached tasks among `sources`, by source.
    pub fn get_many<'a>(
        &self,
        sources: impl IntoIterator<Item = &'a SourceRef>,
    ) -> anyhow::Result<HashMap<SourceRef, Task>> {
        let conn = self.db.conn()?;
        let mut out = HashMap::new();
        for s in sources {
            if !out.contains_key(s)
                && let Some(t) = row(&conn, s)?
            {
                out.insert(s.clone(), t);
            }
        }
        Ok(out)
    }

    #[allow(dead_code, reason = "read by the task routes added in M4")]
    pub fn get(&self, source: &SourceRef) -> anyhow::Result<Option<Task>> {
        let c = &source.container;
        let json: Option<String> = self
            .db
            .conn()?
            .query_row(
                "SELECT task FROM tasks
                 WHERE connector = ?1 AND account = ?2 AND container_id = ?3 AND external_id = ?4",
                params![c.connector, c.account, c.container_id, source.external_id],
                |r| r.get(0),
            )
            .optional()?;
        json.map(|j| serde_json::from_str(&j).context("cached task"))
            .transpose()
    }

    /// Tasks matching `filter`, by due date (none last), then most recently
    /// updated.
    pub fn query(&self, filter: &TaskFilter) -> anyhow::Result<Vec<Task>> {
        let mut w = Where::default();
        w.accounts(&filter.accounts);
        if !filter.containers.is_empty() {
            let one = "(t.connector = ? AND t.account = ? AND t.container_id = ?)";
            let any = vec![one; filter.containers.len()].join(" OR ");
            w.push(
                &format!("({any})"),
                filter.containers.iter().flat_map(|c| {
                    [&c.connector, &c.account, &c.container_id].map(|s| Where::text(s))
                }),
            );
        }
        if let Some(p) = &filter.project {
            w.push("t.project = ?", [Where::text(p)]);
        }
        w.exclude_projects(&filter.exclude_projects);
        if let Some(a) = &filter.assignee {
            w.push(
                "EXISTS (SELECT 1 FROM json_each(t.assignees) WHERE value = ?)",
                [Where::text(a)],
            );
        }
        if let Some(d) = filter.due_on_or_before {
            w.push("t.due <= ?", [SqlValue::Text(d.to_string())]);
        }
        if let Some(d) = filter.due_on_or_after {
            w.push("t.due >= ?", [SqlValue::Text(d.to_string())]);
        }
        match filter.has_due {
            Some(true) => w.push("t.due IS NOT NULL", []),
            Some(false) => w.push("t.due IS NULL", []),
            None => {}
        }
        if !filter.include_done {
            w.open();
        }
        if let Some(size) = enum_str(&filter.size)? {
            w.push("json_extract(t.task, '$.size') = ?", [SqlValue::Text(size)]);
        }
        if let Some(p) = &filter.parent {
            let c = &p.container;
            w.push(
                "t.connector = ? AND t.account = ? AND t.container_id = ?
                 AND json_extract(t.task, '$.parent') = ?",
                [&c.connector, &c.account, &c.container_id, &p.external_id].map(|s| Where::text(s)),
            );
        }
        if filter.top_level {
            w.push("json_extract(t.task, '$.parent') IS NULL", []);
        }
        if let Some(blocked) = filter.blocked {
            // A blocker is in the task's own database.
            let open_blocker = "EXISTS (SELECT 1 FROM json_each(t.task, '$.blocked_by') j
                 JOIN tasks b ON b.connector = t.connector AND b.account = t.account
                  AND b.container_id = t.container_id AND b.external_id = j.value
                 WHERE b.status IS NULL OR b.status NOT IN ('done', 'cancelled'))";
            if blocked {
                w.push(open_blocker, []);
            } else {
                w.push(&format!("NOT {open_blocker}"), []);
            }
        }
        if let Some(text) = filter.text.as_deref().map(str::trim)
            && !text.is_empty()
        {
            w.push(
                "instr(t.title_lower, ?) > 0",
                [SqlValue::Text(text.to_lowercase())],
            );
        }
        self.select(w, filter.limit)
    }

    /// Open tasks due on or before `today` that are `me`'s: assigned to
    /// `me`, or unassigned in a data source whose mapping has no assignee
    /// field (a personal database). Unassigned tasks in databases that do
    /// have one are left out. With `me = None`, every open task due today or
    /// earlier. `accounts` and `exclude_projects` as in [`TaskFilter`].
    pub fn today(
        &self,
        me: Option<&str>,
        today: NaiveDate,
        accounts: &[AccountId],
        exclude_projects: &[ProjectId],
    ) -> anyhow::Result<Vec<Task>> {
        let mut w = Where::default();
        w.accounts(accounts);
        w.exclude_projects(exclude_projects);
        w.open();
        w.push("t.due <= ?", [SqlValue::Text(today.to_string())]);
        if let Some(me) = me {
            // A container not synced yet counts as having an assignee field.
            w.push(
                "(EXISTS (SELECT 1 FROM json_each(t.assignees) WHERE value = ?)
                  OR (t.assignees = '[]' AND COALESCE(s.maps_assignee, 1) = 0))",
                [Where::text(me)],
            );
        }
        self.select(w, None)
    }

    fn select(&self, mut w: Where, limit: Option<usize>) -> anyhow::Result<Vec<Task>> {
        let limit_sql = match limit {
            Some(n) => {
                w.params
                    .push(SqlValue::Integer(n.try_into().unwrap_or(i64::MAX)));
                "LIMIT ?"
            }
            None => "",
        };
        let sql = format!(
            "SELECT t.task FROM tasks t
             LEFT JOIN task_sync_state s
                 ON s.connector = t.connector AND s.account = t.account
                AND s.container_id = t.container_id
             {}
             ORDER BY t.due IS NULL, t.due, t.updated_at DESC, t.external_id
             {limit_sql}",
            w.sql()
        );
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(&w.params), |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for json in rows {
            match serde_json::from_str(&json?) {
                Ok(t) => out.push(t),
                // A row from an incompatible older version: skip it; the next
                // full sync rewrites it.
                Err(e) => tracing::warn!(error = %e, "unreadable cached task"),
            }
        }
        Ok(out)
    }

    /// The sync state of every container that has one.
    pub fn sync_status(&self) -> anyhow::Result<Vec<SyncStatus>> {
        self.states(None)
    }

    pub fn state(&self, container: &ContainerRef) -> anyhow::Result<Option<SyncStatus>> {
        Ok(self.states(Some(container))?.pop())
    }

    fn states(&self, only: Option<&ContainerRef>) -> anyhow::Result<Vec<SyncStatus>> {
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare(
            "SELECT s.connector, s.account, s.container_id, s.cursor, s.maps_assignee,
                    s.last_success_at, s.last_error, s.last_error_at, s.last_full_sync_at,
                    s.directory,
                    (SELECT COUNT(*) FROM tasks t
                      WHERE t.connector = s.connector AND t.account = s.account
                        AND t.container_id = s.container_id)
             FROM task_sync_state s
             WHERE ?1 IS NULL OR (s.connector = ?1 AND s.account = ?2 AND s.container_id = ?3)
             ORDER BY s.connector, s.account, s.container_id",
        )?;
        let rows = stmt.query_map(
            params![
                only.map(|c| &c.connector),
                only.map(|c| &c.account),
                only.map(|c| &c.container_id)
            ],
            |r| {
                Ok(SyncStatus {
                    container: ContainerRef {
                        connector: r.get(0)?,
                        account: r.get(1)?,
                        container_id: r.get(2)?,
                    },
                    cursor: r.get(3)?,
                    maps_assignee: r.get(4)?,
                    last_success_at: parse_ts(r.get(5)?),
                    last_error: r.get(6)?,
                    last_error_at: parse_ts(r.get(7)?),
                    last_full_sync_at: parse_ts(r.get(8)?),
                    directory: r.get(9)?,
                    tasks: r.get::<_, i64>(10)?.try_into().unwrap_or(0),
                })
            },
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The write sequence now. Rows written after this call get a higher
    /// sequence number; pass it to [`Self::finish_full`].
    pub fn mark(&self) -> anyhow::Result<Mark> {
        let v = self
            .db
            .conn()?
            .query_row("SELECT value FROM task_seq WHERE id = 1", [], |r| r.get(0))?;
        Ok(Mark(v))
    }

    /// Records a successful incremental sync.
    pub fn finish_incremental(
        &self,
        container: &ContainerRef,
        maps_assignee: bool,
        now: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        ensure_state(&tx, container)?;
        tx.execute(
            "UPDATE task_sync_state
             SET maps_assignee = ?4, last_success_at = ?5, last_error = NULL, last_error_at = NULL
             WHERE connector = ?1 AND account = ?2 AND container_id = ?3",
            params![
                container.connector,
                container.account,
                container.container_id,
                maps_assignee,
                ts(now)
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Records a successful full sync that started at `mark`: every task of
    /// the container not written since (so not in the full inventory) is
    /// deleted. Returns how many were deleted. `directory` is the
    /// fingerprint of the directory the sync resolved people with.
    pub fn finish_full(
        &self,
        container: &ContainerRef,
        maps_assignee: bool,
        mark: Mark,
        directory: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<usize> {
        let c = container;
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        let gone = tx.execute(
            "DELETE FROM tasks
             WHERE connector = ?1 AND account = ?2 AND container_id = ?3 AND seq <= ?4",
            params![c.connector, c.account, c.container_id, mark.0],
        )?;
        number_container(&tx, c)?;
        ensure_state(&tx, c)?;
        tx.execute(
            "UPDATE task_sync_state
             SET maps_assignee = ?4, last_success_at = ?5, last_full_sync_at = ?5,
                 directory = ?6, last_error = NULL, last_error_at = NULL
             WHERE connector = ?1 AND account = ?2 AND container_id = ?3",
            params![
                c.connector,
                c.account,
                c.container_id,
                maps_assignee,
                ts(now),
                directory
            ],
        )?;
        tx.commit()?;
        Ok(gone)
    }

    /// Stores a database's [`Fields`].
    pub fn set_fields(&self, container: &ContainerRef, fields: &Fields) -> anyhow::Result<()> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        ensure_state(&tx, container)?;
        tx.execute(
            "UPDATE task_sync_state SET fields = ?4
             WHERE connector = ?1 AND account = ?2 AND container_id = ?3",
            params![
                container.connector,
                container.account,
                container.container_id,
                serde_json::to_string(fields)?
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The stored [`Fields`] of every database that has them.
    pub fn fields(&self) -> anyhow::Result<Vec<(ContainerRef, Fields)>> {
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare(
            "SELECT connector, account, container_id, fields FROM task_sync_state
             WHERE fields IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                ContainerRef {
                    connector: r.get(0)?,
                    account: r.get(1)?,
                    container_id: r.get(2)?,
                },
                r.get::<_, String>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (c, json) = row?;
            // A row from a newer or broken build reads as unknown.
            if let Ok(f) = serde_json::from_str(&json) {
                out.push((c, f));
            }
        }
        Ok(out)
    }

    /// The stored [`Fields`] of one database.
    pub fn fields_of(&self, container: &ContainerRef) -> anyhow::Result<Option<Fields>> {
        Ok(self
            .fields()?
            .into_iter()
            .find(|(c, _)| c == container)
            .map(|(_, f)| f))
    }

    /// Records a failed sync attempt; the cursor and cached tasks stay.
    pub fn record_error(
        &self,
        container: &ContainerRef,
        error: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        ensure_state(&tx, container)?;
        tx.execute(
            "UPDATE task_sync_state SET last_error = ?4, last_error_at = ?5
             WHERE connector = ?1 AND account = ?2 AND container_id = ?3",
            params![
                container.connector,
                container.account,
                container.container_id,
                error,
                ts(now)
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Drops the tasks and sync state of every `connector` container not in
    /// `keep` (e.g. its mapping was removed). Returns the dropped containers.
    pub fn retain_containers(
        &self,
        connector: &str,
        keep: &[ContainerRef],
    ) -> anyhow::Result<Vec<ContainerRef>> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        let known: Vec<ContainerRef> = {
            let mut stmt = tx.prepare(
                "SELECT account, container_id FROM tasks WHERE connector = ?1
                 UNION SELECT account, container_id FROM task_sync_state WHERE connector = ?1",
            )?;
            stmt.query_map([connector], |r| {
                Ok(ContainerRef {
                    connector: connector.to_owned(),
                    account: r.get(0)?,
                    container_id: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?
        };
        let dropped: Vec<ContainerRef> = known.into_iter().filter(|c| !keep.contains(c)).collect();
        for c in &dropped {
            for table in ["tasks", "task_sync_state"] {
                tx.execute(
                    &format!(
                        "DELETE FROM {table}
                         WHERE connector = ?1 AND account = ?2 AND container_id = ?3"
                    ),
                    params![c.connector, c.account, c.container_id],
                )?;
            }
        }
        tx.commit()?;
        Ok(dropped)
    }

    /// Numbers `c` now, as the end of a full pass does.
    #[cfg(test)]
    pub fn number(&self, c: &ContainerRef) -> anyhow::Result<()> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        number_container(&tx, c)?;
        tx.commit()?;
        Ok(())
    }

    /// The key (`VOP-42`) of each of `sources` that has one, by source.
    /// Tasks whose database has no prefix yet have none.
    pub fn keys_of<'a>(
        &self,
        sources: impl IntoIterator<Item = &'a SourceRef>,
    ) -> anyhow::Result<HashMap<SourceRef, String>> {
        let mut containers: Vec<&ContainerRef> = Vec::new();
        let wanted: Vec<&SourceRef> = sources.into_iter().collect();
        for s in &wanted {
            if !containers.contains(&&s.container) {
                containers.push(&s.container);
            }
        }
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare(
            "SELECT k.external_id, p.prefix || '-' || k.n FROM task_keys k
             JOIN task_key_prefixes p
               ON p.connector = k.connector AND p.account = k.account
              AND p.container_id = k.container_id AND p.is_primary = 1
             WHERE k.connector = ?1 AND k.account = ?2 AND k.container_id = ?3",
        )?;
        let mut by_container: HashMap<&ContainerRef, HashMap<String, String>> = HashMap::new();
        for c in containers {
            let keys = stmt
                .query_map(params![c.connector, c.account, c.container_id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            by_container.insert(c, keys);
        }
        Ok(wanted
            .into_iter()
            .filter_map(|s| {
                let key = by_container.get(&s.container)?.get(&s.external_id)?;
                Some((s.clone(), key.clone()))
            })
            .collect())
    }

    /// Every key prefix, primary ones first.
    pub fn prefixes(&self) -> anyhow::Result<Vec<KeyPrefix>> {
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare(
            "SELECT prefix, connector, account, container_id, is_primary FROM task_key_prefixes
             ORDER BY is_primary DESC, prefix",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(KeyPrefix {
                prefix: r.get(0)?,
                container: ContainerRef {
                    connector: r.get(1)?,
                    account: r.get(2)?,
                    container_id: r.get(3)?,
                },
                primary: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The task number `n` stands for in `container`, if it was ever given.
    pub fn keyed(&self, container: &ContainerRef, n: i64) -> anyhow::Result<Option<Keyed>> {
        let c = container;
        let row: Option<(String, String, bool)> = self
            .db
            .conn()?
            .query_row(
                "SELECT k.external_id, k.title,
                        EXISTS (SELECT 1 FROM tasks t
                                WHERE t.connector = k.connector AND t.account = k.account
                                  AND t.container_id = k.container_id
                                  AND t.external_id = k.external_id)
                 FROM task_keys k
                 WHERE k.connector = ?1 AND k.account = ?2 AND k.container_id = ?3 AND k.n = ?4",
                params![c.connector, c.account, c.container_id, n],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(row.map(|(external_id, title, live)| Keyed {
            source: SourceRef {
                container: c.clone(),
                external_id,
            },
            title,
            live,
        }))
    }

    /// Cached tasks whose source id is `external_id` (one, unless two
    /// accounts share a page).
    pub fn find_external(&self, external_id: &str) -> anyhow::Result<Vec<SourceRef>> {
        let conn = self.db.conn()?;
        let mut stmt = conn
            .prepare("SELECT connector, account, container_id FROM tasks WHERE external_id = ?1")?;
        let rows = stmt.query_map([external_id], |r| {
            Ok(SourceRef {
                container: ContainerRef {
                    connector: r.get(0)?,
                    account: r.get(1)?,
                    container_id: r.get(2)?,
                },
                external_id: external_id.to_owned(),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Gives each wanted database a primary key prefix: the one its mapping
    /// asks for, else the one it already has, else one derived from its
    /// name. A prefix is never taken from the database that had it, so a
    /// replaced one stays an alias. Returns problems to log (an invalid or
    /// taken explicit prefix keeps the current one).
    pub fn ensure_prefixes(&self, wants: &[PrefixWant]) -> anyhow::Result<Vec<String>> {
        let mut conn = self.db.conn()?;
        let tx = conn.transaction()?;
        let mut problems = Vec::new();
        for w in wants {
            let c = &w.container;
            let owner = |p: &str| -> rusqlite::Result<Option<(ContainerRef, bool)>> {
                tx.query_row(
                    "SELECT connector, account, container_id, is_primary
                     FROM task_key_prefixes WHERE prefix = ?1",
                    [p],
                    |r| {
                        Ok((
                            ContainerRef {
                                connector: r.get(0)?,
                                account: r.get(1)?,
                                container_id: r.get(2)?,
                            },
                            r.get(3)?,
                        ))
                    },
                )
                .optional()
            };
            let current: Option<String> = tx
                .query_row(
                    "SELECT prefix FROM task_key_prefixes
                     WHERE connector = ?1 AND account = ?2 AND container_id = ?3 AND is_primary = 1",
                    params![c.connector, c.account, c.container_id],
                    |r| r.get(0),
                )
                .optional()?;
            let explicit = w
                .explicit
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty());
            let mut chosen: Option<String> = None;
            if let Some(e) = explicit {
                let e = e.to_ascii_uppercase();
                match owner(&e)? {
                    _ if !valid_prefix(&e) => problems.push(format!(
                        "key_prefix {e:?} of {:?} is not 1-6 letters; keeping the current one",
                        w.name
                    )),
                    Some((other, _)) if &other != c => problems.push(format!(
                        "key_prefix {e:?} of {:?} is already used by another database; \
                         keeping the current one",
                        w.name
                    )),
                    _ => chosen = Some(e),
                }
            }
            let chosen = match (chosen, current) {
                (Some(e), Some(cur)) if e.eq_ignore_ascii_case(&cur) => continue,
                (Some(e), _) => e,
                (None, Some(_)) => continue,
                (None, None) => {
                    let mut pick = None;
                    for cand in prefix_candidates(&w.name) {
                        if owner(&cand)?.is_none() {
                            pick = Some(cand);
                            break;
                        }
                    }
                    match pick {
                        Some(p) => p,
                        None => {
                            problems.push(format!("no free key prefix for {:?}", w.name));
                            continue;
                        }
                    }
                }
            };
            tx.execute(
                "UPDATE task_key_prefixes SET is_primary = 0
                 WHERE connector = ?1 AND account = ?2 AND container_id = ?3",
                params![c.connector, c.account, c.container_id],
            )?;
            tx.execute(
                "INSERT INTO task_key_prefixes (prefix, connector, account, container_id, is_primary)
                 VALUES (?1, ?2, ?3, ?4, 1)
                 ON CONFLICT (prefix) DO UPDATE SET is_primary = 1",
                params![chosen, c.connector, c.account, c.container_id],
            )?;
        }
        tx.commit()?;
        Ok(problems)
    }
}

// ---- CLI: `atrium-hub tasks ...` ----

#[derive(Subcommand)]
pub enum TasksCommand {
    /// Sync every mapped Notion data source into the cache once and print a
    /// report per data source.
    Sync,
    /// Open tasks due today or overdue that are yours (`hub.me`), from the cache.
    Today {
        /// Everyone's tasks, not only yours.
        #[arg(long)]
        everyone: bool,
    },
    /// Tasks from the cache (open ones unless `--include-done`).
    List {
        /// Only these accounts (repeatable).
        #[arg(long)]
        account: Vec<String>,
        /// Project id.
        #[arg(long)]
        project: Option<String>,
        /// Due on or before this date.
        #[arg(long)]
        due_before: Option<NaiveDate>,
        #[arg(long)]
        include_done: bool,
        /// Case-insensitive title text.
        #[arg(long)]
        text: Option<String>,
    },
}

pub async fn run(
    cmd: TasksCommand,
    config: Config,
    config_path: &Path,
    db: Db,
) -> anyhow::Result<()> {
    let cache = Cache::new(db.clone());
    match cmd {
        TasksCommand::Sync => {
            let hub = crate::notion::Hub::open(config, config_path, db.clone())?;
            let reg = Registry::load(&db)?.unwrap_or_default();
            if reg.people.is_empty() {
                eprintln!(
                    "warning: no saved people directory; run `atrium-hub registry` first so assignees resolve"
                );
            }
            hub.connector().set_directory(reg.directory());
            let wants = crate::sync::prefix_wants(&reg, |c| hub.connector().key_prefix(c));
            crate::sync::assign_prefixes(&cache, wants).await;
            let report = crate::sync::pass(
                hub.connector(),
                &cache,
                &crate::sync::directory_fingerprint(&reg),
                Utc::now(),
            )
            .await;
            report.print();
            if report.failed() > 0 {
                bail!("{} data source(s) failed to sync", report.failed());
            }
        }
        TasksCommand::Today { everyone } => {
            let tz = crate::checks::timezone(&config).map_err(anyhow::Error::msg)?;
            let today = Utc::now().with_timezone(&tz).date_naive();
            let me = if everyone {
                None
            } else {
                let Some(name) = config.hub.me.as_deref() else {
                    bail!("hub.me is not set; pass --everyone or set it in the config");
                };
                let reg = Registry::load(&db)?.unwrap_or_default();
                let Some(me) = reg.resolve_me(name) else {
                    bail!(
                        "hub.me {name:?} is not in the saved people directory (run `atrium-hub registry`), or pass --everyone"
                    );
                };
                Some(me)
            };
            print_tasks(&cache.today(me.as_deref(), today, &[], &[])?);
            warn_if_never_synced(&cache)?;
        }
        TasksCommand::List {
            account,
            project,
            due_before,
            include_done,
            text,
        } => {
            let filter = TaskFilter {
                accounts: account,
                project,
                due_on_or_before: due_before,
                include_done,
                text,
                ..TaskFilter::default()
            };
            print_tasks(&cache.query(&filter)?);
            warn_if_never_synced(&cache)?;
        }
    }
    Ok(())
}

fn warn_if_never_synced(cache: &Cache) -> anyhow::Result<()> {
    if cache
        .sync_status()?
        .iter()
        .all(|s| s.last_success_at.is_none())
    {
        eprintln!("note: the cache has never been synced; run `atrium-hub tasks sync`");
    }
    Ok(())
}

fn print_tasks(tasks: &[Task]) {
    for t in tasks {
        println!(
            "{}  {:<11}  {:<7}  {}  [{}{}]",
            t.due
                .map(|d| d.to_string())
                .unwrap_or_else(|| "—".repeat(10)),
            t.status
                .as_ref()
                .map(|s| format!("{s:?}"))
                .unwrap_or_default(),
            t.priority.map(|p| format!("{p:?}")).unwrap_or_default(),
            t.title,
            t.source.container.account,
            t.project
                .as_deref()
                .map(|p| format!(" · {p}"))
                .unwrap_or_default(),
        );
    }
    println!("{} tasks", tasks.len());
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use atrium_core::model::{Priority, TaskStatus};

    pub fn cache() -> Cache {
        let db = Db::open_in_memory().unwrap();
        db.migrate(MIGRATIONS).unwrap();
        Cache::new(db)
    }

    pub fn container(account: &str, id: &str) -> ContainerRef {
        ContainerRef {
            connector: "notion".into(),
            account: account.into(),
            container_id: id.into(),
        }
    }

    pub fn task(c: &ContainerRef, id: &str, title: &str) -> Task {
        Task {
            source: SourceRef {
                container: c.clone(),
                external_id: id.into(),
            },
            title: title.into(),
            status: Some(TaskStatus::Todo),
            priority: None,
            due: None,
            project: None,
            assignees: vec![],
            size: None,
            parent: None,
            subtasks: vec![],
            blocked_by: vec![],
            blocking: vec![],
            url: None,
            updated_at: "2026-11-01T10:00:00Z".parse().unwrap(),
            created_at: None,
            extra: Default::default(),
            status_option: None,
            properties: Default::default(),
        }
    }

    fn date(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    fn changes(upserted: Vec<Task>, removed: Vec<SourceRef>, cursor: &str) -> TaskChanges {
        TaskChanges {
            upserted,
            removed,
            cursor: cursor.into(),
        }
    }

    fn titles(tasks: &[Task]) -> Vec<&str> {
        tasks.iter().map(|t| t.title.as_str()).collect()
    }

    #[test]
    fn apply_upserts_removes_and_stores_the_cursor() {
        let cache = cache();
        let c = container("work", "ds1");
        let mut a = task(&c, "a", "Write the launch notes");
        a.extra.insert("Sprint".into(), "S12".into());
        let b = task(&c, "b", "Book the venue");
        cache
            .apply(
                &c,
                &changes(
                    vec![a.clone(), b.clone()],
                    vec![],
                    "2026-11-01T10:00:00.000Z",
                ),
                cache.mark().unwrap(),
            )
            .unwrap();
        let got = cache.get(&a.source).unwrap().unwrap();
        assert_eq!(got.title, a.title);
        assert_eq!(got.extra["Sprint"], "S12", "the full task round-trips");
        assert_eq!(
            cache.state(&c).unwrap().unwrap().cursor.as_deref(),
            Some("2026-11-01T10:00:00.000Z")
        );

        let mut a2 = a.clone();
        a2.title = "Write the launch notes (v2)".into();
        a2.updated_at = "2026-11-02T10:00:00Z".parse().unwrap();
        cache
            .apply(
                &c,
                &changes(vec![a2], vec![b.source.clone()], "2026-11-02T10:00:00.000Z"),
                cache.mark().unwrap(),
            )
            .unwrap();
        assert_eq!(
            cache.get(&a.source).unwrap().unwrap().title,
            "Write the launch notes (v2)"
        );
        assert!(cache.get(&b.source).unwrap().is_none());
        let state = cache.state(&c).unwrap().unwrap();
        assert_eq!(state.cursor.as_deref(), Some("2026-11-02T10:00:00.000Z"));
        assert_eq!(state.tasks, 1);
    }

    #[test]
    fn apply_refuses_tasks_of_another_container() {
        let cache = cache();
        let (c, other) = (container("work", "ds1"), container("work", "ds2"));
        let err = cache
            .apply(
                &c,
                &changes(vec![task(&other, "x", "Stray")], vec![], "c"),
                cache.mark().unwrap(),
            )
            .unwrap_err();
        assert!(err.to_string().contains("not in container"), "{err}");
        assert!(cache.query(&TaskFilter::default()).unwrap().is_empty());
    }

    #[test]
    fn upsert_never_moves_a_task_back_in_time() {
        let cache = cache();
        let c = container("work", "ds1");
        let mut new = task(&c, "a", "Renamed by the hub");
        new.updated_at = "2026-11-03T10:00:00Z".parse().unwrap();
        cache.upsert(&new).unwrap();
        let old = task(&c, "a", "Stale copy from a sync");
        cache.upsert(&old).unwrap();
        assert_eq!(
            cache.get(&new.source).unwrap().unwrap().title,
            "Renamed by the hub"
        );
    }

    #[test]
    fn an_unchanged_hub_write_still_outranks_an_older_sync_response() {
        let cache = cache();
        let c = container("work", "ds1");
        let a = task(&c, "a", "A");
        cache
            .apply(
                &c,
                &changes(vec![a.clone()], vec![], "c0"),
                cache.mark().unwrap(),
            )
            .unwrap();
        // A pass fetches B; then the hub writes A again (same content, same
        // minute); then the pass applies its stale B.
        let pass_start = cache.mark().unwrap();
        let mut b = a.clone();
        b.title = "B".into();
        cache.upsert(&a).unwrap();
        cache
            .apply(&c, &changes(vec![b], vec![], "c1"), pass_start)
            .unwrap();
        assert_eq!(cache.get(&a.source).unwrap().unwrap().title, "A");
    }

    #[test]
    fn a_sync_response_fetched_before_a_hub_write_never_undoes_it() {
        let cache = cache();
        let c = container("work", "ds1");
        let old = task(&c, "a", "Before");
        cache
            .apply(
                &c,
                &changes(vec![old.clone()], vec![], "c0"),
                cache.mark().unwrap(),
            )
            .unwrap();

        // A pass starts and fetches the page; then the hub writes it. Both
        // copies carry the same minute-precision edit time.
        let pass_start = cache.mark().unwrap();
        let mut written = old.clone();
        written.title = "Renamed by the hub".into();
        cache.upsert(&written).unwrap();
        let changed = cache
            .apply(&c, &changes(vec![old.clone()], vec![], "c1"), pass_start)
            .unwrap();
        assert_eq!(changed, 0);
        assert_eq!(
            cache.get(&old.source).unwrap().unwrap().title,
            "Renamed by the hub"
        );
        // Nor does the stale pass remove it.
        cache
            .apply(
                &c,
                &changes(vec![], vec![old.source.clone()], "c1"),
                pass_start,
            )
            .unwrap();
        assert!(cache.get(&old.source).unwrap().is_some());

        // A strictly newer copy from that pass does replace it.
        let mut newer = old.clone();
        newer.title = "Edited in Notion later".into();
        newer.updated_at = "2026-11-01T10:01:00Z".parse().unwrap();
        cache
            .apply(&c, &changes(vec![newer.clone()], vec![], "c1"), pass_start)
            .unwrap();
        assert_eq!(cache.get(&old.source).unwrap().unwrap().title, newer.title);

        // A pass that started after the hub's write treats an equal time
        // with other content as the newer edit, as before.
        cache.upsert(&written).unwrap();
        let mut same_minute = newer.clone();
        same_minute.title = "Edited again within the minute".into();
        let later_pass = cache.mark().unwrap();
        cache
            .apply(
                &c,
                &changes(vec![same_minute.clone()], vec![], "c2"),
                later_pass,
            )
            .unwrap();
        assert_eq!(
            cache.get(&old.source).unwrap().unwrap().title,
            same_minute.title
        );
    }

    #[test]
    fn a_full_sync_keeps_a_task_the_hub_rewrote_during_the_pass() {
        let cache = cache();
        let c = container("work", "ds1");
        let old = task(&c, "a", "Before");
        cache
            .apply(
                &c,
                &changes(vec![old.clone()], vec![], "c0"),
                cache.mark().unwrap(),
            )
            .unwrap();
        let mark = cache.mark().unwrap();
        let mut written = old.clone();
        written.title = "Renamed by the hub".into();
        cache.upsert(&written).unwrap();
        cache
            .apply(&c, &changes(vec![old.clone()], vec![], "c1"), mark)
            .unwrap();
        assert_eq!(
            cache.finish_full(&c, true, mark, "fp", Utc::now()).unwrap(),
            0
        );
        assert_eq!(
            cache.get(&old.source).unwrap().unwrap().title,
            "Renamed by the hub"
        );
    }

    #[test]
    fn every_filter_field_narrows_the_result() {
        let cache = cache();
        let (w1, w2, p1) = (
            container("work", "ds1"),
            container("work", "ds2"),
            container("personal", "ds3"),
        );
        let mut overdue = task(&w1, "1", "Fix the Shader cache");
        overdue.due = Some(date("2026-11-05"));
        overdue.project = Some("pixengine".into());
        overdue.assignees = vec!["alex".into()];
        let mut soon = task(&w2, "2", "Review the budget");
        soon.due = Some(date("2026-11-10"));
        soon.assignees = vec!["sam".into(), "alex".into()];
        soon.priority = Some(Priority::High);
        let mut undated = task(&p1, "3", "Water the plants");
        undated.updated_at = "2026-11-04T10:00:00Z".parse().unwrap();
        let mut done = task(&p1, "4", "File the taxes");
        done.status = Some(TaskStatus::Done);
        done.due = Some(date("2026-11-01"));
        let mut cancelled = task(&w1, "5", "Old shader idea");
        cancelled.status = Some(TaskStatus::Cancelled);
        let mut no_status = task(&w1, "6", "Untriaged note");
        no_status.status = None;
        for t in [&overdue, &soon, &undated, &done, &cancelled, &no_status] {
            cache.upsert(t).unwrap();
        }
        let q = |f: TaskFilter| titles(&cache.query(&f).unwrap()).join(" | ");

        // Default: open only, due first (earliest), undated last by recency.
        assert_eq!(
            q(TaskFilter::default()),
            "Fix the Shader cache | Review the budget | Water the plants | Untriaged note"
        );
        assert_eq!(
            q(TaskFilter {
                include_done: true,
                ..Default::default()
            }),
            "File the taxes | Fix the Shader cache | Review the budget | Water the plants | Old shader idea | Untriaged note"
        );
        assert_eq!(
            q(TaskFilter {
                accounts: vec!["personal".into()],
                ..Default::default()
            }),
            "Water the plants"
        );
        assert_eq!(
            q(TaskFilter {
                containers: vec![w2.clone(), p1.clone()],
                ..Default::default()
            }),
            "Review the budget | Water the plants"
        );
        assert_eq!(
            q(TaskFilter {
                project: Some("pixengine".into()),
                ..Default::default()
            }),
            "Fix the Shader cache"
        );
        assert_eq!(
            q(TaskFilter {
                assignee: Some("alex".into()),
                ..Default::default()
            }),
            "Fix the Shader cache | Review the budget"
        );
        assert_eq!(
            q(TaskFilter {
                assignee: Some("sam".into()),
                ..Default::default()
            }),
            "Review the budget"
        );
        assert_eq!(
            q(TaskFilter {
                due_on_or_before: Some(date("2026-11-08")),
                ..Default::default()
            }),
            "Fix the Shader cache"
        );
        assert_eq!(
            q(TaskFilter {
                due_on_or_after: Some(date("2026-11-08")),
                ..Default::default()
            }),
            "Review the budget"
        );
        assert_eq!(
            q(TaskFilter {
                has_due: Some(true),
                ..Default::default()
            }),
            "Fix the Shader cache | Review the budget"
        );
        assert_eq!(
            q(TaskFilter {
                has_due: Some(false),
                ..Default::default()
            }),
            "Water the plants | Untriaged note"
        );
        assert_eq!(
            q(TaskFilter {
                text: Some("SHADER".into()),
                include_done: true,
                ..Default::default()
            }),
            "Fix the Shader cache | Old shader idea"
        );
        assert_eq!(
            q(TaskFilter {
                limit: Some(2),
                ..Default::default()
            }),
            "Fix the Shader cache | Review the budget"
        );
    }

    #[test]
    fn text_match_ignores_case_beyond_ascii() {
        let cache = cache();
        let c = container("personal", "ds1");
        cache.upsert(&task(&c, "1", "Позвонить Ёлке")).unwrap();
        let f = TaskFilter {
            text: Some("ёлке".into()),
            ..Default::default()
        };
        assert_eq!(cache.query(&f).unwrap().len(), 1);
    }

    #[test]
    fn today_keeps_my_tasks_and_unassigned_ones_without_an_assignee_field() {
        let cache = cache();
        let (team, personal) = (container("work", "team"), container("personal", "inbox"));
        let now = Utc::now();
        // `team` maps an assignee field, `personal` does not.
        cache.finish_incremental(&team, true, now).unwrap();
        cache.finish_incremental(&personal, false, now).unwrap();
        let today = date("2026-11-08");
        let due = |mut t: Task, d: &str| {
            t.due = Some(date(d));
            t
        };
        let mut mine = due(task(&team, "1", "Mine, overdue"), "2026-11-07");
        mine.assignees = vec!["alex".into(), "sam".into()];
        let mut theirs = due(task(&team, "2", "Sam's, today"), "2026-11-08");
        theirs.assignees = vec!["sam".into()];
        let unassigned_team = due(task(&team, "3", "Unassigned team task"), "2026-11-08");
        let unassigned_personal = due(task(&personal, "4", "Personal errand"), "2026-11-08");
        let mut tomorrow = due(task(&personal, "5", "Tomorrow"), "2026-11-09");
        tomorrow.assignees = vec![];
        let mut done = due(task(&team, "6", "Done already"), "2026-11-01");
        done.assignees = vec!["alex".into()];
        done.status = Some(TaskStatus::Done);
        let undated = task(&personal, "7", "No due date");
        for t in [
            &mine,
            &theirs,
            &unassigned_team,
            &unassigned_personal,
            &tomorrow,
            &done,
            &undated,
        ] {
            cache.upsert(t).unwrap();
        }

        assert_eq!(
            titles(&cache.today(Some("alex"), today, &[], &[]).unwrap()),
            ["Mine, overdue", "Personal errand"]
        );
        assert_eq!(
            titles(
                &cache
                    .today(Some("alex"), today, &["work".into()], &[])
                    .unwrap()
            ),
            ["Mine, overdue"]
        );
        assert_eq!(
            titles(&cache.today(None, today, &[], &[]).unwrap()),
            [
                "Mine, overdue",
                "Sam's, today",
                "Unassigned team task",
                "Personal errand"
            ]
        );
        // `query` still returns unassigned team tasks.
        let all = cache
            .query(&TaskFilter {
                containers: vec![team.clone()],
                ..Default::default()
            })
            .unwrap();
        assert!(titles(&all).contains(&"Unassigned team task"));
    }

    #[test]
    fn full_sync_deletes_tasks_not_written_since_the_mark() {
        let cache = cache();
        let (c, other) = (container("work", "ds1"), container("work", "ds2"));
        let (kept, vanished) = (task(&c, "kept", "Kept"), task(&c, "gone", "Vanished"));
        let elsewhere = task(&other, "x", "Other container");
        cache
            .apply(
                &c,
                &changes(vec![kept.clone(), vanished.clone()], vec![], "c1"),
                cache.mark().unwrap(),
            )
            .unwrap();
        cache.upsert(&elsewhere).unwrap();

        let mark = cache.mark().unwrap();
        cache
            .apply(
                &c,
                &changes(vec![kept.clone()], vec![], "c2"),
                cache.mark().unwrap(),
            )
            .unwrap();
        // The hub's own write during the full sync survives it.
        let created = task(&c, "new", "Created meanwhile");
        cache.upsert(&created).unwrap();
        let gone = cache
            .finish_full(&c, true, mark, "fp1", Utc::now())
            .unwrap();

        assert_eq!(gone, 1);
        assert!(cache.get(&vanished.source).unwrap().is_none());
        assert!(cache.get(&kept.source).unwrap().is_some());
        assert!(cache.get(&created.source).unwrap().is_some());
        assert!(cache.get(&elsewhere.source).unwrap().is_some());
        let s = cache.state(&c).unwrap().unwrap();
        assert_eq!(s.directory.as_deref(), Some("fp1"));
        assert!(s.last_full_sync_at.is_some());
        assert_eq!(s.maps_assignee, Some(true));
    }

    #[test]
    fn errors_are_recorded_and_cleared_by_the_next_success() {
        let cache = cache();
        let c = container("work", "ds1");
        cache
            .apply(&c, &changes(vec![], vec![], "c1"), cache.mark().unwrap())
            .unwrap();
        cache.record_error(&c, "boom", Utc::now()).unwrap();
        let s = cache.state(&c).unwrap().unwrap();
        assert_eq!(s.last_error.as_deref(), Some("boom"));
        assert_eq!(s.cursor.as_deref(), Some("c1"), "the cursor stays");
        cache.finish_incremental(&c, false, Utc::now()).unwrap();
        let s = cache.state(&c).unwrap().unwrap();
        assert_eq!(s.last_error, None);
        assert!(s.last_success_at.is_some());
        assert_eq!(cache.sync_status().unwrap().len(), 1);
    }

    #[test]
    fn retain_containers_drops_unmapped_ones() {
        let cache = cache();
        let (a, b) = (container("work", "a"), container("work", "b"));
        cache
            .apply(
                &a,
                &changes(vec![task(&a, "1", "A")], vec![], "c"),
                cache.mark().unwrap(),
            )
            .unwrap();
        cache
            .apply(
                &b,
                &changes(vec![task(&b, "2", "B")], vec![], "c"),
                cache.mark().unwrap(),
            )
            .unwrap();
        let mut other_connector = task(&b, "3", "Calendar thing");
        other_connector.source.container.connector = "google".into();
        cache.upsert(&other_connector).unwrap();

        let dropped = cache
            .retain_containers("notion", std::slice::from_ref(&a))
            .unwrap();
        assert_eq!(dropped, std::slice::from_ref(&b));
        assert_eq!(
            titles(&cache.query(&TaskFilter::default()).unwrap()),
            ["A", "Calendar thing"]
        );
        assert!(cache.state(&b).unwrap().is_none());
    }

    /// A full pass over `tasks`: everything not in it is deleted, and the
    /// database gets numbered.
    fn full_pass(cache: &Cache, c: &ContainerRef, tasks: Vec<Task>) {
        let mark = cache.mark().unwrap();
        cache.apply(c, &changes(tasks, vec![], "c"), mark).unwrap();
        cache.finish_full(c, true, mark, "fp", Utc::now()).unwrap();
    }

    fn created(mut t: Task, at: &str) -> Task {
        t.created_at = Some(at.parse().unwrap());
        t
    }

    fn want(c: &ContainerRef, name: &str, explicit: Option<&str>) -> PrefixWant {
        PrefixWant {
            container: c.clone(),
            name: name.into(),
            explicit: explicit.map(Into::into),
        }
    }

    fn key(cache: &Cache, t: &Task) -> Option<String> {
        cache.keys_of([&t.source]).unwrap().remove(&t.source)
    }

    #[test]
    fn hub_writes_keep_both_sides_of_the_sub_item_relation() {
        let cache = cache();
        let c = container("personal", "d1");
        let with = |id: &str, parent: Option<&str>, kids: &[&str]| {
            let mut t = task(&c, id, id);
            t.parent = parent.map(str::to_owned);
            t.subtasks = kids.iter().map(|k| (*k).to_owned()).collect();
            t
        };
        // top > [a > [x, y], b]
        for t in [
            with("top", None, &["a", "b"]),
            with("a", Some("top"), &["x", "y"]),
            with("b", Some("top"), &[]),
            with("x", Some("a"), &[]),
            with("y", Some("a"), &[]),
        ] {
            cache.upsert(&t).unwrap();
        }
        let get = |id: &str| cache.get(&task(&c, id, "").source).unwrap().unwrap();
        let ids = |r: Vec<SourceRef>| r.into_iter().map(|s| s.external_id).collect::<Vec<_>>();

        // x moves under b: a lets go of it, b takes it, everything above
        // both counts anew.
        let moved = cache.upsert_linked(&with("x", Some("b"), &[])).unwrap();
        assert_eq!(ids(moved), ["a", "b", "top"]);
        assert_eq!(get("a").subtasks, ["y"]);
        assert_eq!(get("b").subtasks, ["x"]);

        // a's subtasks replaced by [x, y] in that order: x leaves b.
        let replaced = cache
            .upsert_linked(&with("a", Some("top"), &["x", "y"]))
            .unwrap();
        assert_eq!(ids(replaced), ["b", "x", "top"]);
        assert_eq!(get("x").parent.as_deref(), Some("a"));
        assert!(get("b").subtasks.is_empty());

        // Dropping y from a's subtasks takes it out; deleting a frees x.
        cache
            .upsert_linked(&with("a", Some("top"), &["x"]))
            .unwrap();
        assert_eq!(get("y").parent, None);
        let gone = cache.remove_linked(&get("a").source).unwrap();
        assert_eq!(ids(gone), ["top", "x"]);
        assert_eq!(get("top").subtasks, ["b"]);
        assert_eq!(get("x").parent, None);

        // A plain status change still tells the tasks above it.
        let mut y = get("y");
        y.parent = Some("b".into());
        cache.upsert(&y).unwrap();
        cache.upsert(&with("b", Some("top"), &["y"])).unwrap();
        y.status = Some(TaskStatus::Done);
        assert_eq!(ids(cache.upsert_linked(&y).unwrap()), ["b", "top"]);
    }

    #[test]
    fn hub_writes_keep_both_sides_of_a_dependency() {
        let cache = cache();
        let c = container("personal", "d1");
        let with = |id: &str, by: &[&str], blocks: &[&str]| {
            let mut t = task(&c, id, id);
            t.blocked_by = by.iter().map(|k| (*k).to_owned()).collect();
            t.blocking = blocks.iter().map(|k| (*k).to_owned()).collect();
            t
        };
        // license waits for build.
        for t in [
            with("license", &["build"], &[]),
            with("build", &[], &["license"]),
            with("account", &[], &[]),
        ] {
            cache.upsert(&t).unwrap();
        }
        let get = |id: &str| cache.get(&task(&c, id, "").source).unwrap().unwrap();
        let ids = |r: Vec<SourceRef>| r.into_iter().map(|s| s.external_id).collect::<Vec<_>>();

        // license now waits for account instead: build lets go, account takes it.
        let changed = cache
            .upsert_linked(&with("license", &["account"], &[]))
            .unwrap();
        assert_eq!(ids(changed), ["build", "account"]);
        assert!(get("build").blocking.is_empty());
        assert_eq!(get("account").blocking, ["license"]);

        // Finishing account frees license: devices read it again.
        let mut account = get("account");
        account.status = Some(TaskStatus::Done);
        assert_eq!(ids(cache.upsert_linked(&account).unwrap()), ["license"]);
        // An edit that leaves it done tells nobody.
        account.title = "Open the account".into();
        assert!(cache.upsert_linked(&account).unwrap().is_empty());

        // Deleting license takes it out of account's blocking.
        let gone = cache.remove_linked(&get("license").source).unwrap();
        assert_eq!(ids(gone), ["account"]);
        assert!(get("account").blocking.is_empty());
    }

    #[test]
    fn a_sync_updates_the_other_side_of_a_dependency() {
        // Notion fills in the other side of a dependency without counting
        // it as an edit, so an incremental sync only fetches the page that
        // was edited.
        let cache = cache();
        let c = container("personal", "d1");
        let (build, mut license) = (task(&c, "build", "Build"), task(&c, "license", "License"));
        for t in [&build, &license] {
            cache.upsert(t).unwrap();
        }
        let sync = |t: &Task| {
            cache
                .apply(
                    &c,
                    &changes(vec![t.clone()], vec![], "c"),
                    cache.mark().unwrap(),
                )
                .unwrap()
        };
        let get = |id: &str| cache.get(&task(&c, id, "").source).unwrap().unwrap();

        // License now waits for build: build blocks it, both count as changed.
        license.blocked_by = vec!["build".into()];
        license.updated_at = "2026-11-02T10:00:00Z".parse().unwrap();
        assert_eq!(sync(&license), 2);
        assert_eq!(get("build").blocking, ["license"]);
        assert_eq!(
            get("build").updated_at,
            build.updated_at,
            "build was not edited"
        );
        // Build edited from its own side later agrees already: nothing else changes.
        assert_eq!(sync(&license), 0);

        // Edited from the other side: build no longer blocks license.
        let mut b = get("build");
        b.blocking.clear();
        b.updated_at = "2026-11-03T10:00:00Z".parse().unwrap();
        assert_eq!(sync(&b), 2);
        assert!(get("license").blocked_by.is_empty());

        // A hub write since the pass started wins over the sync's change.
        let mark = cache.mark().unwrap();
        let mut l = get("license");
        l.title = "Get the license".into();
        cache.upsert_linked(&l).unwrap();
        b.blocking = vec!["license".into()];
        b.updated_at = "2026-11-04T10:00:00Z".parse().unwrap();
        cache
            .apply(&c, &changes(vec![b], vec![], "c"), mark)
            .unwrap();
        assert!(get("license").blocked_by.is_empty());
    }

    #[test]
    fn filters_by_open_blockers() {
        let cache = cache();
        let c = container("personal", "d1");
        let mut license = task(&c, "license", "License");
        license.blocked_by = vec!["build".into()];
        let build = task(&c, "build", "Build");
        let mut done = task(&c, "done", "Done");
        done.status = Some(TaskStatus::Done);
        let mut free = task(&c, "free", "Free");
        free.blocked_by = vec!["done".into()];
        for t in [&license, &build, &done, &free] {
            cache.upsert(t).unwrap();
        }
        let titles = |blocked: bool| {
            let mut v: Vec<String> = cache
                .query(&TaskFilter {
                    blocked: Some(blocked),
                    ..TaskFilter::default()
                })
                .unwrap()
                .into_iter()
                .map(|t| t.title)
                .collect();
            v.sort();
            v
        };
        assert_eq!(titles(true), ["License"]);
        assert_eq!(titles(false), ["Build", "Free"]);
    }

    #[test]
    fn keys_are_numbered_oldest_first_and_never_reused() {
        let cache = cache();
        let c = container("work", "ds1");
        cache
            .ensure_prefixes(&[want(&c, "VOPUS Development Planning", None)])
            .unwrap();
        let a = created(task(&c, "a", "Newest"), "2026-03-01T10:00:00Z");
        let b = created(task(&c, "b", "Oldest"), "2025-01-01T10:00:00Z");
        let undated = task(&c, "c", "Undated");
        cache
            .apply(
                &c,
                &changes(vec![a.clone(), b.clone(), undated.clone()], vec![], "c0"),
                cache.mark().unwrap(),
            )
            .unwrap();
        assert_eq!(key(&cache, &a), None, "no keys before the first full pass");

        full_pass(&cache, &c, vec![a.clone(), b.clone(), undated.clone()]);
        assert_eq!(key(&cache, &b).as_deref(), Some("VOP-1"));
        assert_eq!(key(&cache, &a).as_deref(), Some("VOP-2"));
        assert_eq!(
            key(&cache, &undated).as_deref(),
            Some("VOP-3"),
            "undated last"
        );

        // A new task gets the next number as it arrives, and keeps it.
        let d = task(&c, "d", "Arrived later");
        cache.upsert(&d).unwrap();
        assert_eq!(key(&cache, &d).as_deref(), Some("VOP-4"));
        let mut renamed = a.clone();
        renamed.title = "Renamed".into();
        renamed.updated_at = "2026-11-02T10:00:00Z".parse().unwrap();
        cache.upsert(&renamed).unwrap();
        assert_eq!(key(&cache, &renamed).as_deref(), Some("VOP-2"));

        // A deleted task's number is not reused, and it comes back with it.
        full_pass(
            &cache,
            &c,
            vec![renamed.clone(), b.clone(), undated.clone()],
        );
        let gone = cache.keyed(&c, 4).unwrap().unwrap();
        assert_eq!((gone.title.as_str(), gone.live), ("Arrived later", false));
        let e = task(&c, "e", "Newer still");
        cache.upsert(&e).unwrap();
        assert_eq!(key(&cache, &e).as_deref(), Some("VOP-5"));
        cache.upsert(&d).unwrap();
        assert_eq!(key(&cache, &d).as_deref(), Some("VOP-4"));
        assert!(cache.keyed(&c, 4).unwrap().unwrap().live);
        assert_eq!(cache.keyed(&c, 9).unwrap(), None);
    }

    #[test]
    fn keys_survive_an_unmapped_and_remapped_database() {
        let cache = cache();
        let c = container("work", "ds1");
        cache
            .ensure_prefixes(&[want(&c, "Sprint board", None)])
            .unwrap();
        let a = task(&c, "a", "One");
        full_pass(&cache, &c, vec![a.clone()]);
        assert_eq!(key(&cache, &a).as_deref(), Some("SPR-1"));
        cache.retain_containers("notion", &[]).unwrap();
        assert_eq!(cache.get(&a.source).unwrap().map(|t| t.title), None);
        full_pass(&cache, &c, vec![a.clone(), task(&c, "b", "Two")]);
        assert_eq!(key(&cache, &a).as_deref(), Some("SPR-1"));
        assert_eq!(key(&cache, &task(&c, "b", "Two")).as_deref(), Some("SPR-2"));
    }

    #[test]
    fn prefixes_are_derived_unique_and_old_ones_stay_aliases() {
        let cache = cache();
        let (a, b, d) = (
            container("work", "a"),
            container("work", "b"),
            container("personal", "d"),
        );
        let problems = cache
            .ensure_prefixes(&[
                want(&a, "VOPUS Development Planning", None),
                want(&b, "VOPUS Archive", None),
                want(&d, "v2", None),
            ])
            .unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        let primary = |c: &ContainerRef| {
            cache
                .prefixes()
                .unwrap()
                .into_iter()
                .find(|k| k.primary && &k.container == c)
                .map(|k| k.prefix)
        };
        assert_eq!(primary(&a).as_deref(), Some("VOP"));
        assert_eq!(primary(&b).as_deref(), Some("VOPU"));
        assert_eq!(primary(&d).as_deref(), Some("V"));

        // A rename of the database changes nothing; an explicit prefix does,
        // and the old one stays an alias nobody else can take.
        cache.ensure_prefixes(&[want(&a, "Renamed", None)]).unwrap();
        assert_eq!(primary(&a).as_deref(), Some("VOP"));
        cache
            .ensure_prefixes(&[want(&a, "Renamed", Some("vp"))])
            .unwrap();
        assert_eq!(primary(&a).as_deref(), Some("VP"));
        let aliases: Vec<String> = cache
            .prefixes()
            .unwrap()
            .into_iter()
            .filter(|k| k.container == a)
            .map(|k| k.prefix)
            .collect();
        assert_eq!(aliases, ["VP", "VOP"]);
        // Going back to an alias is not "taken": it becomes primary again.
        let problems = cache
            .ensure_prefixes(&[want(&a, "Renamed", Some("VOP"))])
            .unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(primary(&a).as_deref(), Some("VOP"));
        let problems = cache
            .ensure_prefixes(&[want(&b, "x", Some("VOP"))])
            .unwrap();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(primary(&b).as_deref(), Some("VOPU"));
        let problems = cache
            .ensure_prefixes(&[want(&b, "x", Some("TOOLONGX"))])
            .unwrap();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(primary(&b).as_deref(), Some("VOPU"));
    }
}
