//! The knowledge operations (ADR 0040): search with filters, one document,
//! listings, the sources and refresh, over [`crate::knowledge::Knowledge`].
//! Every one needs the `search` scope and reads only the accounts the
//! caller may read ([`super::knowledge_scope`]); documents of archived
//! projects are left out of searches and listings unless asked for.
//!
//! The write operations (part 3 of ADR 0040) go next to these, in their
//! own section at the end of this module or a sibling module.

use std::sync::Arc;
use std::time::Duration;

use atrium_core::api::{SearchHit, SearchResponse};
use atrium_core::knowledge::{
    KnowledgeDatabase, KnowledgeDocRef, KnowledgeDocument, KnowledgeDocumentList,
    KnowledgeDocumentSummary, KnowledgeFilter, KnowledgeGetQuery, KnowledgeKind,
    KnowledgeListQuery, KnowledgeOrigin, KnowledgeRefreshReport, KnowledgeSearchQuery,
    KnowledgeSource, KnowledgeSourceList, RefreshKnowledgeRequest,
};
use atrium_notion::knowledge::notion_id;

use super::{DEFAULT_HITS, Error, MAX_HITS, MAX_QUERY, Result, bad, knowledge_scope};
use crate::api::Api;
use crate::knowledge::crawl::Origin;
use crate::knowledge::read::{DocRef, DocumentSummary, DocumentView, SourceView};
use crate::knowledge::state::DocKind;
use crate::knowledge::{DocumentQuery, Knowledge, NoSuchSection, ReadScope, RefreshScope};
use crate::tokens::{Principal, Scope};

/// Documents [`list`] returns without a `limit`, and at most.
pub const DEFAULT_LIST: usize = 50;
pub const MAX_LIST: usize = crate::knowledge::read::MAX_LIST;
/// How long [`refresh`] waits for its crawl before answering `done: false`
/// (the crawl carries on). Below the CLI's default 60 s timeout.
pub const REFRESH_WAIT: Duration = Duration::from_secs(40);
/// Most values one repeatable filter takes.
const MAX_REPEAT: usize = 20;

fn knowledge(api: &Api) -> Result<&Arc<Knowledge>> {
    api.knowledge
        .as_ref()
        .ok_or_else(|| Error::Unavailable("the knowledge base is not available".into()))
}

// ---- Query strings: repeatable `source` and `where` ----

fn flag(key: &str, v: &str) -> Result<bool> {
    match v.trim() {
        "" | "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        other => bad(format!("{key}: {other:?} is not true or false")),
    }
}

fn number(key: &str, v: &str) -> Result<usize> {
    v.trim()
        .parse()
        .map_err(|_| Error::BadInput(format!("{key}: {v:?} is not a number")))
}

/// One filter parameter into `f`; false if `key` is not a filter.
fn filter_param(f: &mut KnowledgeFilter, key: &str, v: String) -> Result<bool> {
    let some = |v: String| Some(v).filter(|v| !v.trim().is_empty());
    match key {
        "project" => f.project = some(v),
        "source" => f.source.push(v),
        "under" => f.under = some(v),
        "where" => f.where_.push(v),
        "parent" => f.parent = some(v),
        "top_level" => f.top_level = flag(key, &v)?,
        "kind" => {
            f.kind = match v.trim() {
                "" => None,
                "page" => Some(KnowledgeKind::Page),
                "row" => Some(KnowledgeKind::Row),
                other => return bad(format!("kind: {other:?} is not page or row")),
            }
        }
        "database" => f.database = some(v),
        "include_archived" => f.include_archived = flag(key, &v)?,
        _ => return Ok(false),
    }
    Ok(true)
}

fn pairs(raw: Option<&str>) -> impl Iterator<Item = (String, String)> + '_ {
    form_urlencoded::parse(raw.unwrap_or_default().as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
}

/// `knowledge.search`'s query string. `source` and `where` repeat
/// (`where=Status%3DAccepted&where=Tags%3Dhosting`); unknown keys are
/// ignored, as for every other query.
pub fn parse_search_query(raw: Option<&str>) -> Result<KnowledgeSearchQuery> {
    let mut q = KnowledgeSearchQuery::default();
    let mut has_q = false;
    for (k, v) in pairs(raw) {
        match k.as_str() {
            "q" => {
                q.q = v;
                has_q = true;
            }
            "limit" => q.limit = Some(number(&k, &v)?),
            _ => {
                filter_param(&mut q.filter, &k, v)?;
            }
        }
    }
    if !has_q {
        return bad("missing the query `q`");
    }
    Ok(q)
}

