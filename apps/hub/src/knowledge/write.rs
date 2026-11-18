//! Writing to the knowledge base (ADR 0040, part 3): new pages and rows,
//! appends, body replacements, title and property changes, moves and
//! trashing, each queued in the outbox (queue [`write_queue`]), sent to
//! Notion through [`NotionWrites`], recorded in the audit log with who
//! asked for it, and re-indexed right after ([`Knowledge::reindex_page`]).
//!
//! The operations (`knowledge.create` and friends, in
//! [`crate::service::knowledge::write`]) check everything they can before a write
//! is queued: the target is a known document, source or database of the
//! knowledge base, in a writable account the token may write, properties
//! exist and name existing options, `expect_title` matches. This module
//! holds what they share: resolving targets, encoding properties, the
//! queue and its sender.
//!
//! A create is idempotent on its key twice over: the outbox never queues
//! the same key twice, and an attempt whose outcome Notion left unclear (a
//! timeout, a 5xx) is never repeated blindly. The next attempt looks for
//! the page under its parent first and gives up, rather than create a
//! second one, when it is not found. An append with an unclear outcome is
//! not repeated either. The other writes are safe to repeat.

use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use atrium_core::api::WriteStatus;
use atrium_core::connector::{BodyEdit, PageBody};
use atrium_kb::StoredDocument;
use atrium_notion::Directory;
use atrium_notion::NotionError;
use atrium_notion::idempotency::{IdempotencyStore, KeyState};
use atrium_notion::knowledge::{encode_property, notion_id};
use atrium_notion::schema::{Schema, normalize_id};
use atrium_store::audit::AuditRecord;
use atrium_store::outbox::{Enqueued, NewEntry, Retry, Status};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::crawl::SourceSpec;
use super::source::{NodeParent, PageNode};
use super::{Knowledge, document_id, state};
use crate::db;
use crate::notion::SqliteIdempotencyStore;
use crate::registry::Registry;
use crate::service::{Error, Result};

mod notion;

pub const CREATE: &str = "knowledge.create";
pub const APPEND: &str = "knowledge.append";
pub const UPDATE: &str = "knowledge.update";
pub const MOVE: &str = "knowledge.move";
pub const DELETE: &str = "knowledge.delete";

/// How long a claimed write may take.
const LEASE: Duration = Duration::from_secs(120);
/// How often queued writes are retried in the background.
const RETRY_EVERY: Duration = Duration::from_secs(60);
/// Slack when looking for a page an unclear create may have made.
const CREATED_SLACK: chrono::Duration = chrono::Duration::minutes(2);

/// The outbox queue of knowledge writes in `account` (status texts of
/// Knowledge sources rows have their own, [`super::status::queue`]).
pub fn write_queue(account: &str) -> String {
    format!("knowledge-write:{account}")
}

/// The Notion URL of a page id.
pub fn page_url(page_id: &str) -> String {
    format!("https://www.notion.so/{}", page_id.replace('-', ""))
}

/// Where a new page goes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NewParent {
    /// A child page of this page.
    Page { page_id: String },
    /// A row of this data source.
    DataSource {
        data_source_id: String,
        /// The data source's title property.
        title_property: String,
    },
}

impl NewParent {
    pub fn id(&self) -> &str {
        match self {
            Self::Page { page_id } => page_id,
            Self::DataSource { data_source_id, .. } => data_source_id,
        }
    }
}

/// What a queued knowledge write does. Stored as the outbox payload, with
/// the actor and the document id next to it ([`Queued`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum KbWrite {
    Create {
        parent: NewParent,
        title: String,
        /// Notion property payloads by name (already encoded and checked).
        #[serde(default, skip_serializing_if = "Map::is_empty")]
        properties: Map<String, Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        markdown: Option<String>,
    },
    Append {
        page_id: String,
        markdown: String,
    },
    Update {
        page_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Map::is_empty")]
        properties: Map<String, Value>,
        /// Only [`BodyEdit::Replace`] with a base version.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<BodyEdit>,
    },
    Move {
        page_id: String,
        parent_page: String,
    },
    /// To Notion's trash, sub-pages with it.
    Trash {
        page_id: String,
        #[serde(default)]
        with_children: bool,
    },
}

impl KbWrite {
    fn page_id(&self) -> Option<&str> {
        match self {
            Self::Create { .. } => None,
            Self::Append { page_id, .. }
            | Self::Update { page_id, .. }
            | Self::Move { page_id, .. }
            | Self::Trash { page_id, .. } => Some(page_id),
        }
    }
}

