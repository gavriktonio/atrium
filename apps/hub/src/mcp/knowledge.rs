//! The knowledge base's MCP tools (ADR 0040), over
//! [`crate::service::knowledge`]. Each is listed in [`TOOL_OPS`] with its
//! catalog operation, like the parent module's tools.
//!
//! Part 3's write tools go here too: an entry in [`TOOL_OPS`], one in
//! [`tools`] and an arm in [`call`].

use atrium_core::knowledge::{
    KnowledgeFilter, KnowledgeGetQuery, KnowledgeKind, KnowledgeListQuery, KnowledgeSearchQuery,
    RefreshKnowledgeRequest,
};
use rmcp::model::{CallToolRequestParams, CallToolResult, Tool, ToolAnnotations};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{args, json_result, read_only, tool};
use crate::api::Api;
use crate::service::knowledge as service;
use crate::tokens::Principal;

/// The catalog operation behind each knowledge tool.
pub const TOOL_OPS: &[(&str, &str)] = &[
    ("search_context", "knowledge.search"),
    ("get_document", "knowledge.get"),
    ("list_documents", "knowledge.list"),
    ("list_knowledge_sources", "knowledge.sources"),
    ("refresh_knowledge", "knowledge.refresh"),
];

// The filters are spelled out in both argument structs: serde's `flatten`
// would let unknown arguments through.
macro_rules! filter {
    ($a:expr) => {
        KnowledgeFilter {
            project: $a.project,
            source: $a.sources,
            under: $a.under,
            where_: $a.properties,
            parent: $a.parent,
            top_level: $a.top_level,
            kind: $a.kind,
            database: $a.database,
            include_archived: $a.include_archived,
        }
    };
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    /// What to look for, in words.
    query: String,
    /// How many documents to return, best section of each (default 5, at
    /// most 20).
    limit: Option<usize>,
    /// Only this project (an id from list_projects).
    project: Option<String>,
    /// Only these knowledge sources (ids or names from
    /// list_knowledge_sources).
    #[serde(default)]
    sources: Vec<String>,
    /// Only documents at or below this: a document id, Notion URL or page
    /// id, or a path of titles such as `Wiki > Infra`.
    under: Option<String>,
    /// Property equality, each `Name=Value` (e.g. `Status=Accepted`); all
    /// must hold.
    #[serde(default)]
    properties: Vec<String>,
    /// Only the direct children of this document.
    parent: Option<String>,
    /// Only documents at the top of their source.
    #[serde(default)]
    top_level: bool,
    /// Only `page`s or only database `row`s.
    kind: Option<KnowledgeKind>,
    /// Only rows of this database (its id or URL).
    database: Option<String>,
    /// Include archived projects (default false: hidden; naming the
    /// project includes them too).
    #[serde(default)]
    include_archived: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GetDocumentArgs {
    /// A document id from search_context or list_documents, a Notion page
    /// URL or a page id.
    document: String,
    /// Only the section under this heading (one of the document's
    /// `headings`).
    section: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListDocumentsArgs {
    /// Where to start: a previous answer's `next_offset`.
    offset: Option<usize>,
    /// Default 50, at most 200.
    limit: Option<usize>,
    /// Only this project (an id from list_projects).
    project: Option<String>,
    /// Only these knowledge sources (ids or names from
    /// list_knowledge_sources).
    #[serde(default)]
    sources: Vec<String>,
    /// Only documents at or below this: a document id, Notion URL or page
    /// id, or a path of titles such as `Wiki > Infra`.
    under: Option<String>,
    /// Property equality, each `Name=Value` (e.g. `Status=Accepted`); all
    /// must hold.
    #[serde(default)]
    properties: Vec<String>,
    /// Only the direct children of this document.
    parent: Option<String>,
    /// Only documents at the top of their source.
    #[serde(default)]
    top_level: bool,
    /// Only `page`s or only database `row`s.
    kind: Option<KnowledgeKind>,
    /// Only rows of this database (its id or URL).
    database: Option<String>,
    /// Include archived projects (default false: hidden; naming the
    /// project includes them too).
    #[serde(default)]
    include_archived: bool,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RefreshArgs {
    /// A source id or name: read only that source again.
    source: Option<String>,
    /// A document id, Notion URL or page id: read only that page again.
    document: Option<String>,
}

pub fn tools() -> Vec<Tool> {
    vec![
        tool::<SearchArgs>(
            "search_context",
            "Search the user's knowledge base: the Notion pages and databases they chose as \
             knowledge sources (decisions, plans and ambitions, notes, project pages) for \
             background on a project or topic. Returns the best section of each matching \
             document with its `document_id`, title, URL, path, source and properties. A \
             snippet is not the whole story: get_document before you rely on it. Filters: \
             project, sources, under (a path or document), properties (`Status=Accepted`), \
             parent, kind, database.",
        )
        .with_annotations(read_only()),
        tool::<GetDocumentArgs>(
            "get_document",
            "One knowledge document, whole: its Markdown (or one section), properties, path, \
             source, parent, children and headings. Takes a document id from search_context \
             or list_documents, a Notion URL or a page id. When you cite it to the user, link \
             its title to its `url`.",
        )
        .with_annotations(read_only()),
        tool::<ListDocumentsArgs>(
            "list_documents",
            "Browse the knowledge base in path order, paged: everything under a source, path or \
             document, the children of one (`parent`), or the rows of a database with a \
             property value (`properties: [\"Status=Accepted\"]`). Returns ids for \
             get_document and `next_offset` for the next page.",
        )
        .with_annotations(read_only()),
        tool::<NoArgs>(
            "list_knowledge_sources",
            "The user's knowledge sources: each one's purpose (what lives there and what to \
             write there), state, document count and last crawl. Call it first to see what \
             lives where.",
        )
        .with_annotations(read_only()),
        tool::<RefreshArgs>(
            "refresh_knowledge",
            "Read a document or a source (or everything) from Notion again now, when the user \
             just changed it and search shows the old version. Changes only Atrium's index.",
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(false)
                .idempotent(true)
                .open_world(false),
        ),
    ]
}

/// Runs knowledge tool `req`; `None` if it is not one.
pub async fn call(
    api: &Api,
    p: &Principal,
    req: &CallToolRequestParams,
) -> Option<Result<CallToolResult, String>> {
    Some(Ok(match req.name.as_ref() {
        "search_context" => {
            let a: SearchArgs = match args(req) {
                Ok(a) => a,
                Err(e) => return Some(Err(e)),
            };
            let q = KnowledgeSearchQuery {
                filter: filter!(a),
                q: a.query,
                limit: a.limit,
            };
            json_result(service::search(api, p, q).await)
        }
        "get_document" => {
            let a: GetDocumentArgs = match args(req) {
                Ok(a) => a,
                Err(e) => return Some(Err(e)),
            };
            let q = KnowledgeGetQuery { section: a.section };
            json_result(service::get(api, p, &a.document, q).await)
        }
        "list_documents" => {
            let a: ListDocumentsArgs = match args(req) {
                Ok(a) => a,
                Err(e) => return Some(Err(e)),
            };
            let q = KnowledgeListQuery {
                filter: filter!(a),
                offset: a.offset,
                limit: a.limit,
            };
            json_result(service::list(api, p, q).await)
        }
        "list_knowledge_sources" => {
            if let Err(e) = args::<NoArgs>(req) {
                return Some(Err(e));
            }
            json_result(service::sources(api, p).await)
        }
        "refresh_knowledge" => {
            let a: RefreshArgs = match args(req) {
                Ok(a) => a,
                Err(e) => return Some(Err(e)),
            };
            let r = RefreshKnowledgeRequest {
                source: a.source,
                document: a.document,
            };
            json_result(service::refresh(api, p, r).await)
        }
        _ => return None,
    }))
}
