//! Request and response bodies of the knowledge operations (ADR 0040):
//! `knowledge.list`, `knowledge.get`, `knowledge.sources` and
//! `knowledge.refresh`, and the writes (`knowledge.body`, `.create`,
//! `.append`, `.update`, `.move`, `.delete`). `knowledge.search` answers
//! [`crate::api::SearchResponse`], whose hits carry the same document
//! fields.
//!
//! Documents are named by their id (`notion:<account>:<page id>`), which
//! every listing and hit returns; `knowledge.get` also takes a Notion URL
//! or page id.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The kind of a knowledge document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeKind {
    /// A Notion page.
    Page,
    /// A row of a Notion database.
    Row,
}

/// Filters shared by `knowledge.search` and `knowledge.list`. Empty fields
/// do not filter; all given ones must hold.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct KnowledgeFilter {
    /// Only documents of this project (an id from projects.list).
    pub project: Option<String>,
    /// Only these knowledge sources, by id or name from
    /// knowledge.sources. Repeatable.
    pub source: Vec<String>,
    /// Only documents at or below this: a document (id, Notion URL or page
    /// id) or a breadcrumb path of whole titles (`Wiki > Infra`, any case).
    pub under: Option<String>,
    /// Property equality, `Name=Value` (any case; `Yes`/`No` for
    /// checkboxes). Repeatable; all must hold.
    #[serde(rename = "where")]
    pub where_: Vec<String>,
    /// Only the direct children of this document (id, Notion URL or page id).
    pub parent: Option<String>,
    /// Only documents at the top of their source.
    pub top_level: bool,
    /// Only pages or only database rows.
    pub kind: Option<KnowledgeKind>,
    /// Only rows of this database (its id or URL).
    pub database: Option<String>,
    /// Documents of archived projects are left out unless set, or unless
    /// `project` names one.
    pub include_archived: bool,
}

/// Query of `GET /v1/search` (`knowledge.search`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct KnowledgeSearchQuery {
    /// What to look for, in words.
    pub q: String,
    #[serde(flatten)]
    pub filter: KnowledgeFilter,
    /// How many hits to return, one per document (default 5, at most 20).
    pub limit: Option<usize>,
}

/// Query of `GET /v1/knowledge/documents` (`knowledge.list`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct KnowledgeListQuery {
    #[serde(flatten)]
    pub filter: KnowledgeFilter,
    /// Where to start: a previous answer's `next_offset`.
    pub offset: Option<usize>,
    /// Default 50, at most 200.
    pub limit: Option<usize>,
}

/// Query of `GET /v1/knowledge/documents/{document}` (`knowledge.get`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct KnowledgeGetQuery {
    /// Only the section under this heading (`Costs`, or `Plan > Risks`);
    /// the document's `headings` list them.
    pub section: Option<String>,
}

/// A database a row belongs to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct KnowledgeDatabase {
    pub id: String,
    pub name: String,
}

/// A related document (parent or child), briefly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct KnowledgeDocRef {
    /// Pass it to knowledge.get.
    pub id: String,
    pub title: String,
    pub url: Option<String>,
    pub kind: Option<KnowledgeKind>,
}

/// One document in a listing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct KnowledgeDocumentSummary {
    /// `notion:<account>:<page id>`. Pass it to knowledge.get.
    pub id: String,
    pub title: String,
    /// The Notion page: link the title to it when you cite the document.
    pub url: Option<String>,
    pub project: Option<String>,
    pub account: Option<String>,
    pub page_id: Option<String>,
    /// The knowledge source it was found in (knowledge.sources).
    pub source_id: Option<String>,
    pub source_name: Option<String>,
    pub kind: Option<KnowledgeKind>,
    /// Breadcrumb: titles from the source's root down to the document.
    pub path: Vec<String>,
    /// The document it sits under, if any.
    pub parent_id: Option<String>,
    /// The database of a row.
    pub database: Option<KnowledgeDatabase>,
    /// A row's properties as readable values: names of selects, people
    /// and relations, dates, numbers, `Yes`/`No`.
    pub properties: BTreeMap<String, Vec<String>>,
    /// Last edited in Notion.
    pub updated_at: Option<DateTime<Utc>>,
}

/// One document, whole (`knowledge.get`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct KnowledgeDocument {
    #[serde(flatten)]
    pub summary: KnowledgeDocumentSummary,
    /// The body as Markdown, or only the asked-for section.
    pub markdown: String,
    /// The heading asked for, when only its section is returned.
    pub section: Option<String>,
    /// The body's headings, in order: pass one as `section`.
    pub headings: Vec<String>,
    pub parent: Option<KnowledgeDocRef>,
    /// Sub-pages, and rows of databases on the page, in path order (at
    /// most 200; knowledge.list with `parent` pages through more).
    pub children: Vec<KnowledgeDocRef>,
}

/// `knowledge.list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct KnowledgeDocumentList {
    /// By source, then path: a parent before its children.
    pub documents: Vec<KnowledgeDocumentSummary>,
    /// Documents matching in all.
    pub total: usize,
    /// Pass it as `offset` for the next page; absent on the last.
    pub next_offset: Option<usize>,
    /// More documents matched than this page holds.
    pub truncated: bool,
}

/// Where a knowledge source is defined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeOrigin {
    /// A project's page (with its sub-pages).
    Project,
    /// A `kb.sources` entry in the hub's config.
    Config,
    /// A row of a Knowledge sources database in Notion.
    Database,
}