/// The outbox payload.
#[derive(Debug, Serialize, Deserialize)]
struct Queued {
    #[serde(flatten)]
    write: KbWrite,
    /// The principal that asked (an API token's name).
    #[serde(default)]
    actor: Option<String>,
    /// The document written (for a create: the one it goes under, if any).
    #[serde(default)]
    document: Option<String>,
}

/// What Notion is asked to do for knowledge writes; the hub's Notion
/// clients, or a fake in tests. Ids are normalized. Only the outbox sender
/// calls the writing methods.
#[async_trait]
pub trait NotionWrites: Send + Sync {
    /// A data source's properties and options.
    async fn schema(&self, account: &str, data_source_id: &str) -> anyhow::Result<Schema>;
    /// The page's body for editing, as `tasks.body` reads a task's.
    async fn body(&self, account: &str, page_id: &str) -> anyhow::Result<PageBody>;
    /// Creates a page; returns its id. Never retried inside.
    async fn create(
        &self,
        account: &str,
        parent: &NewParent,
        title: &str,
        properties: &Map<String, Value>,
        markdown: Option<&str>,
    ) -> anyhow::Result<String>;
    /// A page titled `title` created under `parent` at or after `since`.
    async fn find_created(
        &self,
        account: &str,
        parent: &NewParent,
        title: &str,
        since: DateTime<Utc>,
    ) -> anyhow::Result<Option<String>>;
    async fn edit_body(&self, account: &str, page_id: &str, edit: &BodyEdit) -> anyhow::Result<()>;
    /// Sets the title and/or properties (encoded payloads).
    async fn update(
        &self,
        account: &str,
        page_id: &str,
        title: Option<&str>,
        properties: &Map<String, Value>,
    ) -> anyhow::Result<()>;
    /// Puts the page under another page.
    async fn move_page(
        &self,
        account: &str,
        page_id: &str,
        parent_page: &str,
    ) -> anyhow::Result<()>;
    /// Whether the page has sub-pages or databases now.
    async fn has_children(&self, account: &str, page_id: &str) -> anyhow::Result<bool>;
    /// To the trash; one already gone counts.
    async fn trash(&self, account: &str, page_id: &str) -> anyhow::Result<()>;
}

/// A create that made its page but could not write the whole body.
#[derive(Debug)]
pub struct PartialCreate {
    pub page_id: String,
    pub error: String,
}

impl std::fmt::Display for PartialCreate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the page was created ({}) but only part of its body was written ({}): append the rest",
            page_url(&self.page_id),
            self.error
        )
    }
}

impl std::error::Error for PartialCreate {}

/// Where a new document goes, resolved from `under`.
#[derive(Debug, Clone)]
pub struct Target {
    pub account: String,
    pub parent: NewParent,
    /// The document it goes under, when that is one.
    pub document: Option<String>,
    /// What `under` named, for messages.
    pub name: String,
}

/// One processed write.
#[derive(Debug, Clone)]
pub struct WriteReport {
    pub outbox_id: i64,
    pub status: WriteStatus,
    pub error: Option<String>,
    /// The page written.
    pub page_id: Option<String>,
    /// Its document, when it is indexed now.
    pub document: Option<String>,
}

/// One sender at a time, so a caller waiting for its write finds it in its
/// own flush.
fn sending() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn scoped_key(account: &str, key: &str) -> String {
    format!("knowledge:{account}/{key}")
}

