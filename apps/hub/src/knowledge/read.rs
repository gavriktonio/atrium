//! The knowledge base's read API (ADR 0040), for operations to expose:
//! search with filters, one document, listings and the sources. Every call
//! takes the caller's [`ReadScope`]: the accounts they may read and the
//! (archived) projects left out, as `service::search` applies them.

use std::collections::BTreeMap;

use atrium_kb::{DocFilter, StoredDocument};
use atrium_notion::knowledge::notion_id;
use chrono::{DateTime, Utc};
use serde::Serialize;

use super::Knowledge;
use super::crawl::{Origin, SourceSpec};
use super::state::{self, DbRef, DocKind};
use crate::db;

/// Most hits one search returns.
pub const MAX_HITS: usize = 50;
/// Most documents one listing returns.
pub const MAX_LIST: usize = 200;

/// Who is reading. `accounts: None` reads every account (the hub's own
/// CLI); `Some(vec![])` reads nothing.
#[derive(Debug, Clone, Default)]
pub struct ReadScope {
    pub accounts: Option<Vec<String>>,
    /// Documents and sources of these projects are left out.
    pub exclude_projects: Vec<String>,
}

impl ReadScope {
    fn allows(&self, account: Option<&str>, project: Option<&str>) -> bool {
        let account_ok = match &self.accounts {
            None => true,
            Some(list) => account.is_some_and(|a| list.iter().any(|x| x == a)),
        };
        account_ok && project.is_none_or(|p| !self.exclude_projects.iter().any(|x| x == p))
    }

    fn filter(&self) -> DocFilter {
        DocFilter {
            accounts: self.accounts.clone(),
            exclude_projects: self.exclude_projects.clone(),
            ..DocFilter::default()
        }
    }
}

/// Narrows a search or listing. Empty fields do not filter.
#[derive(Debug, Clone, Default)]
pub struct DocumentQuery {
    pub project: Option<String>,
    /// Knowledge source ids ([`SourceView::id`]).
    pub sources: Vec<String>,
    /// `Wiki > Infra` (or `Wiki / Infra`): documents at or below that path,
    /// whole titles, any case.
    pub path_prefix: Option<String>,
    /// Property equality, any case (`Status = Accepted`); all must hold.
    pub properties: Vec<(String, String)>,
    /// Only the children of this document.
    pub parent: Option<String>,
    /// Only documents at the top of their source (no parent document).
    pub top_level: bool,
    pub kind: Option<DocKind>,
    /// Only rows of this database (its id).
    pub database: Option<String>,
}

impl DocumentQuery {
    fn apply(&self, f: &mut DocFilter) {
        f.project = self.project.clone().filter(|p| !p.trim().is_empty());
        f.source_ids = self.sources.clone();
        f.path_prefix = self
            .path_prefix
            .as_deref()
            .map(atrium_kb::meta::parse_path)
            .unwrap_or_default();
        f.properties = self.properties.clone();
        f.parent = match (&self.parent, self.top_level) {
            (Some(p), _) => Some(Some(p.clone())),
            (None, true) => Some(None),
            (None, false) => None,
        };
        f.kind = self.kind.map(|k| k.as_str().to_owned());
        f.database_id = self
            .database
            .as_deref()
            .map(|d| notion_id(d).unwrap_or_else(|| d.to_owned()));
    }
}

/// A search hit: the best chunk of one document.
#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub document_id: String,
    pub title: String,
    pub url: Option<String>,
    pub project: Option<String>,
    /// `kb_documents.source`, e.g. [`super::NOTION_SOURCE`].
    pub source: String,
    pub account: Option<String>,
    /// Heading path of the best-matching chunk, e.g. `Plan > Risks`.
    pub heading: String,
    /// A short excerpt around the match.
    pub snippet: String,
    /// The whole best-matching chunk.
    pub text: String,
    /// Fused rank score; higher is better, only comparable within a search.
    pub score: f32,
    pub source_id: Option<String>,
    pub source_name: Option<String>,
    /// Breadcrumb: titles from the source's root down to the document.
    pub path: Vec<String>,
    pub kind: Option<String>,
    pub properties: BTreeMap<String, Vec<String>>,
}