/// One knowledge source and how its last crawl went.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct KnowledgeSource {
    /// Pass it as `source` to knowledge.search, knowledge.list and
    /// knowledge.refresh.
    pub id: String,
    pub name: String,
    pub account: String,
    pub origin: KnowledgeOrigin,
    /// The link as configured, or the root's URL.
    pub link: Option<String>,
    /// The root page or database id.
    pub root_id: Option<String>,
    /// `page` or `database`, once read.
    pub root_kind: Option<String>,
    /// What lives there and what to write there. Read it before you rely
    /// on or add to the source.
    pub purpose: String,
    pub project: Option<String>,
    pub enabled: bool,
    /// `ok`, `disabled`, `problem`, `unreadable` (not shared with the
    /// integration) or `failed` (read error; the last version is kept).
    pub state: String,
    pub message: Option<String>,
    /// A crawl limit it hit, e.g. `stopped at 1000 pages`.
    pub limit: Option<String>,
    /// Documents indexed from it.
    pub documents: usize,
    pub last_crawl: Option<DateTime<Utc>>,
    /// Its row in a Knowledge sources database, if it has one.
    pub row_url: Option<String>,
}

/// `knowledge.sources`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct KnowledgeSourceList {
    /// By name.
    pub sources: Vec<KnowledgeSource>,
    /// Always false: every source is listed.
    pub truncated: bool,
}

/// Body of `POST /v1/knowledge/refresh` (`knowledge.refresh`): give
/// `source` or `document`, or neither for everything the caller may read.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct RefreshKnowledgeRequest {
    /// A source id or name from knowledge.sources.
    pub source: Option<String>,
    /// A document id, Notion URL or page id: read again even if Notion
    /// says it is unchanged.
    pub document: Option<String>,
}

/// What `knowledge.refresh` did.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct KnowledgeRefreshReport {
    /// `all`, `sources` (the sources of the caller's accounts), `source`
    /// or `document`.
    pub scope: String,
    /// False when it is still running after the hub stopped waiting (about
    /// 40 s): it carries on, and knowledge.sources shows its `last_crawl`.
    pub done: bool,
    /// The document refreshed, for `document`.
    pub document_id: Option<String>,
    pub sources: usize,
    /// Documents reached.
    pub documents: usize,
    /// Read again because they changed.
    pub rendered: usize,
    pub unchanged: usize,
    /// No longer reached, so removed.
    pub deleted: usize,
    /// Could not be read; their last version is kept.
    pub failed: usize,
}

// ---- Writes ----

/// `knowledge.create`: a new page or row.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct CreateKnowledgeRequest {
    /// Where it goes: a knowledge source id (from the sources listing; a
    /// page source gets a child page, a database source a row), a
    /// knowledge document (its id, Notion URL or page id: a child page),
    /// or a database inside a source (its id or URL: a row).
    pub under: String,
    pub title: String,
    /// The page body, in the Notion-flavored Markdown task bodies use.
    #[serde(default)]
    pub body: Option<String>,
    /// For a row: properties by name, as its other rows have them. Select
    /// and status values must be existing options; people are person ids,
    /// relations page ids; `null` leaves one empty.
    #[serde(default)]
    pub properties: serde_json::Map<String, serde_json::Value>,
    /// Reuse the same key when retrying: nothing is created twice.
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// `knowledge.append`: Markdown added at the end of a body.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AppendKnowledgeRequest {
    pub markdown: String,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// `knowledge.update`: a risky change to one document.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct UpdateKnowledgeRequest {
    /// Part of the document's current title (case-insensitive): nothing
    /// changes unless it matches.
    pub expect_title: String,
    #[serde(default)]
    pub title: Option<String>,
    /// For a row: properties by name (`null` clears one), as in create.
    #[serde(default)]
    pub properties: serde_json::Map<String, serde_json::Value>,
    /// Replaces the whole body with this Markdown. Needs `body_version`.
    #[serde(default)]
    pub body: Option<String>,
    /// The `version` `knowledge.body` gave: refused if the body changed.
    #[serde(default)]
    pub body_version: Option<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// `knowledge.move`: under another page of the knowledge base.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct MoveKnowledgeRequest {
    /// The new parent: a page source's id or a knowledge document, in the
    /// same account.
    pub under: String,
    /// Part of the document's current title (case-insensitive).
    pub expect_title: String,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// `knowledge.delete`: one document to Notion's trash.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct DeleteKnowledgeQuery {
    /// Part of the document's current title (case-insensitive).
    pub expect_title: String,
    /// Trash its sub-pages with it; without this, a document with
    /// sub-pages is refused.
    #[serde(default)]
    pub with_children: bool,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// A knowledge document's body for editing (`knowledge.body`), as
/// `tasks.body` gives a task's.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct KnowledgeBody {
    pub document_id: String,
    pub title: String,
    pub url: Option<String>,
    /// The body as Markdown, read from Notion now.
    pub markdown: String,
    /// Whether `knowledge.update` can replace it without losing content.
    pub editable: bool,
    /// Why it cannot (sub-pages, synced blocks, a read-only account, ...).
    pub reason: Option<String>,
    /// Pass it back as `body_version` to replace the body.
    pub version: String,
    pub truncated: bool,
}

/// The document a write touched.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WrittenDocument {
    /// Its knowledge document id (`notion:<account>:<page id>`).
    pub id: String,
    pub title: String,
    pub url: Option<String>,
    /// Breadcrumb from its source's root, once indexed.
    pub path: Vec<String>,
    /// Whether it is in the index (searchable) now.
    pub indexed: bool,
}

/// What a knowledge write did.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct KnowledgeWriteResult {
    /// `sent`, `queued` (the hub keeps retrying) or `failed`.
    pub status: crate::api::WriteStatus,
    pub outbox_id: i64,
    pub document: Option<WrittenDocument>,
    pub error: Option<String>,
}