/// `s` in lowercase with runs of whitespace collapsed, for titles.
pub fn collapse(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn notion_err(e: &anyhow::Error) -> Option<&NotionError> {
    e.chain().find_map(|c| c.downcast_ref::<NotionError>())
}

/// How the outbox treats a failed knowledge write.
fn retry_of(write: &KbWrite, e: &anyhow::Error) -> (Retry, String) {
    use atrium_core::Error as E;
    let msg = format!("{e:#}");
    if let Some(n) = notion_err(e) {
        if let NotionError::RateLimited { retry_after } = n {
            return (Retry::After(Duration::from_secs(*retry_after)), msg);
        }
        if n.is_ambiguous() {
            return match write {
                KbWrite::Create { .. } => (Retry::After(Duration::from_secs(60)), msg),
                KbWrite::Append { .. } => (
                    Retry::Never,
                    format!(
                        "{msg}: Notion may have added it; read the body before appending again"
                    ),
                ),
                _ => (Retry::Backoff, msg),
            };
        }
        return match n {
            NotionError::Api { status, .. } if *status == 409 => (Retry::Backoff, msg),
            NotionError::Api { .. } | NotionError::ReadOnly { .. } => (Retry::Never, msg),
            _ => (Retry::Backoff, msg),
        };
    }
    if e.downcast_ref::<PartialCreate>().is_some() {
        return (Retry::Never, msg);
    }
    match e.chain().find_map(|c| c.downcast_ref::<E>()) {
        Some(E::RateLimited(s)) => (Retry::After(Duration::from_secs(*s)), msg),
        Some(E::NeedsReconciliation(_)) => (Retry::After(Duration::from_secs(60)), msg),
        Some(E::Config(_) | E::NotFound(_) | E::Mapping(_) | E::Conflict(_)) => (Retry::Never, msg),
        _ => (Retry::Backoff, msg),
    }
}

/// The task or calendar database `id` is, if it is one: those have their
/// own operations and are never written here.
pub fn reserved_database(registry: &Registry, id: &str) -> Option<&'static str> {
    let id = normalize_id(id);
    let is = |c: &atrium_core::model::ContainerRef| normalize_id(&c.container_id) == id;
    if registry
        .targets
        .iter()
        .chain(&registry.read_only)
        .any(|t| is(&t.container))
        || registry
            .projects
            .iter()
            .any(|p| p.task_containers.iter().any(is))
    {
        return Some("a task database: use the task operations (tasks.create)");
    }
    if registry
        .projects
        .iter()
        .any(|p| p.calendar_containers.iter().any(is))
    {
        return Some("a calendar database: use the meeting operations (meetings.create)");
    }
    None
}

impl Knowledge {
    /// Hands the knowledge base what writes to Notion. Only the first call
    /// counts.
    pub fn attach_writer(&self, writer: Arc<dyn NotionWrites>) {
        let _ = self.writer.set(writer);
    }

    fn writer(&self) -> Result<Arc<dyn NotionWrites>> {
        self.writer.get().cloned().ok_or_else(|| {
            Error::Unavailable("the knowledge base cannot write to Notion here".into())
        })
    }

    // ---- Resolving ----

    /// The document `reference` names (a document id, Notion URL or page
    /// id) in one of `accounts`.
    pub async fn find_document(
        &self,
        reference: &str,
        accounts: &[String],
    ) -> Result<StoredDocument> {
        let reference = reference.trim();
        let scope = super::ReadScope {
            accounts: Some(accounts.to_vec()),
            exclude_projects: Vec::new(),
        };
        if let Some(d) = self.find_stored(reference, &scope).await?
            && d.meta.page_id.is_some()
        {
            return Ok(d);
        }
        Err(Error::NotFound(format!(
            "no knowledge document {reference:?} (a document id, Notion URL or page id from knowledge search or list)"
        )))
    }

    async fn specs(&self) -> Result<Vec<SourceSpec>> {
        let db = self.db.clone();
        let rows = db::blocking(move || state::load_sources(&db)).await?;
        Ok(rows
            .iter()
            .filter_map(|r| serde_json::from_str(&r.spec).ok())
            .collect())
    }

    /// The source whose root is `page_id` in `account`, if one is.
    pub async fn source_rooted_at(&self, account: &str, page_id: &str) -> Result<Option<String>> {
        let id = normalize_id(page_id);
        Ok(self
            .specs()
            .await?
            .into_iter()
            .find(|s| {
                s.account == account && s.root.as_deref().map(normalize_id) == Some(id.clone())
            })
            .map(|s| s.id))
    }

    /// The documents directly under `doc`.
    pub async fn children_of(&self, doc: &str) -> Result<Vec<StoredDocument>> {
        let f = atrium_kb::DocFilter {
            parent: Some(Some(doc.to_owned())),
            ..atrium_kb::DocFilter::default()
        };
        Ok(self
            .ingest_kb
            .list_documents(&f, 0, super::read::MAX_LIST)
            .await
            .map_err(anyhow::Error::from)?
            .documents)
    }

    /// Whether `doc` is `ancestor` or lies below it.
    pub async fn is_within(&self, doc: &str, ancestor: &str) -> Result<bool> {
        let mut at = Some(doc.to_owned());
        let mut seen = BTreeSet::new();
        while let Some(d) = at {
            if d == ancestor {
                return Ok(true);
            }
            if !seen.insert(d.clone()) {
                break;
            }
            at = self
                .ingest_kb
                .get_document(&d)
                .await
                .map_err(anyhow::Error::from)?
                .and_then(|x| x.meta.parent_id);
        }
        Ok(false)
    }

