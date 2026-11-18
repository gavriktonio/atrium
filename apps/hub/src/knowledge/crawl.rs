//! The knowledge crawl (ADR 0040): from each source's root, every page and
//! sub-page becomes a document, databases inside contribute every row, and
//! rows' sub-pages are followed.
//!
//! - **Sources** ([`SourceSpec`]) are project pages (implicit), `kb.sources`
//!   entries of the config, and the rows of Knowledge sources databases.
//! - **Dedup.** A page reachable from two sources is indexed once, by the
//!   source whose root is nearest to it (the more specific one); on a tie
//!   explicit sources win over project pages, then the first listed.
//! - **Limits.** [`MAX_DEPTH`] levels below a root and [`MAX_PAGES`]
//!   documents per source; hitting one is logged and reported.
//! - **Unchanged pages** (same `last_edited_time` and renderer) are not
//!   rendered again: their body and children come from the last crawl.
//! - **Failures keep the last version.** A page, database or source that
//!   cannot be read keeps its documents, and everything below it.
//! - **Removal.** A full crawl deletes documents it no longer reaches, but
//!   only in accounts whose inventory is known (discovery succeeded, every
//!   Knowledge sources database was read) and never those of a source
//!   that failed.
//! - **Skipped databases:** task and calendar databases the registry
//!   knows, calendar control databases, and the sources databases.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use atrium_core::config::{KbSource, parse_notion_ref};
use atrium_core::context::{Document, KnowledgeBase};
use atrium_kb::DocMeta;
use atrium_notion::content::{ChildKind, ChildRef, RENDER_VERSION};
use atrium_notion::knowledge::notion_id;
use atrium_notion::schema::normalize_id;
use chrono::{DateTime, Duration as TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::source::{DatabaseNode, NodeParent, NotionPages, PageNode, is_missing, is_unshared};
use super::state::{self, DbRef, DocKind, Node, Nodes, Placement, SourceRow};
use super::{Knowledge, NOTION_SOURCE, PROJECT_PAGES, document_id};
use crate::db;
use crate::registry::Registry;

/// Levels below a source's root the crawl descends (a database counts as
/// a level, its rows as the next).
pub const MAX_DEPTH: usize = 8;
/// Documents per source.
pub const MAX_PAGES: usize = 1000;
/// Pages the incremental pass looks at per account and pass.
const MAX_RECENT: usize = 500;
/// The incremental pass re-reads a little before its cursor: Notion's
/// `last_edited_time` is rounded to the minute.
const CURSOR_SLACK: i64 = 2;
/// Hops from a block up to its page, for pages inside columns or toggles.
const MAX_BLOCK_HOPS: usize = 3;

/// Column names of a Knowledge sources database, matched without regard
/// to case; each is also found by type when no name matches.
pub const LINK: &[&str] = &["link", "source", "page", "url", "notion link", "database"];
pub const ENABLED: &[&str] = &["enabled", "active", "on", "index"];
pub const PURPOSE: &[&str] = &["purpose", "description", "about", "notes", "what"];
pub const PROJECT: &[&str] = &["project", "projects"];
pub const STATUS: &[&str] = &["atrium", "status", "atrium status", "sync"];

/// Where a source is defined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// A project page of the registry.
    Project,
    /// A `kb.sources` entry with `account` and `link`.
    Config,
    /// A row of a Knowledge sources database.
    Database,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::Project => "project",
            Origin::Config => "config",
            Origin::Database => "database",
        }
    }
}

/// A source's row in its Knowledge sources database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowRef {
    pub page_id: String,
    /// `notion:<account>/<data_source_id>`.
    pub database: String,
    /// The status property and its text now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// One knowledge source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSpec {
    /// `project:<project>`, `config:<account>:<root>` or
    /// `row:<account>:<row page>`.
    pub id: String,
    pub account: String,
    /// The name it was given (row title, config `name`, project name).
    pub name: Option<String>,
    pub link: Option<String>,
    /// The page, database or data source id the link names.
    pub root: Option<String>,
    pub purpose: String,
    pub project: Option<String>,
    pub enabled: bool,
    pub origin: Origin,
    pub row: Option<RowRef>,
    /// Why it cannot be crawled.
    pub problem: Option<String>,
    /// Something to fix that does not stop the crawl.
    pub warning: Option<String>,
}

impl SourceSpec {
    /// What the user configured, to tell when a row changed. The status
    /// text is left out: Atrium writes it.
    pub(super) fn digest(&self) -> String {
        let mut s = self.clone();
        if let Some(r) = &mut s.row {
            r.status = r.status.take().map(|(p, _)| (p, String::new()));
        }
        serde_json::to_string(&s).unwrap_or_default()
    }

    fn explicit(&self) -> bool {
        self.origin != Origin::Project
    }
}