/// A related document (parent or child), briefly.
#[derive(Debug, Clone, Serialize)]
pub struct DocRef {
    pub id: String,
    pub title: String,
    pub url: Option<String>,
    pub kind: Option<String>,
}

/// One document in a listing.
#[derive(Debug, Clone, Serialize)]
pub struct DocumentSummary {
    pub id: String,
    pub title: String,
    pub url: Option<String>,
    pub project: Option<String>,
    pub account: Option<String>,
    pub page_id: Option<String>,
    pub source_id: Option<String>,
    pub source_name: Option<String>,
    pub kind: Option<String>,
    pub path: Vec<String>,
    pub parent_id: Option<String>,
    pub database: Option<DbRef>,
    pub properties: BTreeMap<String, Vec<String>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl From<StoredDocument> for DocumentSummary {
    fn from(d: StoredDocument) -> Self {
        let m = d.meta;
        Self {
            database: m.database_id.map(|id| DbRef {
                id,
                name: m.database_name.unwrap_or_default(),
            }),
            id: d.id,
            title: d.title,
            url: d.url,
            project: d.project,
            account: m.account,
            page_id: m.page_id,
            source_id: m.source_id,
            source_name: m.source_name,
            kind: m.kind,
            path: m.path,
            parent_id: m.parent_id,
            properties: m.properties,
            updated_at: d.updated_at,
        }
    }
}

/// One document, whole.
#[derive(Debug, Clone, Serialize)]
pub struct DocumentView {
    #[serde(flatten)]
    pub summary: DocumentSummary,
    /// The body as Markdown, or only the asked-for section.
    pub markdown: String,
    /// The heading asked for, when only its section is returned.
    pub section: Option<String>,
    /// The body's headings, e.g. to pick a section.
    pub headings: Vec<String>,
    pub parent: Option<DocRef>,
    /// Its child documents (sub-pages, and rows of databases on it), in
    /// path order; at most [`MAX_LIST`].
    pub children: Vec<DocRef>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocumentList {
    pub documents: Vec<DocumentSummary>,
    /// Documents matching in all.
    pub total: usize,
    /// The `offset` of the next page, if there is one.
    pub next_offset: Option<usize>,
}

/// One knowledge source and how its last crawl went.
#[derive(Debug, Clone, Serialize)]
pub struct SourceView {
    pub id: String,
    pub name: String,
    pub account: String,
    pub origin: Origin,
    /// The link as configured, or the root's URL.
    pub link: Option<String>,
    pub root_id: Option<String>,
    /// `page` or `database`, once read.
    pub root_kind: Option<String>,
    /// What lives there and what to write there.
    pub purpose: String,
    pub project: Option<String>,
    pub enabled: bool,
    /// `ok`, `disabled`, `problem`, `unreadable` (not shared with the
    /// integration) or `failed` (read error; the last version is kept).
    pub state: String,
    pub message: Option<String>,
    /// A crawl limit it hit, e.g. `stopped at 1000 pages`.
    pub limit: Option<String>,
    pub documents: usize,
    pub last_crawl: Option<DateTime<Utc>>,
    /// The row in its Knowledge sources database, if it has one.
    pub row_url: Option<String>,
}

/// What [`Knowledge::refresh`] refreshes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshScope {
    All,
    /// A source, by [`SourceView::id`].
    Source(String),
    /// A document, by id.
    Document(String),
}

/// Headings of a Markdown body, as `#`-less titles (not in code fences).
fn headings(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut fence = false;
    for line in body.lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            fence = !fence;
            continue;
        }
        let level = t.chars().take_while(|c| *c == '#').count();
        if !fence && (1..=6).contains(&level) && t[level..].starts_with(' ') {
            out.push(t[level..].trim().to_owned());
        }
    }
    out
}