    /// The live page (title, parent), read from Notion now.
    pub async fn live_page(&self, account: &str, page_id: &str) -> Result<PageNode> {
        let (notion, _) = self
            .runtime()
            .map_err(|e| Error::Unavailable(format!("{e:#}")))?;
        notion.page(account, page_id).await.map_err(|e| {
            if super::source::is_unshared(&e) {
                Error::NotFound(format!("Notion has no page {page_id} for this integration (deleted, or not shared): {e:#}"))
            } else {
                Error::Unavailable(format!("cannot read the page from Notion: {e:#}"))
            }
        })
    }

    /// Where `under` puts a new document: a knowledge source (its id), a
    /// knowledge document (a child page), or a database the knowledge base
    /// crawls (a row). Only in `accounts`.
    pub async fn resolve_target(
        &self,
        under: &str,
        accounts: &[String],
        registry: &Registry,
    ) -> Result<Target> {
        let under = under.trim();
        if under.is_empty() {
            return Err(Error::BadInput(
                "give `under`: a source id, a document, or a database inside a source".into(),
            ));
        }
        let (db, nodes_db) = (self.db.clone(), self.db.clone());
        let rows = db::blocking(move || state::load_sources(&db)).await?;
        let nodes = db::blocking(move || state::load_nodes(&nodes_db)).await?;
        // A source, by id.
        if let Some(row) = rows.iter().find(|r| r.id == under) {
            let spec: SourceSpec = serde_json::from_str(&row.spec)
                .map_err(|e| Error::Internal(anyhow::anyhow!("source {under}: {e}")))?;
            if !accounts.contains(&spec.account) {
                return Err(Error::NotFound(format!("no knowledge source {under:?}")));
            }
            if !spec.enabled {
                return Err(Error::Conflict(format!(
                    "source {under:?} is turned off: nothing is indexed there"
                )));
            }
            let Some(root) = spec.root.clone() else {
                return Err(Error::Conflict(format!(
                    "source {under:?} has no readable root yet (see knowledge sources)"
                )));
            };
            let name = spec.name.clone().unwrap_or_else(|| under.to_owned());
            return match row.root_kind.as_deref() {
                Some("database") => {
                    let node = nodes
                        .iter()
                        .find(|((a, id), n)| {
                            a == &spec.account
                                && n.kind == "database"
                                && (id == &root || n.data_sources.contains(&root))
                        })
                        .map(|(_, n)| n.clone());
                    let Some(node) = node else {
                        return Err(Error::Conflict(format!(
                            "source {under:?} is a database the last crawl did not read"
                        )));
                    };
                    let parent = self.row_parent(&spec.account, &node, &name).await?;
                    Ok(Target {
                        account: spec.account.clone(),
                        parent,
                        document: None,
                        name,
                    })
                }
                _ => Ok(Target {
                    account: spec.account.clone(),
                    parent: NewParent::Page {
                        page_id: normalize_id(&root),
                    },
                    document: Some(document_id(&spec.account, &normalize_id(&root))),
                    name,
                }),
            };
        }
        // A document.
        match self.find_document(under, accounts).await {
            Ok(d) => {
                let (Some(account), Some(page)) = (d.meta.account.clone(), d.meta.page_id.clone())
                else {
                    return Err(Error::NotFound(format!("{under:?} is not a Notion page")));
                };
                return Ok(Target {
                    account,
                    parent: NewParent::Page {
                        page_id: normalize_id(&page),
                    },
                    document: Some(d.id.clone()),
                    name: d.title,
                });
            }
            Err(Error::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
        // A database inside a source.
        if let Some(id) = notion_id(under) {
            if let Some(why) = reserved_database(registry, &id) {
                return Err(Error::Conflict(format!("{under:?} is {why}")));
            }
            let found = nodes.iter().find(|((a, nid), n)| {
                accounts.contains(a)
                    && n.kind == "database"
                    && n.placement.is_some()
                    && (nid == &id || n.data_sources.contains(&id))
            });
            if let Some(((account, _), node)) = found {
                let parent = self.row_parent(account, node, &node.title).await?;
                return Ok(Target {
                    account: account.clone(),
                    parent,
                    document: None,
                    name: node.title.clone(),
                });
            }
        }
        Err(Error::NotFound(format!(
            "{under:?} is not in the knowledge base: give a source id (knowledge sources), a \
             document (id, Notion URL or page id) or a database inside a source"
        )))
    }

    async fn row_parent(&self, account: &str, node: &state::Node, name: &str) -> Result<NewParent> {
        let ds = match node.data_sources.as_slice() {
            [one] => one.clone(),
            [] => {
                return Err(Error::Conflict(format!(
                    "database {name:?} has no data source the hub knows"
                )));
            }
            _ => {
                return Err(Error::Conflict(format!(
                    "database {name:?} has several data sources ({}): give the one to write to",
                    node.data_sources.join(", ")
                )));
            }
        };
        let schema = self.schema(account, &ds).await?;
        let title_property = schema
            .title_property()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "Name".into());
        Ok(NewParent::DataSource {
            data_source_id: ds,
            title_property,
        })
    }

    async fn schema(&self, account: &str, data_source_id: &str) -> Result<Schema> {
        self.writer()?
            .schema(account, data_source_id)
            .await
            .map_err(|e| {
                Error::Unavailable(format!("cannot read the database's properties: {e:#}"))
            })
    }

    /// Checks `values` (property name → simple value, `null` to clear)
    /// against the data source's schema and encodes them for Notion. Names
    /// match exactly, or else ignoring case. The title is not a property
    /// here; read-only kinds (formulas, rollups, files, ...) are refused.
    pub async fn encode_properties(
        &self,
        account: &str,
        data_source_id: &str,
        values: &Map<String, Value>,
        dir: &Directory,
    ) -> Result<Map<String, Value>> {
        let mut out = Map::new();
        if values.is_empty() {
            return Ok(out);
        }
        let schema = self.schema(account, data_source_id).await?;
        for (name, value) in values {
            let p = schema
                .get(name.trim())
                .or_else(|| {
                    schema
                        .properties
                        .iter()
                        .find(|p| p.name.eq_ignore_ascii_case(name.trim()))
                })
                .ok_or_else(|| {
                    let names: Vec<&str> =
                        schema.properties.iter().map(|p| p.name.as_str()).collect();
                    Error::BadInput(format!(
                        "database {:?} has no property {name:?}; its properties: {}",
                        schema.name,
                        names.join(", ")
                    ))
                })?;
            if matches!(p.kind, atrium_notion::api::PropertyKind::Title) {
                return Err(Error::BadInput(format!(
                    "{:?} is the title: give it as the title",
                    p.name
                )));
            }
            if !atrium_notion::knowledge::writable_property(&p.kind) {
                return Err(Error::BadInput(format!(
                    "property {:?} ({}) cannot be written",
                    p.name,
                    p.kind.type_name()
                )));
            }
            let encoded = encode_property(account, p, value, dir)
                .map_err(|e| Error::BadInput(e.to_string()))?;
            out.insert(p.name.clone(), encoded);
        }
        Ok(out)
    }

    /// The data source a row page belongs to, read from Notion now.
    pub async fn row_data_source(&self, account: &str, page_id: &str) -> Result<String> {
        match self.live_page(account, page_id).await?.parent {
            NodeParent::DataSource { data_source_id, .. } => Ok(data_source_id),
            _ => Err(Error::BadInput(
                "properties are for rows of a database; this document is a page".into(),
            )),
        }
    }

    /// The body of a document's page, for editing.
    pub async fn page_body(&self, account: &str, page_id: &str) -> Result<PageBody> {
        self.writer()?
            .body(account, page_id)
            .await
            .map_err(|e| Error::Unavailable(format!("cannot read the body from Notion: {e:#}")))
    }

    // ---- Queue and send ----

    /// Queues `write` as `actor`; returns the outbox entry. A reused key
    /// must name the same kind of write.
    pub async fn queue_write(
        &self,
        account: &str,
        action: &str,
        write: &KbWrite,
        key: &str,
        actor: &str,
        document: Option<&str>,
    ) -> Result<i64> {
        let mut payload = serde_json::to_value(write).map_err(anyhow::Error::from)?;
        payload["actor"] = actor.into();
        if let Some(d) = document {
            payload["document"] = d.into();
        }
        let (outbox, queue, action_, key_) = (
            self.outbox.clone(),
            write_queue(account),
            action.to_owned(),
            key.to_owned(),
        );
        let queued = db::blocking(move || -> anyhow::Result<(Enqueued, bool)> {
            let q = outbox.enqueue(&NewEntry {
                idempotency_key: &key_,
                connector: &queue,
                action: &action_,
                payload: &payload,
            })?;
            let same = match q {
                Enqueued::Existing(id) => outbox
                    .get(id)?
                    .is_some_and(|e| e.connector == queue && e.action == action_),
                _ => true,
            };
            Ok((q, same))
        })
        .await?;
        if !queued.1 {
            return Err(Error::Conflict(
                "this idempotency key was already used for another write".into(),
            ));
        }
        Ok(queued.0.id())
    }

    /// Sends every due write queued for `account`, one at a time, and
    /// re-indexes what was written. Read-only accounts fail theirs.
    pub async fn send_writes(&self, account: &str) -> Vec<WriteReport> {
        let _one = sending().lock().await;
        let mut reports = Vec::new();
        loop {
            let (outbox, q) = (self.outbox.clone(), write_queue(account));
            let claimed = match db::blocking(move || outbox.claim(Some(&q), 1, LEASE)).await {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(error = %e, "kb: cannot claim a knowledge write");
                    break;
                }
            };
            let Some(entry) = claimed.into_iter().next() else {
                break;
            };
            reports.push(self.send_one(account, entry).await);
        }
        reports
    }