/// What a crawl did.
#[derive(Debug, Clone, Default, Serialize)]
pub struct CrawlReport {
    pub sources: usize,
    /// Documents placed (reached) in this run.
    pub documents: usize,
    pub rendered: usize,
    pub unchanged: usize,
    pub deleted: usize,
    /// Pages, databases or sources that could not be read; their last
    /// version is kept.
    pub failed: usize,
    /// Pages cut short by the render limits.
    pub truncated: usize,
    /// Sources that hit [`MAX_DEPTH`] or [`MAX_PAGES`].
    pub limited: usize,
    /// Status texts queued for Knowledge sources rows.
    pub statuses: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Full,
    /// Only these sources (from `Run::only`).
    Subset,
    /// Known documents keep their placement; only new children are
    /// followed.
    Incremental,
}

/// How a source's crawl went.
#[derive(Debug, Clone, Default)]
pub(super) struct SourceRun {
    pub pages: usize,
    pub limit: Option<String>,
    /// (state, message): `unreadable` or `failed`.
    pub error: Option<(String, String)>,
    pub root_kind: Option<String>,
    pub crawled: bool,
}

/// A database and its rows, as read in this run.
type Fetched = (DatabaseNode, Vec<PageNode>);

struct Placed {
    account: String,
    node: PageNode,
    placement: Placement,
    body: String,
    children: Vec<ChildRef>,
}

enum Visit {
    Page {
        account: String,
        id: String,
        node: Option<PageNode>,
        at: Placement,
    },
    Database {
        account: String,
        id: String,
        at: Placement,
    },
}

/// One crawl (full, of some sources, or incremental).
pub(super) struct Run<'a> {
    k: &'a Knowledge,
    notion: &'a dyn NotionPages,
    registry: &'a Registry,
    mode: Mode,
    pub specs: Vec<SourceSpec>,
    only: HashSet<String>,
    force: HashSet<String>,
    skip: HashSet<String>,
    nodes: Nodes,
    placed: HashMap<String, Placed>,
    dbs: HashMap<(String, String), Option<Fetched>>,
    db_depth: HashMap<(String, String), usize>,
    db_nodes: Vec<((String, String), Node)>,
    keep: HashSet<String>,
    trashed: Vec<(String, String)>,
    pub runs: HashMap<String, SourceRun>,
    /// Accounts whose Knowledge sources databases could not all be read.
    sources_failed: HashSet<String>,
    pub report: CrawlReport,
    now: DateTime<Utc>,
}

/// The property named one of `names` (any case) and of one of `kinds`
/// (any kind when empty).
fn column_named<'n>(node: &'n PageNode, names: &[&str], kinds: &[&str]) -> Option<&'n str> {
    node.types
        .iter()
        .filter(|(_, k)| kinds.is_empty() || kinds.contains(&k.as_str()))
        .find(|(n, _)| names.contains(&n.trim().to_lowercase().as_str()))
        .map(|(n, _)| n.as_str())
}

/// [`column_named`], else the first property of one of `kinds` that is
/// not in `taken`.
fn column<'n>(
    node: &'n PageNode,
    names: &[&str],
    kinds: &[&str],
    taken: &[Option<&str>],
) -> Option<&'n str> {
    column_named(node, names, kinds).or_else(|| {
        node.types
            .iter()
            .filter(|(n, _)| !taken.contains(&Some(n.as_str())))
            .find(|(_, k)| !kinds.is_empty() && kinds.contains(&k.as_str()))
            .map(|(n, _)| n.as_str())
    })
}

fn joined(node: &PageNode, prop: Option<&str>) -> String {
    prop.and_then(|p| node.properties.get(p))
        .map(|v| v.join(", "))
        .unwrap_or_default()
        .trim()
        .to_owned()
}

/// Matches a project by id, name or alias, or by its page.
fn project_named(reg: &Registry, name: &str) -> Option<String> {
    let name = name.trim();
    reg.projects
        .iter()
        .find(|p| {
            p.id.eq_ignore_ascii_case(name)
                || p.name.eq_ignore_ascii_case(name)
                || p.aliases.iter().any(|a| a.eq_ignore_ascii_case(name))
                || p.page
                    .as_ref()
                    .is_some_and(|s| normalize_id(&s.external_id) == normalize_id(name))
        })
        .map(|p| p.id.clone())
}

/// Reads one row of a Knowledge sources database.
pub(super) fn source_from_row(
    account: &str,
    database: &str,
    row: &PageNode,
    reg: &Registry,
) -> SourceSpec {
    // The status column is Atrium's to write, so only its name finds it.
    let status_prop = column_named(row, STATUS, &["rich_text"]);
    let link_prop = column(row, LINK, &["url"], &[]).or_else(|| column_named(row, LINK, &[]));
    let link = Some(joined(row, link_prop)).filter(|l| !l.is_empty());
    let enabled = match column(row, ENABLED, &["checkbox"], &[]) {
        Some(p) => row
            .properties
            .get(p)
            .is_some_and(|v| v.first().is_some_and(|v| v == "Yes")),
        None => true,
    };
    let purpose = joined(
        row,
        column(row, PURPOSE, &["rich_text"], &[status_prop, link_prop]),
    );
    let mut warnings = Vec::new();
    let project = column_named(row, PROJECT, &[]).and_then(|p| {
        let values = row.properties.get(p)?;
        let first = values.first()?;
        let found = project_named(reg, first);
        if found.is_none() {
            warnings.push(format!("Project {first:?} is not a project Atrium knows."));
        }
        found
    });
    let root = link.as_deref().and_then(notion_id);
    let problem = match (&link, &root) {
        (None, _) => {
            Some("Set Link: the URL of a Notion page or database (••• → Copy link).".into())
        }
        (Some(_), None) => Some("Link is not a link to a Notion page or database.".into()),
        _ => None,
    };
    let status = status_prop.map(|p| (p.to_owned(), joined(row, Some(p))));
    SourceSpec {
        id: format!("row:{account}:{}", row.id),
        account: account.to_owned(),
        name: Some(row.title.clone()).filter(|t| !t.is_empty()),
        link,
        root,
        purpose,
        project,
        enabled,
        origin: Origin::Database,
        row: Some(RowRef {
            page_id: row.id.clone(),
            database: database.to_owned(),
            status,
            url: row.url.clone(),
        }),
        problem,
        warning: (!warnings.is_empty()).then(|| warnings.join(" ")),
    }
}