impl Knowledge {
    /// Hybrid search over the documents `filter` admits within `scope`.
    pub async fn search_documents(
        &self,
        query: &str,
        limit: usize,
        scope: &ReadScope,
        filter: &DocumentQuery,
    ) -> anyhow::Result<Vec<Hit>> {
        let mut f = scope.filter();
        filter.apply(&mut f);
        let hits = self
            .kb
            .search_filtered(query, limit.clamp(1, MAX_HITS), &f)
            .await?;
        Ok(hits
            .into_iter()
            .map(|h| Hit {
                document_id: h.hit.document_id,
                title: h.hit.title,
                url: h.hit.url,
                project: h.hit.project,
                source: h.source,
                account: h.account,
                heading: h.heading,
                snippet: h.hit.snippet,
                text: h.text,
                score: h.hit.score,
                source_id: h.meta.source_id,
                source_name: h.meta.source_name,
                path: h.meta.path,
                kind: h.meta.kind,
                properties: h.meta.properties,
            })
            .collect())
    }

    /// The document `reference` names: a document id, a Notion URL or a
    /// page id; `None` when there is none the scope may read. With
    /// `section`, only that heading's section is returned (an error lists
    /// the headings when there is no such section).
    pub async fn get_document(
        &self,
        reference: &str,
        section: Option<&str>,
        scope: &ReadScope,
    ) -> anyhow::Result<Option<DocumentView>> {
        let reference = reference.trim();
        let mut candidates = vec![reference.to_owned()];
        if let Some(id) = notion_id(reference) {
            candidates.extend(self.ingest_kb.documents_for_page(&id).await?);
        }
        let mut doc = None;
        for c in candidates {
            if let Some(d) = self.ingest_kb.get_document(&c).await?
                && scope.allows(d.meta.account.as_deref(), d.project.as_deref())
            {
                doc = Some(d);
                break;
            }
        }
        let Some(mut d) = doc else { return Ok(None) };
        let body = d.body.take().unwrap_or_default();
        let heads = headings(&body);
        let (markdown, section) = match section.map(str::trim).filter(|s| !s.is_empty()) {
            None => (body, None),
            Some(h) => match atrium_kb::meta::section(&body, h) {
                Some(s) => (s, Some(h.to_owned())),
                None => anyhow::bail!(
                    "no section {h:?} in {:?}; its headings are: {}",
                    d.title,
                    if heads.is_empty() {
                        "(none)".to_owned()
                    } else {
                        heads.join(", ")
                    }
                ),
            },
        };
        let parent = match &d.meta.parent_id {
            Some(p) => self
                .ingest_kb
                .get_document(p)
                .await?
                .filter(|p| scope.allows(p.meta.account.as_deref(), p.project.as_deref()))
                .map(|p| DocRef {
                    id: p.id,
                    title: p.title,
                    url: p.url,
                    kind: p.meta.kind,
                }),
            None => None,
        };
        let mut f = scope.filter();
        f.parent = Some(Some(d.id.clone()));
        let children = self
            .ingest_kb
            .list_documents(&f, 0, MAX_LIST)
            .await?
            .documents
            .into_iter()
            .map(|c| DocRef {
                id: c.id,
                title: c.title,
                url: c.url,
                kind: c.meta.kind,
            })
            .collect();
        Ok(Some(DocumentView {
            summary: d.into(),
            markdown,
            section,
            headings: heads,
            parent,
            children,
        }))
    }

    /// Documents `filter` admits within `scope`, ordered by source, then
    /// path (a parent before its children), `limit` from `offset`.
    pub async fn list_documents(
        &self,
        scope: &ReadScope,
        filter: &DocumentQuery,
        offset: usize,
        limit: usize,
    ) -> anyhow::Result<DocumentList> {
        let mut f = scope.filter();
        filter.apply(&mut f);
        let limit = limit.clamp(1, MAX_LIST);
        let l = self.ingest_kb.list_documents(&f, offset, limit).await?;
        let next = offset + l.documents.len();
        Ok(DocumentList {
            next_offset: (next < l.total).then_some(next),
            total: l.total,
            documents: l.documents.into_iter().map(Into::into).collect(),
        })
    }