    async fn fail(&self, claim: atrium_store::outbox::Claim, msg: &str, retry: Retry) -> Status {
        let (outbox, msg) = (self.outbox.clone(), msg.to_owned());
        db::blocking(move || outbox.fail(claim, &msg, retry))
            .await
            .unwrap_or_else(|e| {
                tracing::error!(error = %e, "kb: cannot record a failed knowledge write");
                Status::Pending
            })
    }

    async fn send_one(&self, account: &str, entry: atrium_store::outbox::Entry) -> WriteReport {
        let claim = entry.claim();
        let outbox_id = entry.id;
        let report = |status, error: Option<String>, page_id: Option<String>| WriteReport {
            outbox_id,
            status,
            error,
            page_id,
            document: None,
        };
        let q: Queued = match serde_json::from_value(entry.payload.clone()) {
            Ok(q) => q,
            Err(e) => {
                let msg = format!("bad payload: {e}");
                self.fail(claim, &msg, Retry::Never).await;
                return report(WriteStatus::Failed, Some(msg), None);
            }
        };
        let writable = self.runtime().is_ok_and(|(n, _)| n.is_writable(account));
        if !writable {
            let msg = format!("notion account {account:?} is read-only (or unknown): not written");
            self.fail(claim, &msg, Retry::Never).await;
            return report(
                WriteStatus::Failed,
                Some(msg),
                q.write.page_id().map(str::to_owned),
            );
        }
        let writer = match self.writer() {
            Ok(w) => w,
            Err(e) => {
                let msg = e.to_string();
                self.fail(claim, &msg, Retry::Backoff).await;
                return report(WriteStatus::Queued, Some(msg), None);
            }
        };
        let done = self
            .dispatch(writer.as_ref(), account, &q.write, &entry.idempotency_key)
            .await;
        let page_id = match done {
            Ok(p) => p,
            Err(e) => {
                let (retry, msg) = retry_of(&q.write, &e);
                let status = self.fail(claim, &msg, retry).await;
                tracing::warn!(outbox = outbox_id, error = %msg, "kb: knowledge write failed");
                let status = if status == Status::Pending {
                    WriteStatus::Queued
                } else {
                    WriteStatus::Failed
                };
                return report(status, Some(msg), q.write.page_id().map(str::to_owned));
            }
        };
        // Recorded before anything else, so the write is never repeated.
        let detail = audit_detail(&q, &page_id);
        let (outbox, connector, action, target) = (
            self.outbox.clone(),
            write_queue(account),
            entry.action.clone(),
            page_id.clone(),
        );
        let completed = db::blocking(move || {
            outbox.complete(
                claim,
                &AuditRecord {
                    connector: &connector,
                    action: &action,
                    target: Some(&target),
                    detail: Some(&detail),
                },
            )
        })
        .await;
        if let Err(e) = completed {
            tracing::error!(error = %e, "kb: cannot complete a knowledge write");
        }
        let document = self.after_write(account, &q.write, &page_id).await;
        WriteReport {
            outbox_id,
            status: WriteStatus::Sent,
            error: None,
            page_id: Some(page_id),
            document,
        }
    }