fn source_from_config(s: &KbSource, reg: &Registry) -> Option<SourceSpec> {
    let (account, link) = (s.account.as_ref()?, s.link.as_ref()?);
    let root = notion_id(link);
    let mut warning = None;
    let project = s.project.as_deref().and_then(|p| {
        let found = project_named(reg, p);
        if found.is_none() {
            warning = Some(format!("Project {p:?} is not a project Atrium knows."));
        }
        found
    });
    Some(SourceSpec {
        id: format!("config:{account}:{}", root.as_deref().unwrap_or(link)),
        account: account.clone(),
        name: s.name.clone(),
        link: Some(link.clone()),
        problem: root
            .is_none()
            .then(|| "link is not a link to a Notion page or database".to_owned()),
        root,
        purpose: s.purpose.clone().unwrap_or_default(),
        project,
        enabled: s.enabled.unwrap_or(true),
        origin: Origin::Config,
        row: None,
        warning,
    })
}

impl<'a> Run<'a> {
    pub(super) fn new(
        k: &'a Knowledge,
        notion: &'a dyn NotionPages,
        registry: &'a Registry,
        mode: Mode,
        nodes: Nodes,
    ) -> Self {
        let mut skip = HashSet::new();
        for p in &registry.projects {
            for c in p.task_containers.iter().chain(&p.calendar_containers) {
                skip.insert(normalize_id(&c.container_id));
            }
        }
        for t in registry.targets.iter().chain(&registry.read_only) {
            skip.insert(normalize_id(&t.container.container_id));
        }
        for r in &k.skip_refs {
            if let Some((_, id)) = parse_notion_ref(r) {
                skip.insert(normalize_id(id));
            }
        }
        Self {
            k,
            notion,
            registry,
            mode,
            specs: Vec::new(),
            only: HashSet::new(),
            force: HashSet::new(),
            skip,
            nodes,
            placed: HashMap::new(),
            dbs: HashMap::new(),
            db_depth: HashMap::new(),
            db_nodes: Vec::new(),
            keep: HashSet::new(),
            trashed: Vec::new(),
            runs: HashMap::new(),
            sources_failed: HashSet::new(),
            report: CrawlReport::default(),
            now: Utc::now(),
        }
    }

    pub(super) fn only(mut self, ids: impl IntoIterator<Item = String>) -> Self {
        self.only = ids.into_iter().collect();
        self
    }

    // ---- Sources ----

    /// Project pages, config sources and the rows of every Knowledge
    /// sources database. A database that cannot be read keeps the sources
    /// it had (from `stored`).
    pub(super) async fn gather(&mut self, stored: &[SourceRow]) {
        let mut specs: Vec<SourceSpec> = Vec::new();
        for s in &self.k.sources {
            if let Some(spec) = source_from_config(s, self.registry) {
                specs.push(spec);
            }
        }
        for s in &self.k.sources {
            let Some(r) = &s.database else { continue };
            let Some((account, ds)) = parse_notion_ref(r) else {
                continue;
            };
            let ds = normalize_id(ds);
            match self.notion.rows(account, &ds, None).await {
                Ok(rows) => {
                    for row in rows.iter().filter(|r| !r.trashed) {
                        specs.push(source_from_row(account, r, row, self.registry));
                    }
                }
                Err(e) => {
                    tracing::warn!(database = %r, error = %format!("{e:#}"), "kb: cannot read a Knowledge sources database; keeping its sources");
                    self.sources_failed.insert(account.to_owned());
                    self.report.failed += 1;
                    specs.extend(
                        stored
                            .iter()
                            .filter_map(|s| serde_json::from_str::<SourceSpec>(&s.spec).ok())
                            .filter(|s| s.row.as_ref().is_some_and(|row| &row.database == r)),
                    );
                }
            }
        }
        let mut seen_pages = HashSet::new();
        for p in &self.registry.projects {
            let Some(page) = &p.page else { continue };
            if page.container.connector != "notion" {
                continue;
            }
            let root = normalize_id(&page.external_id);
            if !seen_pages.insert((page.container.account.clone(), root.clone())) {
                continue;
            }
            specs.push(SourceSpec {
                id: format!("project:{}", p.id),
                account: page.container.account.clone(),
                name: Some(p.name.clone()),
                link: None,
                root: Some(root),
                purpose: String::new(),
                project: Some(p.id.clone()),
                enabled: true,
                origin: Origin::Project,
                row: None,
                problem: None,
                warning: None,
            });
        }
        let mut ids = HashSet::new();
        specs.retain(|s| ids.insert(s.id.clone()));
        // Explicit sources first: on a tie they win.
        specs.sort_by_key(|s| !s.explicit());
        self.specs = specs;
    }