/// `knowledge.list`'s query string, like [`parse_search_query`].
pub fn parse_list_query(raw: Option<&str>) -> Result<KnowledgeListQuery> {
    let mut q = KnowledgeListQuery::default();
    for (k, v) in pairs(raw) {
        match k.as_str() {
            "offset" => q.offset = Some(number(&k, &v)?),
            "limit" => q.limit = Some(number(&k, &v)?),
            _ => {
                filter_param(&mut q.filter, &k, v)?;
            }
        }
    }
    Ok(q)
}

// ---- Conversions to the API types ----

fn kind(k: Option<&str>) -> Option<KnowledgeKind> {
    match k? {
        "page" => Some(KnowledgeKind::Page),
        "row" => Some(KnowledgeKind::Row),
        _ => None,
    }
}

fn summary(d: DocumentSummary) -> KnowledgeDocumentSummary {
    KnowledgeDocumentSummary {
        kind: kind(d.kind.as_deref()),
        id: d.id,
        title: d.title,
        url: d.url,
        project: d.project,
        account: d.account,
        page_id: d.page_id,
        source_id: d.source_id,
        source_name: d.source_name,
        path: d.path,
        parent_id: d.parent_id,
        database: d.database.map(|db| KnowledgeDatabase {
            id: db.id,
            name: db.name,
        }),
        properties: d.properties,
        updated_at: d.updated_at,
    }
}

fn doc_ref(d: DocRef) -> KnowledgeDocRef {
    KnowledgeDocRef {
        kind: kind(d.kind.as_deref()),
        id: d.id,
        title: d.title,
        url: d.url,
    }
}

fn document(d: DocumentView) -> KnowledgeDocument {
    KnowledgeDocument {
        summary: summary(d.summary),
        markdown: d.markdown,
        section: d.section,
        headings: d.headings,
        parent: d.parent.map(doc_ref),
        children: d.children.into_iter().map(doc_ref).collect(),
    }
}

fn source(s: SourceView) -> KnowledgeSource {
    KnowledgeSource {
        id: s.id,
        name: s.name,
        account: s.account,
        origin: match s.origin {
            Origin::Project => KnowledgeOrigin::Project,
            Origin::Config => KnowledgeOrigin::Config,
            Origin::Database => KnowledgeOrigin::Database,
        },
        link: s.link,
        root_id: s.root_id,
        root_kind: s.root_kind,
        purpose: s.purpose,
        project: s.project,
        enabled: s.enabled,
        state: s.state,
        message: s.message,
        limit: s.limit,
        documents: s.documents,
        last_crawl: s.last_crawl,
        row_url: s.row_url,
    }
}

// ---- Resolving filters ----

/// Whether `r` names a document (an id, a Notion URL or a page id) rather
/// than a path of titles.
fn is_reference(r: &str) -> bool {
    let r = r.trim();
    r.starts_with("notion:") || notion_id(r).is_some()
}

/// The scope without the archive: for resolving names the caller gave.
fn unarchived(scope: &ReadScope) -> ReadScope {
    ReadScope {
        accounts: scope.accounts.clone(),
        exclude_projects: Vec::new(),
    }
}

/// The source ids `names` (ids or names, any case) stand for.
async fn source_ids(kb: &Knowledge, scope: &ReadScope, names: &[String]) -> Result<Vec<String>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    if names.len() > MAX_REPEAT {
        return bad(format!("at most {MAX_REPEAT} sources"));
    }
    let known = kb.list_sources(&unarchived(scope)).await?;
    let mut ids = Vec::new();
    for n in names {
        let n = n.trim();
        let found = known
            .iter()
            .find(|s| s.id == n)
            .or_else(|| known.iter().find(|s| s.name.eq_ignore_ascii_case(n)));
        match found {
            Some(s) => ids.push(s.id.clone()),
            None => {
                return bad(format!(
                    "no knowledge source {n:?}; knowledge.sources (`atrium kb sources`) lists them"
                ));
            }
        }
    }
    Ok(ids)
}

