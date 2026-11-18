//! The knowledge base's MCP tools (ADR 0040), over
//! [`crate::service::knowledge`]. Each is listed in [`TOOL_OPS`] with its
//! catalog operation, like the parent module's tools.
//!
//! The write tools (part 3) come in three tiers, named in their
//! descriptions and annotations: their descriptions carry the rule the hub
//! cannot enforce, to ask the user before the risky and destructive ones.

use atrium_core::knowledge::{
    AppendKnowledgeRequest, CreateKnowledgeRequest, DeleteKnowledgeQuery, KnowledgeFilter,
    KnowledgeGetQuery, KnowledgeKind, KnowledgeListQuery, KnowledgeSearchQuery,
    MoveKnowledgeRequest, RefreshKnowledgeRequest, UpdateKnowledgeRequest,
};
use rmcp::model::{CallToolRequestParams, CallToolResult, Tool, ToolAnnotations};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value};

use super::{args, json_result, read_only, tool};
use crate::api::Api;
use crate::service::knowledge::{self as service, write};
use crate::tokens::Principal;

/// The catalog operation behind each knowledge tool.
pub const TOOL_OPS: &[(&str, &str)] = &[
    ("search_context", "knowledge.search"),
    ("get_document", "knowledge.get"),
    ("list_documents", "knowledge.list"),
    ("list_knowledge_sources", "knowledge.sources"),
    ("refresh_knowledge", "knowledge.refresh"),
    // Writes, in three tiers (part 3).
    ("get_knowledge_body", "knowledge.body"),
    ("create_knowledge_page", "knowledge.create"),
    ("append_to_knowledge_page", "knowledge.append"),
    ("update_knowledge_page", "knowledge.update"),
    ("move_knowledge_page", "knowledge.move"),
    ("delete_knowledge_page", "knowledge.delete"),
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

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BodyArgs {
    /// The document: its id (`notion:<account>:<page id>`), Notion URL or
    /// page id.
    document: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreatePageArgs {
    /// Where it goes: a source id from the knowledge sources (a page source
    /// gets a child page, a database source a row), a document (id, URL or
    /// page id: a child page of it), or a database inside a source (a row).
    under: String,
    /// The page's title.
    title: String,
    /// The body, in Notion-flavored Markdown (headings, lists, to-dos,
    /// tables, `<callout>`, `<toggle>`), as task bodies take it.
    body: Option<String>,
    /// For a row: properties by name, filled the way the database's other
    /// rows fill them. Select/status values must be existing options;
    /// people are person ids, relations page ids.
    #[serde(default)]
    properties: Map<String, Value>,
    /// Reuse the same key when retrying: nothing is created twice.
    idempotency_key: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AppendPageArgs {
    /// The document: its id, Notion URL or page id.
    document: String,
    /// Markdown to add at the end of its body.
    markdown: String,
    idempotency_key: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdatePageArgs {
    /// The document: its id, Notion URL or page id.
    document: String,
    /// Part of its current title (case-insensitive): nothing changes
    /// unless the title contains it.
    expect_title: String,
    /// A new title.
    title: Option<String>,
    /// For a row: properties by name to set (`null` clears one).
    #[serde(default)]
    properties: Map<String, Value>,
    /// Replaces the WHOLE body with this Markdown. Read it first with
    /// get_knowledge_body and pass its `version` as body_version.
    body: Option<String>,
    /// The `version` from get_knowledge_body.
    body_version: Option<String>,
    idempotency_key: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MovePageArgs {
    /// The document to move: its id, Notion URL or page id.
    document: String,
    /// The new parent: a page source's id or a document in the same account.
    under: String,
    /// Part of the document's current title (case-insensitive).
    expect_title: String,
    idempotency_key: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DeletePageArgs {
    /// The document: its id, Notion URL or page id.
    document: String,
    /// Part of its current title (case-insensitive).
    expect_title: String,
    /// Trash its sub-pages too. Only when the user agreed to lose them.
    #[serde(default)]
    with_children: bool,
    idempotency_key: Option<String>,
}

fn writes() -> ToolAnnotations {
    ToolAnnotations::new()
        .read_only(false)
        .destructive(false)
        .open_world(true)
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
             its title to its `url`. For reading: before editing a body, read it with \
             get_knowledge_body, which gives the version update_knowledge_page needs.",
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
        tool::<BodyArgs>(
            "get_knowledge_body",
            "A knowledge document's page body as Markdown, read from Notion now, for editing: \
             `editable` (whether update_knowledge_page can replace it), `reason` when not, and \
             the `version` to pass back as body_version. For reading, the knowledge search and \
             get tools are enough.",
        )
        .with_annotations(read_only()),
        tool::<CreatePageArgs>(
            "create_knowledge_page",
            "SAFE. Add a new page to the user's knowledge base in Notion: under a source, under \
             a document, or as a row of a database in it. Write when the user asks, or to record \
             what the work produced and the user wanted kept (a decision, a plan). Read the \
             source's Purpose first and put it where it belongs; for a database, fill the \
             properties the way its other rows do. Something the user did not ask for is only \
             ever a NEW page: tell them you added it and where, with its link. Returns `sent` \
             (with the document, already searchable), `queued` or `failed`. Reuse \
             idempotency_key when retrying.",
        )
        .with_annotations(writes()),
        tool::<AppendPageArgs>(
            "append_to_knowledge_page",
            "SAFE. Add Markdown at the end of a knowledge document's body; nothing already there \
             changes. Only for documents the user asked you to add to. Returns `sent`, `queued` \
             or `failed` (a `failed` append may still have landed: read the body before trying \
             again).",
        )
        .with_annotations(writes()),
        tool::<UpdatePageArgs>(
            "update_knowledge_page",
            "RISKY: ask first. Replace a knowledge document's whole body, change its title or a \
             row's properties. Before calling, tell the user exactly what will change and wait \
             for their yes in this conversation. Never use it on a page the user did not ask you \
             to change. Needs expect_title; a body replacement needs body_version from \
             get_knowledge_body and is refused if the page changed since. If the hub refuses (a \
             wrong title, a changed version, a read-only account), read again and report; do not \
             work around it.",
        )
        .with_annotations(writes().destructive(true).idempotent(true)),
        tool::<MovePageArgs>(
            "move_knowledge_page",
            "RISKY: ask first. Move a knowledge page under another page of the knowledge base \
             (same account). Tell the user where it will go and wait for their yes in this \
             conversation. Needs expect_title. Rows stay in their database.",
        )
        .with_annotations(writes().idempotent(true)),
        tool::<DeletePageArgs>(
            "delete_knowledge_page",
            "DESTRUCTIVE: always ask. Move ONE knowledge document to Notion's trash (it can be \
             restored there). Every time, ask the user by the document's title and wait for \
             their yes in this conversation; an earlier or general go-ahead does not count, and \
             never delete several at once. Needs expect_title. Refused for a source's root, and \
             for a document with sub-pages unless with_children (ask about those too).",
        )
        .with_annotations(writes().destructive(true).idempotent(true)),
    ]
}

/// Runs knowledge tool `req`; `None` if it is not one.
pub async fn call(
    api: &Api,
    p: &Principal,
    req: &CallToolRequestParams,
) -> Option<Result<CallToolResult, String>> {
    // Writes: each arm answers the whole result.
    let written = match req.name.as_ref() {
        "get_knowledge_body" => Some(match args::<BodyArgs>(req) {
            Ok(a) => Ok(json_result(write::body(api, p, &a.document).await)),
            Err(e) => Err(e),
        }),
        "create_knowledge_page" => Some(match args::<CreatePageArgs>(req) {
            Ok(a) => {
                let r = CreateKnowledgeRequest {
                    under: a.under,
                    title: a.title,
                    body: a.body,
                    properties: a.properties,
                    idempotency_key: a.idempotency_key,
                };
                Ok(json_result(write::create(api, p, r).await))
            }
            Err(e) => Err(e),
        }),
        "append_to_knowledge_page" => Some(match args::<AppendPageArgs>(req) {
            Ok(a) => {
                let r = AppendKnowledgeRequest {
                    markdown: a.markdown,
                    idempotency_key: a.idempotency_key,
                };
                Ok(json_result(write::append(api, p, &a.document, r).await))
            }
            Err(e) => Err(e),
        }),
        "update_knowledge_page" => Some(match args::<UpdatePageArgs>(req) {
            Ok(a) => {
                let r = UpdateKnowledgeRequest {
                    expect_title: a.expect_title,
                    title: a.title,
                    properties: a.properties,
                    body: a.body,
                    body_version: a.body_version,
                    idempotency_key: a.idempotency_key,
                };
                Ok(json_result(write::update(api, p, &a.document, r).await))
            }
            Err(e) => Err(e),
        }),
        "move_knowledge_page" => Some(match args::<MovePageArgs>(req) {
            Ok(a) => {
                let r = MoveKnowledgeRequest {
                    under: a.under,
                    expect_title: a.expect_title,
                    idempotency_key: a.idempotency_key,
                };
                Ok(json_result(
                    write::move_document(api, p, &a.document, r).await,
                ))
            }
            Err(e) => Err(e),
        }),
        "delete_knowledge_page" => Some(match args::<DeletePageArgs>(req) {
            Ok(a) => {
                let q = DeleteKnowledgeQuery {
                    expect_title: a.expect_title,
                    with_children: a.with_children,
                    idempotency_key: a.idempotency_key,
                };
                Ok(json_result(write::delete(api, p, &a.document, q).await))
            }
            Err(e) => Err(e),
        }),
        _ => None,
    };
    if written.is_some() {
        return written;
    }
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