    pub(super) fn set_specs(&mut self, specs: Vec<SourceSpec>) {
        self.specs = specs;
    }

    fn spec(&self, id: &str) -> Option<&SourceSpec> {
        self.specs.iter().find(|s| s.id == id)
    }

    // ---- Crawling ----

    /// Crawls every enabled source (or only `self.only`).
    pub(super) async fn crawl_sources(&mut self) {
        let specs: Vec<SourceSpec> = self
            .specs
            .iter()
            .filter(|s| self.only.is_empty() || self.only.contains(&s.id))
            .cloned()
            .collect();
        for spec in specs {
            self.report.sources += 1;
            let run = self.runs.entry(spec.id.clone()).or_default();
            if !spec.enabled || spec.problem.is_some() {
                continue;
            }
            let Some(root) = spec.root.clone() else {
                continue;
            };
            run.crawled = true;
            let mut queue = VecDeque::new();
            match self.root_visit(&spec, &root).await {
                Ok(v) => queue.push_back(v),
                Err(e) => {
                    let unshared = is_unshared(&e);
                    let msg = format!("{e:#}");
                    tracing::warn!(source = %spec.id, error = %msg, "kb: cannot read a knowledge source; keeping its documents");
                    self.report.failed += 1;
                    self.runs.entry(spec.id.clone()).or_default().error =
                        Some((if unshared { "unreadable" } else { "failed" }.into(), msg));
                    continue;
                }
            }
            self.drain(queue).await;
        }
    }

    /// The first visit of a source: its root as a page, else as a database.
    async fn root_visit(&mut self, spec: &SourceSpec, root: &str) -> anyhow::Result<Visit> {
        let at = Placement {
            source: spec.id.clone(),
            depth: 0,
            parent: None,
            path: Vec::new(),
            database: None,
            kind: DocKind::Page,
        };
        let account = spec.account.clone();
        let page_err = match self.notion.page(&account, root).await {
            Ok(node) => {
                self.runs.entry(spec.id.clone()).or_default().root_kind = Some("page".into());
                return Ok(Visit::Page {
                    account,
                    id: node.id.clone(),
                    node: Some(node),
                    at,
                });
            }
            Err(e) if spec.origin == Origin::Project || !is_missing(&e) => return Err(e),
            Err(e) => e,
        };
        match self.notion.database(&account, root).await {
            Ok(db) => {
                self.runs.entry(spec.id.clone()).or_default().root_kind = Some("database".into());
                let id = db.id.clone();
                self.fetch_rows(&account, db).await;
                Ok(Visit::Database { account, id, at })
            }
            Err(e) if is_missing(&e) => Err(page_err),
            Err(e) => Err(e),
        }
    }

    async fn drain(&mut self, mut queue: VecDeque<Visit>) {
        while let Some(v) = queue.pop_front() {
            match v {
                Visit::Page {
                    account,
                    id,
                    node,
                    at,
                } => self.visit_page(&account, &id, node, at, &mut queue).await,
                Visit::Database { account, id, at } => {
                    self.visit_database(&account, &id, at, &mut queue).await
                }
            }
        }
    }

    /// A stored placement nearer to its root than `depth`, when this run
    /// must respect what other sources placed.
    fn placed_elsewhere(&self, account: &str, id: &str, at: &Placement) -> bool {
        if self.mode == Mode::Full {
            return false;
        }
        self.nodes
            .get(&(account.to_owned(), id.to_owned()))
            .and_then(|n| n.placement.as_ref())
            .is_some_and(|p| p.source != at.source && p.depth <= at.depth)
    }