    /// Re-indexes the page written, so a search right after finds it.
    async fn after_write(&self, account: &str, write: &KbWrite, page_id: &str) -> Option<String> {
        if let KbWrite::Move { .. } = write {
            // Placed again under its new parent, not where it was.
            let (db, a, p) = (self.db.clone(), account.to_owned(), page_id.to_owned());
            let cleared = db::blocking(move || -> anyhow::Result<()> {
                db.conn()?.execute(
                    "UPDATE knowledge_nodes SET placement = NULL WHERE account = ?1 AND node_id = ?2",
                    rusqlite::params![a, p],
                )?;
                Ok(())
            })
            .await;
            if let Err(e) = cleared {
                tracing::warn!(error = %e, "kb: cannot clear a moved page's placement");
            }
        }
        match self.reindex_page(account, page_id).await {
            Ok(doc) => doc,
            Err(e) => {
                tracing::info!(page = %page_id, error = %format!("{e:#}"), "kb: re-index after a write failed; the next pass picks it up");
                None
            }
        }
    }

    async fn dispatch(
        &self,
        w: &dyn NotionWrites,
        account: &str,
        write: &KbWrite,
        key: &str,
    ) -> anyhow::Result<String> {
        match write {
            KbWrite::Create {
                parent,
                title,
                properties,
                markdown,
            } => {
                self.create_once(
                    w,
                    account,
                    parent,
                    title,
                    properties,
                    markdown.as_deref(),
                    key,
                )
                .await
            }
            KbWrite::Append { page_id, markdown } => {
                w.edit_body(
                    account,
                    page_id,
                    &BodyEdit::Append {
                        markdown: markdown.clone(),
                    },
                )
                .await?;
                Ok(page_id.clone())
            }
            KbWrite::Update {
                page_id,
                title,
                properties,
                body,
            } => {
                // The body first: it is the part that can conflict.
                if let Some(edit) = body {
                    w.edit_body(account, page_id, edit).await?;
                }
                if title.is_some() || !properties.is_empty() {
                    w.update(account, page_id, title.as_deref(), properties)
                        .await?;
                }
                Ok(page_id.clone())
            }
            KbWrite::Move {
                page_id,
                parent_page,
            } => {
                w.move_page(account, page_id, parent_page).await?;
                Ok(page_id.clone())
            }
            KbWrite::Trash {
                page_id,
                with_children,
            } => {
                if !with_children && w.has_children(account, page_id).await? {
                    return Err(atrium_core::Error::Conflict(
                        "the page has sub-pages now: nothing was deleted (ask the user, then delete with its sub-pages)"
                            .into(),
                    )
                    .into());
                }
                w.trash(account, page_id).await?;
                Ok(page_id.clone())
            }
        }
    }