/// The document `reference` names, within `scope`; 404 when there is none.
async fn find(kb: &Knowledge, scope: &ReadScope, reference: &str) -> Result<DocumentView> {
    kb.get_document(reference, None, scope)
        .await?
        .ok_or_else(|| not_found(reference))
}

fn not_found(reference: &str) -> Error {
    Error::NotFound(format!(
        "no knowledge document {:?} this token may read",
        reference.trim()
    ))
}

/// The caller's scope and the Rust filter for `f`.
async fn resolve(
    api: &Api,
    kb: &Knowledge,
    p: &Principal,
    f: KnowledgeFilter,
) -> Result<(ReadScope, DocumentQuery)> {
    let project = f.project.filter(|p| !p.trim().is_empty());
    let scope = knowledge_scope(api, p, f.include_archived || project.is_some()).await?;
    if f.where_.len() > MAX_REPEAT {
        return bad(format!("at most {MAX_REPEAT} `where` filters"));
    }
    let mut properties = Vec::new();
    for w in &f.where_ {
        match w.split_once('=') {
            Some((k, v)) if !k.trim().is_empty() => {
                properties.push((k.trim().to_owned(), v.trim().to_owned()));
            }
            _ => return bad(format!("where: {w:?} is not Name=Value")),
        }
    }
    let mut sources = source_ids(kb, &scope, &f.source).await?;
    let parent = match f.parent.as_deref().map(str::trim) {
        Some(r) if !r.is_empty() => Some(find(kb, &unarchived(&scope), r).await?.summary.id),
        _ => None,
    };
    let path_prefix = match f.under.as_deref().map(str::trim) {
        Some(u) if is_reference(u) => {
            let d = find(kb, &unarchived(&scope), u).await?.summary;
            if let Some(s) = d.source_id {
                if !sources.is_empty() && !sources.contains(&s) {
                    return bad(format!(
                        "{:?} is in source {s:?}, not in the sources given",
                        d.title
                    ));
                }
                sources = vec![s];
            }
            Some(d.path.join(" > "))
        }
        Some(u) if !u.is_empty() => Some(u.to_owned()),
        _ => None,
    };
    Ok((
        scope,
        DocumentQuery {
            project,
            sources,
            path_prefix,
            properties,
            parent,
            top_level: f.top_level,
            kind: f.kind.map(|k| match k {
                KnowledgeKind::Page => DocKind::Page,
                KnowledgeKind::Row => DocKind::Row,
            }),
            database: f.database.filter(|d| !d.trim().is_empty()),
        },
    ))
}

// ---- Operations ----

/// `knowledge.search`: the best section of each matching document, with
/// the document's id, path, source and properties. Without filters it
/// answers as before ADR 0040 (plus the new fields).
pub async fn search(api: &Api, p: &Principal, q: KnowledgeSearchQuery) -> Result<SearchResponse> {
    p.require(&Scope::Search)?;
    let query = q.q.trim();
    if query.is_empty() {
        return bad("the query is empty");
    }
    if query.chars().count() > MAX_QUERY {
        return bad(format!("the query is over {MAX_QUERY} characters"));
    }
    let kb = knowledge(api)?;
    let (scope, filter) = resolve(api, kb, p, q.filter).await?;
    let limit = q.limit.unwrap_or(DEFAULT_HITS).clamp(1, MAX_HITS);
    let hits = kb.search_documents(query, limit, &scope, &filter).await?;
    Ok(SearchResponse {
        hits: hits
            .into_iter()
            .map(|h| SearchHit {
                kind: kind(h.kind.as_deref()),
                title: h.title,
                url: h.url,
                project: h.project,
                account: h.account,
                heading: h.heading,
                snippet: h.snippet,
                text: h.text,
                document_id: Some(h.document_id),
                path: h.path,
                source_id: h.source_id,
                source_name: h.source_name,
                properties: h.properties,
            })
            .collect(),
    })
}

/// `knowledge.list`: documents in path order, paged.
pub async fn list(
    api: &Api,
    p: &Principal,
    q: KnowledgeListQuery,
) -> Result<KnowledgeDocumentList> {
    p.require(&Scope::Search)?;
    let kb = knowledge(api)?;
    let (scope, filter) = resolve(api, kb, p, q.filter).await?;
    let limit = q.limit.unwrap_or(DEFAULT_LIST).clamp(1, MAX_LIST);
    let l = kb
        .list_documents(&scope, &filter, q.offset.unwrap_or(0), limit)
        .await?;
    Ok(KnowledgeDocumentList {
        truncated: l.next_offset.is_some(),
        documents: l.documents.into_iter().map(summary).collect(),
        total: l.total,
        next_offset: l.next_offset,
    })
}