    async fn visit_page(
        &mut self,
        account: &str,
        id: &str,
        node: Option<PageNode>,
        mut at: Placement,
        queue: &mut VecDeque<Visit>,
    ) {
        let doc = document_id(account, id);
        if let Some(p) = self.placed.get(&doc)
            && p.placement.depth <= at.depth
        {
            return;
        }
        if self.placed_elsewhere(account, id, &at) {
            return;
        }
        let (max_depth, max_pages) = self.k.max;
        let pages = self.runs.entry(at.source.clone()).or_default().pages;
        if pages >= max_pages && !self.placed.contains_key(&doc) {
            let run = self.runs.get_mut(&at.source).expect("source run");
            if run.limit.is_none() {
                tracing::warn!(source = %at.source, "kb: source stopped at {max_pages} pages");
                run.limit = Some(format!("stopped at {max_pages} pages"));
            }
            return;
        }
        let key = (account.to_owned(), id.to_owned());
        let node = match node {
            Some(n) => n,
            None => match self.notion.page(account, id).await {
                Ok(n) => n,
                Err(e) => {
                    tracing::info!(%account, page = %id, error = %format!("{e:#}"), "kb: cannot read a page; keeping its last version");
                    self.report.failed += 1;
                    self.keep_subtree(account, id);
                    return;
                }
            },
        };
        if node.trashed {
            self.trashed.push(key);
            return;
        }
        let stored = self.nodes.get(&key).cloned();
        let title = if node.title.is_empty() {
            match (at.depth, self.spec(&at.source)) {
                (0, Some(s)) if s.origin == Origin::Project => s.name.clone().unwrap_or_default(),
                _ => "Untitled".into(),
            }
        } else {
            node.title.clone()
        };
        at.path.push(title);
        let unchanged = !self.force.contains(&doc)
            && stored.as_ref().is_some_and(|s| {
                s.last_edited.as_deref() == Some(node.edited().as_str())
                    && s.render_version == Some(RENDER_VERSION)
            });
        let last_body = match (&stored, self.placed.get(&doc)) {
            (_, Some(p)) => Some(p.body.clone()),
            (Some(_), None) => self.k.stored_body(&doc).await,
            (None, None) => None,
        };
        let (body, children) = match (unchanged, last_body) {
            (true, Some(body)) => {
                self.report.unchanged += 1;
                let children = self
                    .placed
                    .get(&doc)
                    .map(|p| p.children.clone())
                    .or_else(|| stored.as_ref().map(|s| s.children.clone()))
                    .unwrap_or_default();
                (body, children)
            }
            (_, last) => match self.notion.render(account, id, self.k.limits).await {
                Ok(r) => {
                    self.report.rendered += 1;
                    if r.truncated {
                        self.report.truncated += 1;
                        tracing::info!(%account, page = %id, "kb: page cut short by the render limits");
                    }
                    (r.markdown, r.children)
                }
                Err(e) => {
                    tracing::info!(%account, page = %id, error = %format!("{e:#}"), "kb: cannot render a page; keeping its last version");
                    self.report.failed += 1;
                    match last {
                        Some(body) => (body, stored.map(|s| s.children).unwrap_or_default()),
                        None => {
                            self.keep_subtree(account, id);
                            return;
                        }
                    }
                }
            },
        };
        if let Some(old) = self.placed.remove(&doc)
            && let Some(r) = self.runs.get_mut(&old.placement.source)
        {
            r.pages = r.pages.saturating_sub(1);
        }
        self.runs.entry(at.source.clone()).or_default().pages += 1;
        let depth = at.depth;
        if depth >= max_depth && !children.is_empty() {
            let run = self.runs.entry(at.source.clone()).or_default();
            if run.limit.is_none() {
                tracing::warn!(source = %at.source, "kb: source stopped at depth {max_depth}");
                run.limit = Some(format!("stopped {max_depth} levels down"));
            }
        } else {
            for c in &children {
                let known = self.nodes.contains_key(&(account.to_owned(), c.id.clone()));
                if self.mode == Mode::Incremental && known {
                    continue;
                }
                let child_at = Placement {
                    source: at.source.clone(),
                    depth: depth + 1,
                    parent: Some(doc.clone()),
                    path: at.path.clone(),
                    database: None,
                    kind: DocKind::Page,
                };
                queue.push_back(match c.kind {
                    ChildKind::Page => Visit::Page {
                        account: account.to_owned(),
                        id: c.id.clone(),
                        node: None,
                        at: child_at,
                    },
                    ChildKind::Database => Visit::Database {
                        account: account.to_owned(),
                        id: c.id.clone(),
                        at: child_at,
                    },
                });
            }
        }
        self.placed.insert(
            doc,
            Placed {
                account: account.to_owned(),
                node,
                placement: at,
                body,
                children,
            },
        );
    }

    /// Reads a database and its rows once per run.
    async fn fetch_rows(&mut self, account: &str, db: DatabaseNode) {
        let key = (account.to_owned(), db.id.clone());
        let mut rows = Vec::new();
        let mut ok = true;
        for ds in &db.data_sources {
            match self.notion.rows(account, ds, None).await {
                Ok(r) => rows.extend(r),
                Err(e) => {
                    tracing::info!(%account, data_source = %ds, error = %format!("{e:#}"), "kb: cannot read a database; keeping its rows");
                    self.report.failed += 1;
                    ok = false;
                }
            }
        }
        if !ok {
            self.keep_subtree(account, &db.id);
        }
        self.dbs.insert(key, Some((db, rows)));
    }