    /// Creates the page once per key: a committed key returns its page, an
    /// unclear earlier attempt is looked for instead of repeated.
    #[allow(clippy::too_many_arguments)]
    async fn create_once(
        &self,
        w: &dyn NotionWrites,
        account: &str,
        parent: &NewParent,
        title: &str,
        properties: &Map<String, Value>,
        markdown: Option<&str>,
        key: &str,
    ) -> anyhow::Result<String> {
        let store = SqliteIdempotencyStore::new(self.db.clone());
        let scoped = scoped_key(account, key);
        match store.get(&scoped).await? {
            Some(KeyState::Committed { page_id }) => return Ok(page_id),
            Some(KeyState::Abandoned) => {
                anyhow::bail!("idempotency key {key:?} was abandoned; nothing is created")
            }
            Some(KeyState::Pending { started_at }) => {
                return match w
                    .find_created(account, parent, title, started_at - CREATED_SLACK)
                    .await?
                {
                    Some(id) => {
                        let id = normalize_id(&id);
                        store
                            .put(
                                &scoped,
                                KeyState::Committed {
                                    page_id: id.clone(),
                                },
                            )
                            .await?;
                        Ok(id)
                    }
                    None => Err(atrium_core::Error::Conflict(format!(
                        "an earlier attempt may have created {title:?} and no such page is found \
                         under {}: nothing more is created; look there in Notion",
                        page_url(parent.id())
                    ))
                    .into()),
                };
            }
            None => {}
        }
        store
            .put(
                &scoped,
                KeyState::Pending {
                    started_at: Utc::now(),
                },
            )
            .await?;
        match w.create(account, parent, title, properties, markdown).await {
            Ok(id) => {
                let id = normalize_id(&id);
                store
                    .put(
                        &scoped,
                        KeyState::Committed {
                            page_id: id.clone(),
                        },
                    )
                    .await?;
                Ok(id)
            }
            Err(e) => {
                if let Some(p) = e.downcast_ref::<PartialCreate>() {
                    store
                        .put(
                            &scoped,
                            KeyState::Committed {
                                page_id: normalize_id(&p.page_id),
                            },
                        )
                        .await?;
                    return Err(e);
                }
                match notion_err(&e) {
                    Some(n) if n.committed_id().is_some() => {
                        let id = normalize_id(n.committed_id().unwrap_or_default());
                        store
                            .put(
                                &scoped,
                                KeyState::Committed {
                                    page_id: id.clone(),
                                },
                            )
                            .await?;
                        Ok(id)
                    }
                    // Keep it pending: the next attempt looks for the page.
                    Some(n) if n.is_ambiguous() => Err(e),
                    _ => {
                        // Refused: nothing was created.
                        store.remove(&scoped).await?;
                        Err(e)
                    }
                }
            }
        }
    }