/// `knowledge.get`: one document by id, Notion URL or page id, whole or
/// one section. Naming a document reads it even if its project is
/// archived.
pub async fn get(
    api: &Api,
    p: &Principal,
    reference: &str,
    q: KnowledgeGetQuery,
) -> Result<KnowledgeDocument> {
    let kb = knowledge(api)?;
    let scope = knowledge_scope(api, p, true).await?;
    if reference.trim().is_empty() {
        return bad("give a document id, Notion URL or page id");
    }
    match kb
        .get_document(reference, q.section.as_deref(), &scope)
        .await
    {
        Ok(Some(d)) => Ok(document(d)),
        Ok(None) => Err(not_found(reference)),
        Err(e) => match e.downcast_ref::<NoSuchSection>() {
            Some(s) => Err(Error::BadInput(s.to_string())),
            None => Err(e.into()),
        },
    }
}

/// `knowledge.sources`: the sources of the accounts the caller may read,
/// archived projects' included (their `project` says which).
pub async fn sources(api: &Api, p: &Principal) -> Result<KnowledgeSourceList> {
    let kb = knowledge(api)?;
    let scope = knowledge_scope(api, p, true).await?;
    Ok(KnowledgeSourceList {
        sources: kb
            .list_sources(&scope)
            .await?
            .into_iter()
            .map(source)
            .collect(),
        truncated: false,
    })
}

/// `knowledge.refresh`: crawl one document, one source, or everything the
/// caller may read, now. A caller who may read every account crawls in
/// full (removals included); others crawl their accounts' sources. Waits
/// up to [`REFRESH_WAIT`]; a longer crawl carries on in the background.
pub async fn refresh(
    api: &Api,
    p: &Principal,
    r: RefreshKnowledgeRequest,
) -> Result<KnowledgeRefreshReport> {
    let kb = knowledge(api)?.clone();
    let scope = knowledge_scope(api, p, true).await?;
    let source = r.source.filter(|s| !s.trim().is_empty());
    let doc = r.document.filter(|d| !d.trim().is_empty());
    if !kb.is_attached() {
        return Err(Error::Unavailable(
            "the knowledge base is not connected to Notion".into(),
        ));
    }
    let (what, label, document_id) = match (source, doc) {
        (Some(_), Some(_)) => return bad("give `source` or `document`, not both"),
        (None, Some(d)) => {
            let id = find(&kb, &scope, &d).await?.summary.id;
            (RefreshScope::Document(id.clone()), "document", Some(id))
        }
        (Some(s), None) => {
            let id = source_ids(&kb, &scope, &[s]).await?.remove(0);
            (RefreshScope::Source(id), "source", None)
        }
        (None, None) => {
            let all = api.hub.accounts().len();
            if scope.accounts.as_ref().is_some_and(|a| a.len() >= all) {
                (RefreshScope::All, "all", None)
            } else {
                let ids = kb
                    .list_sources(&scope)
                    .await?
                    .into_iter()
                    .map(|s| s.id)
                    .collect();
                (RefreshScope::Sources(ids), "sources", None)
            }
        }
    };
    let mut report = KnowledgeRefreshReport {
        scope: label.into(),
        document_id,
        ..KnowledgeRefreshReport::default()
    };
    if matches!(&what, RefreshScope::Sources(ids) if ids.is_empty()) {
        report.done = true;
        return Ok(report);
    }
    let task = tokio::spawn(async move { kb.refresh(what).await });
    match tokio::time::timeout(REFRESH_WAIT, task).await {
        Err(_) => Ok(report),
        Ok(Err(join)) => Err(Error::Internal(anyhow::anyhow!("refresh failed: {join}"))),
        Ok(Ok(Err(e))) => Err(e.into()),
        Ok(Ok(Ok(c))) => Ok(KnowledgeRefreshReport {
            done: true,
            sources: c.sources,
            documents: c.documents,
            rendered: c.rendered,
            unchanged: c.unchanged,
            deleted: c.deleted,
            failed: c.failed,
            ..report
        }),
    }
}