    async fn visit_database(
        &mut self,
        account: &str,
        id: &str,
        at: Placement,
        queue: &mut VecDeque<Visit>,
    ) {
        if self.skip.contains(id) {
            return;
        }
        let key = (account.to_owned(), id.to_owned());
        if self.db_depth.get(&key).is_some_and(|d| *d <= at.depth)
            || self.placed_elsewhere(account, id, &at)
        {
            return;
        }
        self.db_depth.insert(key.clone(), at.depth);
        if !self.dbs.contains_key(&key) {
            match self.notion.database(account, id).await {
                Ok(db) => self.fetch_rows(account, db).await,
                Err(e) => {
                    tracing::info!(%account, database = %id, error = %format!("{e:#}"), "kb: cannot read a database; keeping its rows");
                    self.report.failed += 1;
                    self.keep_subtree(account, id);
                    self.dbs.insert(key.clone(), None);
                }
            }
        }
        let Some(Some((db, rows))) = self.dbs.get(&key).cloned() else {
            return;
        };
        if db.trashed
            || self.skip.contains(&db.id)
            || db.data_sources.iter().any(|d| self.skip.contains(d))
        {
            self.skip.insert(db.id.clone());
            return;
        }
        let name = if db.name.is_empty() {
            "Untitled database".to_owned()
        } else {
            db.name.clone()
        };
        let mut db_at = at.clone();
        db_at.path.push(name.clone());
        self.db_nodes.push((
            key,
            Node {
                kind: "database".into(),
                title: name.clone(),
                last_edited: None,
                render_version: None,
                children: Vec::new(),
                rows: rows.iter().map(|r| r.id.clone()).collect(),
                data_sources: db.data_sources.clone(),
                placement: Some(db_at.clone()),
            },
        ));
        let max_depth = self.k.max.0;
        if at.depth >= max_depth {
            let run = self.runs.entry(at.source.clone()).or_default();
            if run.limit.is_none() {
                run.limit = Some(format!("stopped {max_depth} levels down"));
            }
            return;
        }
        for row in rows.into_iter().filter(|r| !r.trashed) {
            queue.push_back(Visit::Page {
                account: account.to_owned(),
                id: row.id.clone(),
                node: Some(row),
                at: Placement {
                    source: at.source.clone(),
                    depth: at.depth + 1,
                    parent: at.parent.clone(),
                    path: db_at.path.clone(),
                    database: Some(DbRef {
                        id: db.id.clone(),
                        name: name.clone(),
                    }),
                    kind: DocKind::Row,
                },
            });
        }
    }