    /// The knowledge sources within `scope`, with their purpose, state,
    /// document count and last crawl, ordered by name.
    pub async fn list_sources(&self, scope: &ReadScope) -> anyhow::Result<Vec<SourceView>> {
        let db = self.db.clone();
        let rows = db::blocking(move || state::load_sources(&db)).await?;
        let counts = self.ingest_kb.counts_by_source().await?;
        let mut out = Vec::new();
        for r in rows {
            let Ok(spec) = serde_json::from_str::<SourceSpec>(&r.spec) else {
                continue;
            };
            if !scope.allows(Some(&r.account), spec.project.as_deref()) {
                continue;
            }
            let name = match &spec.name {
                Some(n) => n.clone(),
                None => self
                    .root_title(&spec)
                    .await
                    .unwrap_or_else(|| spec.link.clone().unwrap_or_else(|| spec.id.clone())),
            };
            out.push(SourceView {
                documents: counts.get(&spec.id).copied().unwrap_or(0),
                id: spec.id,
                name,
                account: spec.account,
                origin: spec.origin,
                link: spec.link,
                root_id: spec.root,
                root_kind: r.root_kind,
                purpose: spec.purpose,
                project: spec.project,
                enabled: spec.enabled,
                state: r.state,
                message: r.message,
                limit: r.limit_hit,
                last_crawl: r.last_crawl,
                row_url: spec.row.and_then(|row| row.url),
            });
        }
        out.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then(a.id.cmp(&b.id))
        });
        Ok(out)
    }

    async fn root_title(&self, spec: &SourceSpec) -> Option<String> {
        let root = spec.root.as_deref()?;
        let doc = super::document_id(&spec.account, root);
        if let Ok(Some(d)) = self.ingest_kb.get_document(&doc).await {
            return Some(d.title);
        }
        let (db, account, root) = (self.db.clone(), spec.account.clone(), root.to_owned());
        db::blocking(move || state::load_nodes(&db))
            .await
            .ok()?
            .get(&(account, root))
            .map(|n| n.title.clone())
            .filter(|t| !t.is_empty())
    }

    /// Compatibility search for `knowledge.search`: as before ADR 0040.
    pub async fn search(
        &self,
        query: &str,
        limit: usize,
        filter: SearchFilter,
    ) -> anyhow::Result<Vec<Hit>> {
        let scope = ReadScope {
            accounts: filter.accounts,
            exclude_projects: filter.exclude_projects,
        };
        let mut f = scope.filter();
        f.project = filter.project;
        f.sources = filter.sources;
        let hits = self
            .kb
            .search_filtered(query, limit.clamp(1, MAX_HITS), &f)
            .await?;
        Ok(hits
            .into_iter()
            .map(|h| Hit {
                document_id: h.hit.document_id,
                title: h.hit.title,
                url: h.hit.url,
                project: h.hit.project,
                source: h.source,
                account: h.account,
                heading: h.heading,
                snippet: h.hit.snippet,
                text: h.text,
                score: h.hit.score,
                source_id: h.meta.source_id,
                source_name: h.meta.source_name,
                path: h.meta.path,
                kind: h.meta.kind,
                properties: h.meta.properties,
            })
            .collect())
    }
}

/// Narrows a [`Knowledge::search`]. Empty fields do not filter.
#[derive(Debug, Clone, Default)]
pub struct SearchFilter {
    pub project: Option<String>,
    /// Leave out documents of these projects (archived ones).
    pub exclude_projects: Vec<String>,
    /// Only documents from these accounts (a token's account scopes).
    /// `Some(vec![])` matches nothing; documents without an account match
    /// only when this is `None`.
    pub accounts: Option<Vec<String>>,
    /// Only these document sources, e.g. [`super::NOTION_SOURCE`].
    pub sources: Vec<String>,
}