    /// Where an outbox entry stands, for a caller whose wait ran out: its
    /// status, last error and the page it wrote (if known).
    pub async fn write_outcome(
        &self,
        outbox_id: i64,
    ) -> Result<(WriteStatus, Option<String>, Option<String>)> {
        let outbox = self.outbox.clone();
        let entry = db::blocking(move || outbox.get(outbox_id))
            .await
            .map_err(anyhow::Error::from)?;
        let Some(e) = entry else {
            return Ok((
                WriteStatus::Failed,
                Some(format!("outbox entry {outbox_id} is missing")),
                None,
            ));
        };
        let status = match e.status {
            Status::Done => WriteStatus::Sent,
            Status::Failed => WriteStatus::Failed,
            _ => WriteStatus::Queued,
        };
        let q: Option<Queued> = serde_json::from_value(e.payload.clone()).ok();
        let mut page = q
            .as_ref()
            .and_then(|q| q.write.page_id().map(str::to_owned));
        if page.is_none()
            && let Some(account) = e.connector.strip_prefix("knowledge-write:")
        {
            let store = SqliteIdempotencyStore::new(self.db.clone());
            if let Ok(Some(KeyState::Committed { page_id })) =
                store.get(&scoped_key(account, &e.idempotency_key)).await
            {
                page = Some(page_id);
            }
        }
        Ok((status, e.last_error, page))
    }

    /// The accounts with knowledge sources.
    async fn source_accounts(&self) -> Vec<String> {
        let db = self.db.clone();
        let rows = db::blocking(move || state::load_sources(&db))
            .await
            .unwrap_or_default();
        let set: BTreeSet<String> = rows.into_iter().map(|r| r.account).collect();
        set.into_iter().collect()
    }

    /// The background job that retries queued knowledge writes.
    pub fn spawn_writes(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(RETRY_EVERY).await;
                for account in self.source_accounts().await {
                    for r in self.send_writes(&account).await {
                        match r.status {
                            WriteStatus::Sent => tracing::info!(
                                outbox = r.outbox_id,
                                "kb: queued knowledge write sent"
                            ),
                            _ => {
                                tracing::warn!(outbox = r.outbox_id, error = ?r.error, "kb: queued knowledge write not sent")
                            }
                        }
                    }
                }
            }
        })
    }
}

/// The audit record's detail: who asked, which document, what changed.
fn audit_detail(q: &Queued, page_id: &str) -> Value {
    let mut d = json!({
        "actor": q.actor,
        "page_id": page_id,
        "url": page_url(page_id),
    });
    if let Some(doc) = &q.document {
        d["document"] = doc.clone().into();
    }
    match &q.write {
        KbWrite::Create {
            parent,
            title,
            properties,
            ..
        } => {
            d["title"] = title.clone().into();
            d["parent"] = parent.id().into();
            if !properties.is_empty() {
                d["properties"] = properties.keys().cloned().collect::<Vec<_>>().into();
            }
        }
        KbWrite::Append { markdown, .. } => {
            d["appended_chars"] = markdown.chars().count().into();
        }
        KbWrite::Update {
            title,
            properties,
            body,
            ..
        } => {
            let mut changed: Vec<String> = Vec::new();
            if let Some(t) = title {
                changed.push("title".into());
                d["title"] = t.clone().into();
            }
            changed.extend(properties.keys().cloned());
            if body.is_some() {
                changed.push("body".into());
            }
            d["changed"] = changed.into();
        }
        KbWrite::Move { parent_page, .. } => {
            d["parent"] = parent_page.clone().into();
        }
        KbWrite::Trash { with_children, .. } => {
            d["with_children"] = (*with_children).into();
        }
    }
    d
}