    /// Keeps the documents at and below a node that could not be read.
    fn keep_subtree(&mut self, account: &str, id: &str) {
        let mut stack = vec![id.to_owned()];
        let mut seen = HashSet::new();
        while let Some(id) = stack.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let Some(n) = self.nodes.get(&(account.to_owned(), id.clone())) else {
                continue;
            };
            if n.kind == "database" {
                stack.extend(n.rows.iter().cloned());
            } else {
                self.keep.insert(document_id(account, &id));
                stack.extend(n.children.iter().map(|c| c.id.clone()));
            }
        }
    }

    // ---- Incremental ----

    /// Queues what changed in `account` since `since`: rows of known
    /// databases, known pages, and new pages under known ones.
    pub(super) async fn incremental(
        &mut self,
        account: &str,
        since: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        let since = since - TimeDelta::minutes(CURSOR_SLACK);
        let mut queue = VecDeque::new();
        let dbs: Vec<(String, Node)> = self
            .nodes
            .iter()
            .filter(|((a, _), n)| a == account && n.kind == "database" && n.placement.is_some())
            .map(|((_, id), n)| (id.clone(), n.clone()))
            .collect();
        let mut known_sources = HashSet::new();
        for (db_id, n) in dbs {
            let p = n.placement.clone().expect("placed database");
            for ds in &n.data_sources {
                known_sources.insert(ds.clone());
                let rows = self.notion.rows(account, ds, Some(since)).await?;
                for row in rows {
                    queue.push_back(Visit::Page {
                        account: account.to_owned(),
                        id: row.id.clone(),
                        node: Some(row),
                        at: Placement {
                            source: p.source.clone(),
                            depth: p.depth + 1,
                            parent: p.parent.clone(),
                            path: p.path.clone(),
                            database: Some(DbRef {
                                id: db_id.clone(),
                                name: n.title.clone(),
                            }),
                            kind: DocKind::Row,
                        },
                    });
                }
            }
        }
        for page in self.notion.recent_pages(account, since, MAX_RECENT).await? {
            if let NodeParent::DataSource { .. } = page.parent {
                continue; // rows: above, when their database is known
            }
            if let Some(at) = self.proposal_for(account, &page).await {
                queue.push_back(Visit::Page {
                    account: account.to_owned(),
                    id: page.id.clone(),
                    node: Some(page),
                    at,
                });
            }
        }
        self.drain(queue).await;
        Ok(())
    }

    /// Where `page` goes: its stored placement, or under its parent page
    /// (or the database it is a row of) when that is known.
    async fn proposal_for(&mut self, account: &str, page: &PageNode) -> Option<Placement> {
        let stored = self
            .nodes
            .get(&(account.to_owned(), page.id.clone()))
            .and_then(|n| n.placement.clone());
        if let Some(p) = stored {
            return Some(p.proposal());
        }
        let mut parent = page.parent.clone();
        for _ in 0..MAX_BLOCK_HOPS {
            match parent {
                NodeParent::Block(b) => match self.notion.block_parent(account, &b).await {
                    Ok(p) => parent = p,
                    Err(_) => return None,
                },
                _ => break,
            }
        }
        match parent {
            NodeParent::Page(pid) => {
                let p = self.nodes.get(&(account.to_owned(), pid.clone()))?;
                let at = p.placement.as_ref()?;
                (p.kind != "database").then(|| Placement {
                    source: at.source.clone(),
                    depth: at.depth + 1,
                    parent: Some(document_id(account, &pid)),
                    path: at.path.clone(),
                    database: None,
                    kind: DocKind::Page,
                })
            }
            NodeParent::DataSource {
                data_source_id,
                database_id,
            } => {
                let (db_id, n) = self.nodes.iter().find(|((a, id), n)| {
                    a == account
                        && n.kind == "database"
                        && (n.data_sources.contains(&data_source_id)
                            || database_id.as_deref() == Some(id.as_str()))
                })?;
                let at = n.placement.as_ref()?;
                Some(Placement {
                    source: at.source.clone(),
                    depth: at.depth + 1,
                    parent: at.parent.clone(),
                    path: at.path.clone(),
                    database: Some(DbRef {
                        id: db_id.1.clone(),
                        name: n.title.clone(),
                    }),
                    kind: DocKind::Row,
                })
            }
            _ => None,
        }
    }

    /// Re-reads one page now (after a write, or "refresh this document"),
    /// placing it under its parent when it is new. Returns its document id
    /// when it is (still) part of the knowledge base.
    pub(super) async fn one_page(
        &mut self,
        account: &str,
        page_id: &str,
    ) -> anyhow::Result<Option<String>> {
        let page_id = normalize_id(page_id);
        let doc = document_id(account, &page_id);
        self.force.insert(doc.clone());
        let node = self.notion.page(account, &page_id).await?;
        if node.trashed {
            self.trashed.push((account.to_owned(), page_id));
            return Ok(None);
        }
        let Some(at) = self.proposal_for(account, &node).await else {
            return Ok(None);
        };
        let mut queue = VecDeque::new();
        queue.push_back(Visit::Page {
            account: account.to_owned(),
            id: page_id,
            node: Some(node),
            at,
        });
        self.drain(queue).await;
        Ok(self.placed.contains_key(&doc).then_some(doc))
    }

    // ---- Writing ----

    /// A page's title from this run, the last crawl or the registry.
    fn title_of(&self, account: &str, page: &str) -> Option<String> {
        let id = normalize_id(page);
        if let Some(p) = self.placed.get(&document_id(account, &id)) {
            return p.placement.path.last().cloned();
        }
        if let Some(n) = self.nodes.get(&(account.to_owned(), id.clone()))
            && !n.title.is_empty()
        {
            return Some(n.title.clone());
        }
        self.registry
            .projects
            .iter()
            .find(|p| {
                p.page.as_ref().is_some_and(|s| {
                    s.container.account == account && normalize_id(&s.external_id) == id
                })
            })
            .map(|p| p.name.clone())
    }

    fn document(&self, doc: &str, p: &Placed) -> Document {
        let spec = self.spec(&p.placement.source);
        let mut properties: BTreeMap<String, Vec<String>> = p.node.properties.clone();
        for (name, values) in &mut properties {
            if p.node.types.get(name).map(String::as_str) == Some("relation") {
                for v in values.iter_mut() {
                    if let Some(t) = self.title_of(&p.account, v) {
                        *v = t;
                    }
                }
            }
        }
        let meta = DocMeta {
            account: Some(p.account.clone()),
            page_id: Some(p.node.id.clone()),
            source_id: Some(p.placement.source.clone()),
            source_name: spec.map(|s| self.source_name(s)),
            kind: Some(p.placement.kind.as_str().to_owned()),
            parent_id: p.placement.parent.clone(),
            path: p.placement.path.clone(),
            database_id: p.placement.database.as_ref().map(|d| d.id.clone()),
            database_name: p.placement.database.as_ref().map(|d| d.name.clone()),
            properties,
        };
        let mut metadata = Map::new();
        if let Some(project) = spec.and_then(|s| s.project.as_deref())
            && let Some(pr) = self.registry.project(project)
        {
            metadata.insert("project_name".into(), Value::from(pr.name.clone()));
        }
        meta.write_to(&mut metadata);
        Document {
            id: doc.to_owned(),
            source: NOTION_SOURCE.to_owned(),
            title: p.placement.path.last().cloned().unwrap_or_default(),
            body: p.body.clone(),
            url: p.node.url.clone(),
            project: spec.and_then(|s| s.project.clone()),
            updated_at: p.node.last_edited,
            metadata,
        }
    }

    /// A source's display name: its given name, else its root's title.
    pub(super) fn source_name(&self, s: &SourceSpec) -> String {
        if let Some(n) = &s.name {
            return n.clone();
        }
        s.root
            .as_deref()
            .and_then(|r| self.title_of(&s.account, r))
            .or_else(|| s.link.clone())
            .unwrap_or_else(|| s.id.clone())
    }

    /// Upserts every placed document and records the nodes; with
    /// `remove`, deletes what this run no longer reaches.
    pub(super) async fn finish(&mut self, remove: bool) -> anyhow::Result<()> {
        let mut ids: Vec<String> = self.placed.keys().cloned().collect();
        ids.sort();
        let mut nodes = Vec::new();
        for id in &ids {
            let p = &self.placed[id];
            let doc = self.document(id, p);
            self.k.ingest_kb.upsert(doc).await?;
            self.report.documents += 1;
            nodes.push((
                (p.account.clone(), p.node.id.clone()),
                Node {
                    kind: p.placement.kind.as_str().to_owned(),
                    title: p.placement.path.last().cloned().unwrap_or_default(),
                    last_edited: Some(p.node.edited()),
                    render_version: Some(RENDER_VERSION),
                    children: p.children.clone(),
                    rows: Vec::new(),
                    data_sources: Vec::new(),
                    placement: Some(p.placement.clone()),
                },
            ));
        }
        nodes.append(&mut self.db_nodes);

        let mut gone_nodes = Vec::new();
        for (account, id) in std::mem::take(&mut self.trashed) {
            let doc = document_id(&account, &id);
            if self.k.has_document(&doc).await? {
                self.k.ingest_kb.delete(&doc).await?;
                self.report.deleted += 1;
            }
            gone_nodes.push((account, id));
        }
        if remove {
            gone_nodes.extend(self.remove_unreached().await?);
        }
        let db = self.k.db.clone();
        db::blocking(move || -> anyhow::Result<()> {
            state::delete_nodes(&db, &gone_nodes)?;
            state::save_nodes(&db, &nodes)
        })
        .await?;
        Ok(())
    }

    /// Deletes documents no source reached, where that is safe; returns
    /// the nodes to forget.
    async fn remove_unreached(&mut self) -> anyhow::Result<Vec<(String, String)>> {
        let failed: HashSet<&str> = self
            .runs
            .iter()
            .filter(|(_, r)| r.error.is_some())
            .map(|(id, _)| id.as_str())
            .collect();
        let mut project_accounts: HashSet<&str> = HashSet::new();
        for p in &self.registry.projects {
            if let Some(page) = &p.page {
                project_accounts.insert(page.container.account.as_str());
            }
        }
        let mut gone = Vec::new();
        let mut candidates = self.k.ingest_kb.document_ids(NOTION_SOURCE).await?;
        candidates.extend(self.k.ingest_kb.document_ids(PROJECT_PAGES).await?);
        for id in candidates {
            if self.placed.contains_key(&id) || self.keep.contains(&id) {
                continue;
            }
            let Some(stored) = self.k.ingest_kb.get_document(&id).await? else {
                continue;
            };
            let account = stored
                .meta
                .account
                .clone()
                .or_else(|| super::account_of(&id));
            let source = stored.meta.source_id.clone();
            let configured = account
                .as_deref()
                .is_some_and(|a| self.notion.has_account(a));
            let delete = if !configured {
                true
            } else {
                let a = account.as_deref().unwrap_or_default();
                let is_project = source.as_deref().is_none_or(|s| s.starts_with("project:"));
                let inventory_known = if is_project {
                    self.registry.discovered.iter().any(|d| d == a) || project_accounts.contains(a)
                } else {
                    !self.sources_failed.contains(a)
                };
                let in_scope = self.only.is_empty()
                    || source.as_deref().is_some_and(|s| self.only.contains(s));
                inventory_known && in_scope && source.as_deref().is_none_or(|s| !failed.contains(s))
            };
            if delete {
                self.k.ingest_kb.delete(&id).await?;
                self.report.deleted += 1;
                if let (Some(a), Some(p)) = (account, stored.meta.page_id) {
                    gone.push((a, p));
                }
            }
        }
        // Databases no longer reached, in accounts where that is known.
        if self.only.is_empty() {
            let reached: HashSet<&(String, String)> = self.db_depth.keys().collect();
            for (key, n) in &self.nodes {
                if n.kind == "database"
                    && !reached.contains(key)
                    && !self.sources_failed.contains(&key.0)
                {
                    gone.push(key.clone());
                }
            }
        }
        Ok(gone)
    }

    /// The `knowledge_sources` rows this run leaves.
    pub(super) fn source_rows(&self, stored: &[SourceRow]) -> Vec<SourceRow> {
        self.specs
            .iter()
            .filter(|s| self.only.is_empty() || self.only.contains(&s.id))
            .map(|s| {
                let run = self.runs.get(&s.id).cloned().unwrap_or_default();
                let before = stored.iter().find(|r| r.id == s.id);
                let (state, message) = if !s.enabled {
                    ("disabled".to_owned(), None)
                } else if let Some(p) = &s.problem {
                    ("problem".to_owned(), Some(p.clone()))
                } else if let Some((st, m)) = &run.error {
                    (st.clone(), Some(m.clone()))
                } else {
                    ("ok".to_owned(), s.warning.clone())
                };
                SourceRow {
                    id: s.id.clone(),
                    account: s.account.clone(),
                    origin: s.origin.as_str().to_owned(),
                    spec: serde_json::to_string(s).unwrap_or_default(),
                    state,
                    message,
                    limit_hit: run.limit.clone(),
                    root_kind: run
                        .root_kind
                        .clone()
                        .or_else(|| before.and_then(|b| b.root_kind.clone())),
                    last_crawl: if run.crawled && run.error.is_none() {
                        Some(self.now)
                    } else {
                        before.and_then(|b| b.last_crawl)
                    },
                }
            })
            .collect()
    }
}
