//! Project discovery: project pages → child databases → data sources,
//! classified as task or calendar containers.
//!
//! Two layouts are supported, and can be mixed:
//! - **Project pages.** A project is the top-most page above a database,
//!   however deep the database sits (sub-pages, columns, toggles). With
//!   `project_roots`, every child page of a root is a project and the crawl
//!   goes down from it. Without roots, a search lists every data source
//!   shared with the integration and climbs from each one to its top page.
//!   Databases under a page named like an archive are left out.
//! - **A projects database.** When a task data source has a relation named
//!   like `Project`, its target is a projects registry: every row is a
//!   project, and the task data source is a shared task container of each
//!   of them. A row page can also hold its own databases.
//!
//! Classification is a score over the schema, the name and a few sample
//! rows; [`ClassifyOptions`] can change keywords or pin a data source's kind.

use std::collections::{BTreeMap, HashMap};

use atrium_core::Result;
use atrium_core::model::{ContainerRef, Project, SourceRef};
use serde::{Deserialize, Serialize};

use crate::api::{Block, DataSource, Page, Parent, PropertyKind, PropertyValue, SearchResult};
use crate::client::{CONNECTOR_ID, NotionClient, NotionError, Query};
use crate::schema::{Schema, normalize_id, same_id};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerKind {
    Tasks,
    Calendar,
    /// A database whose rows are projects (found through task relations).
    Projects,
    /// None of the above; listed by the dev CLI but not attached to a project.
    Other,
}

/// Heuristic knobs. Deserializable so the hub can load them from config.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClassifyOptions {
    /// Data source (or database) id → kind. Wins over every heuristic.
    pub overrides: BTreeMap<String, ContainerKind>,
    /// Lower-case substrings of a data source name that suggest tasks.
    pub task_keywords: Vec<String>,
    /// Lower-case substrings of a data source name that suggest a calendar.
    pub calendar_keywords: Vec<String>,
    /// Lower-case substrings of a data source name that rule it out
    /// (shopping lists, finance, time tracking, ...).
    pub ignore_keywords: Vec<String>,
    /// Lower-case substrings of a page title whose databases are left out.
    pub archive_keywords: Vec<String>,
    /// Lower-case substrings of a relation name that point at projects.
    pub project_relation_keywords: Vec<String>,
    /// Rows sampled to see whether dates carry times or ranges (0 = none).
    pub sample_rows: u32,
    /// How deep to look for databases below a project page (pages and blocks).
    pub max_block_depth: u32,
}

impl Default for ClassifyOptions {
    fn default() -> Self {
        let words = |w: &[&str]| w.iter().map(|s| (*s).to_owned()).collect();
        Self {
            overrides: BTreeMap::new(),
            task_keywords: words(&[
                "task",
                "todo",
                "to-do",
                "to do",
                "action item",
                "backlog",
                "issue",
                "ticket",
                "задач",
            ]),
            calendar_keywords: words(&[
                "calendar",
                "meeting",
                "event",
                "schedule",
                "agenda",
                "session",
                "call",
                "встреч",
                "календар",
            ]),
            ignore_keywords: words(&[
                "wish",
                "shopping",
                "order",
                "email",
                "income",
                "spending",
                "expense",
                "invoice",
                "time tracking",
                "time entr",
                "summar",
            ]),
            archive_keywords: words(&["archive"]),
            project_relation_keywords: words(&["project", "проект"]),
            sample_rows: 10,
            max_block_depth: 4,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Classification {
    pub kind: ContainerKind,
    pub task_score: i32,
    pub calendar_score: i32,
    /// Human-readable reasons, for the dev CLI and debugging.
    pub reasons: Vec<String>,
}

/// Classifies a data source from its schema, name and sample rows.
pub fn classify(schema: &Schema, samples: &[Page], opts: &ClassifyOptions) -> Classification {
    let mut reasons = Vec::new();
    for id in [Some(&schema.data_source_id), schema.database_id.as_ref()]
        .into_iter()
        .flatten()
    {
        if let Some((_, kind)) = opts
            .overrides
            .iter()
            .find(|(k, _)| normalize_id(k) == normalize_id(id))
        {
            reasons.push("override".to_owned());
            return Classification {
                kind: *kind,
                task_score: 0,
                calendar_score: 0,
                reasons,
            };
        }
    }

    let (mut tasks, mut cal) = (0, 0);
    let name = schema.name.to_lowercase();
    if let Some(k) = opts
        .ignore_keywords
        .iter()
        .find(|k| name.contains(k.as_str()))
    {
        reasons.push(format!("name matches ignore keyword {k:?}"));
        return Classification {
            kind: ContainerKind::Other,
            task_score: 0,
            calendar_score: 0,
            reasons,
        };
    }
    if opts.task_keywords.iter().any(|k| name.contains(k.as_str())) {
        tasks += 3;
        reasons.push(format!("name {:?} suggests tasks", schema.name));
    }
    if opts
        .calendar_keywords
        .iter()
        .any(|k| name.contains(k.as_str()))
    {
        cal += 3;
        reasons.push(format!("name {:?} suggests a calendar", schema.name));
    }

    let has = |f: fn(&PropertyKind) -> bool| schema.properties.iter().any(|p| f(&p.kind));
    let named = |f: fn(&PropertyKind) -> bool, words: &[&str]| {
        schema.properties.iter().any(|p| {
            let n = p.name.to_lowercase();
            f(&p.kind) && words.iter().any(|w| n.contains(w))
        })
    };
    let has_date = has(|k| matches!(k, PropertyKind::Date));
    let has_status = has(|k| matches!(k, PropertyKind::Status { .. }));
    let has_checkbox = named(
        |k| matches!(k, PropertyKind::Checkbox),
        &["done", "complete", "finished", "checked", "готово"],
    );
    if has_date && (has_status || has_checkbox) {
        tasks += 3;
        reasons.push("date plus status/done checkbox".to_owned());
    } else if has_status {
        tasks += 1;
        reasons.push("status property".to_owned());
    }
    if named(
        |k| matches!(k, PropertyKind::Date),
        &["due", "deadline", "срок"],
    ) {
        tasks += 2;
        reasons.push("due/deadline date".to_owned());
    }
    if named(
        |k| matches!(k, PropertyKind::People),
        &["assign", "owner", "responsible"],
    ) {
        tasks += 1;
        reasons.push("assignee people".to_owned());
    }
    if named(
        |k| matches!(k, PropertyKind::People),
        &["attendee", "participant", "guest"],
    ) {
        cal += 2;
        reasons.push("attendee people".to_owned());
    }
    if has_date && !has_status && !has_checkbox {
        cal += 1;
        reasons.push("date without status".to_owned());
    }

    // Bookkeeping dates (synced, received, ...) carry times without being events.
    const BOOKKEEPING: &[&str] = &[
        "sync", "updated", "created", "edited", "received", "captured", "surfaced", "last ",
    ];
    let dates: Vec<_> = samples
        .iter()
        .flat_map(|p| p.properties.iter())
        .filter(|(name, _)| {
            let n = name.to_lowercase();
            !BOOKKEEPING.iter().any(|w| n.contains(w))
        })
        .filter_map(|(_, v)| match v {
            PropertyValue::Date(Some(d)) => Some(d),
            _ => None,
        })
        .collect();
    if dates.iter().any(|d| d.is_range()) {
        cal += 3;
        reasons.push("sample dates are ranges".to_owned());
    } else if dates.iter().any(|d| d.has_time()) {
        cal += 2;
        reasons.push("sample dates have times".to_owned());
    } else if !dates.is_empty() {
        tasks += 1;
        reasons.push("sample dates are whole days".to_owned());
    }

    let kind = if tasks > cal && tasks >= 3 {
        ContainerKind::Tasks
    } else if cal > tasks && cal >= 3 {
        ContainerKind::Calendar
    } else {
        ContainerKind::Other
    };
    Classification {
        kind,
        task_score: tasks,
        calendar_score: cal,
        reasons,
    }
}

#[derive(Debug, Clone)]
pub struct DiscoveredContainer {
    pub database_id: String,
    pub data_source_id: String,
    pub name: String,
    pub schema: Schema,
    pub classification: Classification,
}

#[derive(Debug, Clone)]
pub struct DiscoveredProject {
    pub page_id: String,
    pub title: String,
    pub url: Option<String>,
    /// The root the project was found under, or `None` when found by search.
    pub root: Option<String>,
    pub containers: Vec<DiscoveredContainer>,
    /// The projects database this project is a row of, if any.
    pub registry: Option<String>,
    /// The registry row, when it is a different page from `page_id` (a
    /// project page and a row with the same title are merged). Relations
    /// point at the row, so it becomes the canonical project page.
    pub row_id: Option<String>,
    /// Task data sources shared by all rows of the registry (by relation).
    pub shared_task_containers: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Discovery {
    pub projects: Vec<DiscoveredProject>,
    /// Data sources that are not under a project page (e.g. directly under a
    /// root, or at the workspace level).
    pub unattached: Vec<DiscoveredContainer>,
    /// Databases that could not be read (linked views, missing access).
    pub skipped: Vec<String>,
}

impl Discovery {
    fn containers_mut(&mut self) -> impl Iterator<Item = &mut DiscoveredContainer> {
        self.projects
            .iter_mut()
            .flat_map(|p| p.containers.iter_mut())
            .chain(self.unattached.iter_mut())
    }

    pub fn containers(&self) -> impl Iterator<Item = &DiscoveredContainer> {
        self.projects
            .iter()
            .flat_map(|p| p.containers.iter())
            .chain(self.unattached.iter())
    }

    /// Gives projects the names in `names` (page id → name) in place of
    /// their pages' titles; a projects-database row matches by its row id
    /// too. Project ids are derived from the new names.
    pub fn rename_projects(&mut self, names: &BTreeMap<String, String>) {
        for p in &mut self.projects {
            let ids = || std::iter::once(&p.page_id).chain(&p.row_id);
            let name = names
                .iter()
                .find(|(page, _)| ids().any(|id| same_id(id, page)))
                .map(|(_, name)| name.clone());
            if let Some(name) = name {
                p.title = name;
            }
        }
    }

    /// Task data sources linked to a projects registry: they belong to every
    /// row project, not to the page that happens to hold them.
    fn shared_task_ids(&self) -> Vec<String> {
        self.projects
            .iter()
            .flat_map(|p| p.shared_task_containers.iter().cloned())
            .collect()
    }
}

fn matches_any(text: &str, words: &[String]) -> bool {
    let t = text.to_lowercase();
    words.iter().any(|w| t.contains(w.as_str()))
}

pub struct Discoverer<'a> {
    pub client: &'a NotionClient,
    pub opts: &'a ClassifyOptions,
}

impl Discoverer<'_> {
    pub async fn discover(&self, roots: &[String]) -> Result<Discovery> {
        let mut out = if roots.is_empty() {
            self.discover_by_search().await?
        } else {
            self.discover_from_roots(roots).await?
        };
        self.link_registries(&mut out).await?;
        Ok(out)
    }

    /// Finds projects databases through the project relations of task data
    /// sources and adds their rows as projects.
    async fn link_registries(&self, out: &mut Discovery) -> Result<()> {
        let mut registries: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for c in out.containers() {
            if c.classification.kind != ContainerKind::Tasks {
                continue;
            }
            for p in &c.schema.properties {
                if let PropertyKind::Relation {
                    data_source_id: Some(target),
                    ..
                } = &p.kind
                    && matches_any(&p.name, &self.opts.project_relation_keywords)
                    && normalize_id(target) != c.data_source_id
                {
                    registries
                        .entry(normalize_id(target))
                        .or_default()
                        .push(c.data_source_id.clone());
                }
            }
        }
        for (registry, task_ids) in registries {
            for c in out.containers_mut() {
                if c.data_source_id == registry {
                    c.classification.kind = ContainerKind::Projects;
                    c.classification
                        .reasons
                        .push("target of a task data source's project relation".to_owned());
                }
            }
            let rows = match self
                .client
                .query_data_source_all(&registry, &Query::default())
                .await
            {
                Ok(rows) => rows,
                Err(NotionError::Api {
                    status: 404 | 403, ..
                }) => {
                    out.skipped.push(registry.clone());
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            for row in rows.iter().filter(|r| !r.is_trashed()) {
                let id = normalize_id(&row.id);
                let title = row.title();
                // A row named like a project page (not itself a row) is the same project.
                let found = out
                    .projects
                    .iter()
                    .position(|p| p.page_id == id)
                    .or_else(|| {
                        out.projects.iter().position(|p| {
                            p.registry.is_none()
                                && p.title.trim().eq_ignore_ascii_case(title.trim())
                        })
                    });
                let project = match found {
                    Some(i) => {
                        let p = &mut out.projects[i];
                        if p.page_id != id {
                            p.row_id = Some(id);
                        }
                        p
                    }
                    None => {
                        out.projects.push(DiscoveredProject {
                            page_id: id,
                            title,
                            url: row.url.clone(),
                            root: None,
                            containers: Vec::new(),
                            registry: None,
                            row_id: None,
                            shared_task_containers: Vec::new(),
                        });
                        out.projects.last_mut().expect("just pushed")
                    }
                };
                project.registry = Some(registry.clone());
                for t in &task_ids {
                    if !project.shared_task_containers.contains(t) {
                        project.shared_task_containers.push(t.clone());
                    }
                }
            }
        }
        Ok(())
    }

    async fn discover_from_roots(&self, roots: &[String]) -> Result<Discovery> {
        let mut out = Discovery::default();
        for root in roots {
            let root = normalize_id(root);
            for block in self.client.block_children_all(&root).await? {
                match block.kind.as_str() {
                    "child_page"
                        if matches_any(
                            block.child_title().unwrap_or_default(),
                            &self.opts.archive_keywords,
                        ) => {}
                    "child_page" => {
                        let mut containers = Vec::new();
                        for db in self.databases_under(&block.id, 0).await? {
                            self.load_database(&db, &mut containers, &mut out.skipped)
                                .await?;
                        }
                        out.projects.push(DiscoveredProject {
                            page_id: normalize_id(&block.id),
                            title: block.child_title().unwrap_or_default().to_owned(),
                            url: None,
                            root: Some(root.clone()),
                            containers,
                            registry: None,
                            row_id: None,
                            shared_task_containers: Vec::new(),
                        });
                    }
                    "child_database" => {
                        self.load_database(&block.id, &mut out.unattached, &mut out.skipped)
                            .await?;
                    }
                    _ => {}
                }
            }
        }
        Ok(out)
    }

    /// Database ids under a page, descending into sub-pages and container
    /// blocks, but not into archive pages.
    async fn databases_under(&self, block_id: &str, depth: u32) -> Result<Vec<String>> {
        let mut out = Vec::new();
        let mut stack: Vec<(String, u32)> = vec![(block_id.to_owned(), depth)];
        while let Some((id, depth)) = stack.pop() {
            let children: Vec<Block> = self.client.block_children_all(&id).await?;
            for b in children {
                match b.kind.as_str() {
                    "child_database" => out.push(b.id.clone()),
                    "child_page" => {
                        let title = b.child_title().unwrap_or_default();
                        if depth < self.opts.max_block_depth
                            && !matches_any(title, &self.opts.archive_keywords)
                        {
                            stack.push((b.id.clone(), depth + 1));
                        }
                    }
                    _ if b.has_children && depth < self.opts.max_block_depth => {
                        stack.push((b.id.clone(), depth + 1));
                    }
                    _ => {}
                }
            }
        }
        Ok(out)
    }

    async fn load_database(
        &self,
        database_id: &str,
        into: &mut Vec<DiscoveredContainer>,
        skipped: &mut Vec<String>,
    ) -> Result<()> {
        let db = match self.client.retrieve_database(database_id).await {
            Ok(db) => db,
            // Linked database views and unshared databases are not retrievable.
            Err(NotionError::Api {
                status: 404 | 403, ..
            }) => {
                skipped.push(normalize_id(database_id));
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        };
        if db.in_trash {
            return Ok(());
        }
        for ds_ref in &db.data_sources {
            let ds = self.client.retrieve_data_source(&ds_ref.id).await?;
            into.push(self.classify_data_source(&ds).await?);
        }
        Ok(())
    }

    async fn classify_data_source(&self, ds: &DataSource) -> Result<DiscoveredContainer> {
        let schema = Schema::from_data_source(ds);
        let has_date = schema
            .properties
            .iter()
            .any(|p| matches!(p.kind, PropertyKind::Date));
        let samples = if has_date && self.opts.sample_rows > 0 {
            let q = Query {
                page_size: Some(self.opts.sample_rows),
                ..Query::default()
            };
            self.client
                .query_data_source(&ds.id, &q, None)
                .await?
                .results
        } else {
            Vec::new()
        };
        Ok(DiscoveredContainer {
            database_id: normalize_id(schema.database_id.as_deref().unwrap_or_default()),
            data_source_id: normalize_id(&ds.id),
            name: schema.name.clone(),
            classification: classify(&schema, &samples, self.opts),
            schema,
        })
    }

    /// Pages from a database's parent up to the top-most page, nearest
    /// first. Blocks (columns, toggles) are passed through. The climb stops
    /// at the workspace, at a database row (which is then the last page), at
    /// a page the integration cannot read, or after 12 steps.
    async fn ancestors(
        &self,
        start: &Parent,
        cache: &mut HashMap<String, Page>,
    ) -> Result<Vec<Page>> {
        let mut out = Vec::new();
        let mut next = start.clone();
        for _ in 0..12 {
            match next {
                Parent::PageId { page_id } => {
                    let id = normalize_id(&page_id);
                    let page = match cache.get(&id) {
                        Some(p) => p.clone(),
                        None => match self.client.retrieve_page(&id).await {
                            Ok(p) => {
                                cache.insert(id, p.clone());
                                p
                            }
                            Err(NotionError::Api {
                                status: 404 | 403, ..
                            }) => break,
                            Err(e) => return Err(e.into()),
                        },
                    };
                    next = page.parent.clone();
                    let is_row = matches!(
                        next,
                        Parent::DataSourceId { .. } | Parent::DatabaseId { .. }
                    );
                    out.push(page);
                    if is_row {
                        break;
                    }
                }
                Parent::BlockId { block_id } => match self.client.retrieve_block(&block_id).await {
                    Ok(b) => match b.parent {
                        Some(p) => next = p,
                        None => break,
                    },
                    Err(NotionError::Api {
                        status: 404 | 403, ..
                    }) => break,
                    Err(e) => return Err(e.into()),
                },
                _ => break,
            }
        }
        Ok(out)
    }

    async fn discover_by_search(&self) -> Result<Discovery> {
        let mut out = Discovery::default();
        let mut cache: HashMap<String, Page> = HashMap::new();
        let mut by_top: BTreeMap<String, Vec<DiscoveredContainer>> = BTreeMap::new();
        for r in self.client.search_all(None, Some("data_source")).await? {
            let SearchResult::DataSource(ds) = r else {
                continue;
            };
            if ds.in_trash {
                continue;
            }
            let mut c = self.classify_data_source(&ds).await?;
            let chain = match &ds.database_parent {
                Some(parent) => self.ancestors(parent, &mut cache).await?,
                None => Vec::new(),
            };
            if let Some(archive) = chain
                .iter()
                .map(Page::title)
                .find(|t| matches_any(t, &self.opts.archive_keywords))
            {
                c.classification.kind = ContainerKind::Other;
                c.classification
                    .reasons
                    .push(format!("under archive page {archive:?}"));
            }
            match chain.last() {
                Some(top) => by_top.entry(normalize_id(&top.id)).or_default().push(c),
                None => out.unattached.push(c),
            }
        }
        for (page_id, containers) in by_top {
            let page = &cache[&page_id];
            out.projects.push(DiscoveredProject {
                title: page.title(),
                url: page.url.clone(),
                page_id,
                root: None,
                containers,
                registry: None,
                row_id: None,
                shared_task_containers: Vec::new(),
            });
        }
        Ok(out)
    }
}

/// Project id from a page title: its slug without a trailing `home` or
/// `hub` (`"VOPUS HOME"` → `vopus`).
pub fn project_slug(title: &str) -> String {
    let slug = slugify(title);
    for suffix in ["-home", "-hub"] {
        if let Some(stem) = slug.strip_suffix(suffix) {
            return stem.to_owned();
        }
    }
    slug
}

/// Lower-case ASCII slug for a project id, e.g. `"Apollo – Q4"` → `apollo-q4`.
pub fn slugify(title: &str) -> String {
    let mut slug = String::new();
    for c in title.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    slug.trim_end_matches('-').to_owned()
}

impl Discovery {
    /// Converts to canonical projects. Only projects with at least one task
    /// or calendar container are returned. Ids are slugs of the title; a
    /// clash gets the first 8 hex digits of the page id appended.
    pub fn to_projects(&self, account: &str) -> Vec<Project> {
        let container = |id: &str| ContainerRef {
            connector: CONNECTOR_ID.to_owned(),
            account: account.to_owned(),
            container_id: id.to_owned(),
        };
        let shared = self.shared_task_ids();
        let mut used: Vec<String> = Vec::new();
        let mut out = Vec::new();
        for p in &self.projects {
            let of = |k: ContainerKind| {
                p.containers
                    .iter()
                    .filter(|c| c.classification.kind == k && !shared.contains(&c.data_source_id))
                    .map(|c| container(&c.data_source_id))
                    .collect::<Vec<_>>()
            };
            // The project's own task databases come first: they are the default target.
            let mut tasks = of(ContainerKind::Tasks);
            tasks.extend(p.shared_task_containers.iter().map(|id| container(id)));
            let calendars = of(ContainerKind::Calendar);
            if tasks.is_empty() && calendars.is_empty() {
                continue;
            }
            let mut id = project_slug(&p.title);
            if id.is_empty() || used.contains(&id) {
                let short: String = p.page_id.chars().filter(|c| *c != '-').take(8).collect();
                id = if id.is_empty() {
                    short
                } else {
                    format!("{id}-{short}")
                };
            }
            used.push(id.clone());
            out.push(Project {
                id,
                name: p.title.clone(),
                aliases: Vec::new(),
                keywords: Vec::new(),
                page: Some(SourceRef {
                    container: container(p.root.as_deref().unwrap_or("workspace")),
                    external_id: p.row_id.clone().unwrap_or_else(|| p.page_id.clone()),
                }),
                task_containers: tasks,
                calendar_containers: calendars,
                people: Vec::new(),
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::ClientOptions;
    use crate::schema::fixture_schema;
    use serde_json::{Value, json};
    use std::time::Duration;
    use wiremock::matchers::{method, path, path_regex};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn schema(name: &str, props: Value) -> Schema {
        let ds: DataSource = serde_json::from_value(json!({
            "id": "d5000000-0000-4000-8000-0000000000aa",
            "title": [{ "plain_text": name }],
            "parent": { "type": "database_id", "database_id": "db000000-0000-4000-8000-0000000000aa" },
            "properties": props
        }))
        .unwrap();
        Schema::from_data_source(&ds)
    }

    fn page_with_date(date: Value) -> Page {
        serde_json::from_value(json!({
            "id": "p", "created_time": "2026-11-01T00:00:00Z", "last_edited_time": "2026-11-01T00:00:00Z",
            "parent": { "type": "workspace", "workspace": true },
            "properties": { "When": { "type": "date", "date": date } }
        }))
        .unwrap()
    }

    #[test]
    fn classifies_task_fixture() {
        let c = classify(&fixture_schema(), &[], &ClassifyOptions::default());
        assert_eq!(c.kind, ContainerKind::Tasks, "{c:?}");
    }

    #[test]
    fn classifies_meetings_by_sampled_times() {
        let s = schema(
            "Notes",
            json!({
                "Title": { "id": "title", "name": "Title", "type": "title", "title": {} },
                "When": { "id": "a", "name": "When", "type": "date", "date": {} }
            }),
        );
        let opts = ClassifyOptions::default();
        let timed = [page_with_date(
            json!({ "start": "2026-11-03T10:00:00.000+01:00", "end": "2026-11-03T11:00:00.000+01:00" }),
        )];
        assert_eq!(classify(&s, &timed, &opts).kind, ContainerKind::Calendar);
        // Whole-day dates without status give no clear signal.
        let days = [page_with_date(json!({ "start": "2026-11-03" }))];
        assert_eq!(classify(&s, &days, &opts).kind, ContainerKind::Other);
    }

    #[test]
    fn classifies_meetings_by_name_and_attendees() {
        let s = schema(
            "Meetings",
            json!({
                "Title": { "id": "title", "name": "Title", "type": "title", "title": {} },
                "Date": { "id": "a", "name": "Date", "type": "date", "date": {} },
                "Attendees": { "id": "b", "name": "Attendees", "type": "people", "people": {} }
            }),
        );
        let c = classify(&s, &[], &ClassifyOptions::default());
        assert_eq!(c.kind, ContainerKind::Calendar);
        assert_eq!(c.calendar_score, 6);
    }

    #[test]
    fn checkbox_and_date_mean_tasks() {
        let s = schema(
            "Stuff",
            json!({
                "Name": { "id": "title", "name": "Name", "type": "title", "title": {} },
                "Done": { "id": "a", "name": "Done", "type": "checkbox", "checkbox": {} },
                "Date": { "id": "b", "name": "Date", "type": "date", "date": {} }
            }),
        );
        assert_eq!(
            classify(&s, &[], &ClassifyOptions::default()).kind,
            ContainerKind::Tasks
        );
    }

    #[test]
    fn overrides_and_keywords_are_configurable() {
        let mut opts = ClassifyOptions::default();
        opts.overrides.insert(
            "d50000000000400080000000000000aa".into(),
            ContainerKind::Calendar,
        );
        assert_eq!(
            classify(&fixture_schema(), &[], &opts).kind,
            ContainerKind::Tasks
        );
        let s = schema("Whatever", json!({}));
        assert_eq!(classify(&s, &[], &opts).kind, ContainerKind::Calendar);

        let opts: ClassifyOptions =
            serde_yaml_ng::from_str("calendar_keywords: [\"whatever\"]").unwrap();
        assert_eq!(classify(&s, &[], &opts).kind, ContainerKind::Calendar);
    }

    #[test]
    fn slugs() {
        assert_eq!(slugify("Apollo – Q4 Launch!"), "apollo-q4-launch");
        assert_eq!(slugify("  Дом  "), "дом");
        assert_eq!(slugify("🚀"), "");
        assert_eq!(project_slug("XR-IT HOME"), "xr-it");
        assert_eq!(project_slug("Home"), "home");
    }

    #[test]
    fn ignore_keywords_and_bookkeeping_dates() {
        let s = schema(
            "Anna Wish List",
            json!({
                "Name": { "id": "title", "name": "Name", "type": "title", "title": {} },
                "Status": { "id": "a", "name": "Status", "type": "status", "status": {} },
                "Due Date": { "id": "b", "name": "Due Date", "type": "date", "date": {} }
            }),
        );
        assert_eq!(
            classify(&s, &[], &ClassifyOptions::default()).kind,
            ContainerKind::Other
        );

        // A "Paid" checkbox is not a done checkbox, and sync times are not events.
        let s = schema(
            "Ledger",
            json!({
                "Name": { "id": "title", "name": "Name", "type": "title", "title": {} },
                "Paid": { "id": "a", "name": "Paid", "type": "checkbox", "checkbox": {} },
                "Last Synced At": { "id": "b", "name": "Last Synced At", "type": "date", "date": {} }
            }),
        );
        let synced: Page = serde_json::from_value(json!({
            "id": "p", "created_time": "2026-11-01T00:00:00Z", "last_edited_time": "2026-11-01T00:00:00Z",
            "parent": { "type": "workspace", "workspace": true },
            "properties": { "Last Synced At": { "type": "date", "date": { "start": "2026-11-03T10:00:00.000Z" } } }
        }))
        .unwrap();
        assert_eq!(
            classify(&s, &[synced], &ClassifyOptions::default()).kind,
            ContainerKind::Other
        );
    }

    fn list(results: Value) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "results": results, "next_cursor": null, "has_more": false
        }))
    }

    fn block(id: &str, kind: &str, title: &str, has_children: bool) -> Value {
        json!({ "object": "block", "id": id, "type": kind, "has_children": has_children, kind: { "title": title } })
    }

    #[tokio::test]
    async fn crawls_roots_into_projects() {
        let server = MockServer::start().await;
        let root = "aaaaaaaa-0000-4000-8000-000000000000";
        let proj = "b0000000-0000-4000-8000-00000000a001";
        let col = "cccccccc-0000-4000-8000-000000000000";
        let db = "db000000-0000-4000-8000-000000000001";
        let ds = "d5000000-0000-4000-8000-000000000001";
        let mount = |p: String, r: ResponseTemplate| {
            let server = &server;
            async move {
                Mock::given(method("GET"))
                    .and(path(p))
                    .respond_with(r)
                    .mount(server)
                    .await
            }
        };
        mount(
            format!("/v1/blocks/{root}/children"),
            list(json!([
                block(proj, "child_page", "Apollo", true),
                // An archive page directly under the root is not a project
                // (no mock for its children: crawling it would fail the test).
                block(
                    "abababab-0000-4000-8000-000000000000",
                    "child_page",
                    "Archive",
                    true
                ),
                block(
                    "dddddddd-0000-4000-8000-000000000000",
                    "child_database",
                    "Inbox",
                    false
                )
            ])),
        )
        .await;
        mount(
            format!("/v1/blocks/{proj}/children"),
            list(json!([
                { "object": "block", "id": col, "type": "column_list", "has_children": true, "column_list": {} },
                // Archive pages are not crawled (no mock: a request would fail the test).
                block("eeeeeeee-0000-4000-8000-000000000000", "child_page", "Archive", true),
                block("ffffffff-0000-4000-8000-000000000000", "child_page", "Notes", true)
            ])),
        )
        .await;
        mount(
            "/v1/blocks/ffffffff-0000-4000-8000-000000000000/children".into(),
            list(json!([])),
        )
        .await;
        mount(
            format!("/v1/blocks/{col}/children"),
            list(json!([block(db, "child_database", "Tasks", false)])),
        )
        .await;
        mount(
            format!("/v1/databases/{db}"),
            ResponseTemplate::new(200).set_body_json(json!({
                "object": "database", "id": db, "title": [{ "plain_text": "Tasks" }],
                "parent": { "type": "page_id", "page_id": proj },
                "data_sources": [{ "id": ds, "name": "Tasks" }]
            })),
        )
        .await;
        // The root-level database is a linked view: not retrievable.
        mount(
            "/v1/databases/dddddddd-0000-4000-8000-000000000000".into(),
            ResponseTemplate::new(404).set_body_json(json!({ "object": "error", "status": 404, "code": "object_not_found", "message": "x" })),
        )
        .await;
        mount(
            format!("/v1/data_sources/{ds}"),
            ResponseTemplate::new(200)
                .set_body_string(include_str!("../tests/fixtures/data_source_tasks.json")),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{ds}/query")))
            .respond_with(list(json!([])))
            .mount(&server)
            .await;

        let client = NotionClient::with_options(
            "t",
            ClientOptions {
                base_url: server.uri(),
                min_interval: Duration::ZERO,
                ..ClientOptions::default()
            },
        );
        let opts = ClassifyOptions::default();
        let d = Discoverer {
            client: &client,
            opts: &opts,
        }
        .discover(&[root.replace('-', "")])
        .await
        .unwrap();
        assert_eq!(d.projects.len(), 1);
        assert_eq!(d.projects[0].title, "Apollo");
        assert_eq!(d.projects[0].containers.len(), 1);
        // The linked view, and the fixture's projects registry (not shared here).
        assert_eq!(
            d.skipped,
            [
                "dddddddd-0000-4000-8000-000000000000",
                "d5000000-0000-4000-8000-0000000000ff"
            ]
        );

        let projects = d.to_projects("work");
        assert_eq!(projects[0].id, "apollo");
        assert_eq!(projects[0].task_containers[0].container_id, ds);
        assert_eq!(projects[0].page.as_ref().unwrap().external_id, proj);

        // A configured name replaces the title, matched by page id in any
        // spelling; the id follows the name and the page stays the same.
        let mut d = d;
        let names = BTreeMap::from([(proj.replace('-', "").to_uppercase(), "Zeus".to_owned())]);
        d.rename_projects(&names);
        let projects = d.to_projects("work");
        assert_eq!(
            (projects[0].id.as_str(), projects[0].name.as_str()),
            ("zeus", "Zeus")
        );
        assert_eq!(projects[0].page.as_ref().unwrap().external_id, proj);
    }

    fn client(server: &MockServer) -> NotionClient {
        NotionClient::with_options(
            "t",
            ClientOptions {
                base_url: server.uri(),
                min_interval: Duration::ZERO,
                ..ClientOptions::default()
            },
        )
    }

    fn page(id: &str, title: &str, parent: Value) -> Value {
        json!({
            "object": "page", "id": id, "created_time": "2026-11-01T00:00:00Z",
            "last_edited_time": "2026-11-01T00:00:00Z", "parent": parent,
            "properties": { "Name": { "type": "title", "title": [{ "plain_text": title }] } }
        })
    }

    /// Search mode, with all layouts seen in real workspaces: a shared task
    /// database related to a projects database, a project page holding
    /// "Task list / Tasks", a calendar in a toggle on a sub-page, and an
    /// archived board.
    #[tokio::test]
    async fn search_links_registry_and_climbs_to_top_pages() {
        let server = MockServer::start().await;
        let hub = "11111111-0000-4000-8000-000000000000";
        let registry_ds = "22222222-0000-4000-8000-000000000000";
        let shared_ds = "33333333-0000-4000-8000-000000000000";
        let project = "44444444-0000-4000-8000-000000000000";
        let task_list = "55555555-0000-4000-8000-000000000000";
        let own_ds = "66666666-0000-4000-8000-000000000000";
        let row_a = "77777777-0000-4000-8000-000000000000";
        let row_b = "88888888-0000-4000-8000-000000000000";
        let vopus = "99999999-0000-4000-8000-000000000000";
        let diaries = "aaaaaaaa-0000-4000-8000-000000000000";
        let toggle = "bbbbbbbb-0000-4000-8000-000000000000";
        let archive = "cccccccc-0000-4000-8000-000000000000";
        let meetings_ds = "dddddddd-0000-4000-8000-000000000000";
        let old_ds = "eeeeeeee-0000-4000-8000-000000000000";
        let ds = |id: &str, name: &str, page: &str, props: Value| {
            json!({
                "object": "data_source", "id": id, "title": [{ "plain_text": name }],
                "parent": { "type": "database_id", "database_id": id },
                "database_parent": { "type": "page_id", "page_id": page },
                "properties": props
            })
        };
        let task_props = |relation: Option<&str>| {
            let mut p = json!({
                "Name": { "id": "title", "name": "Name", "type": "title", "title": {} },
                "Status": { "id": "s", "name": "Status", "type": "status", "status": {} },
                "Due": { "id": "d", "name": "Due", "type": "date", "date": {} }
            });
            if let Some(r) = relation {
                p["Project"] = json!({ "id": "r", "name": "Project", "type": "relation",
                    "relation": { "data_source_id": r, "database_id": r } });
            }
            p
        };
        let mut meetings = ds(
            meetings_ds,
            "Meetings",
            diaries,
            json!({
                "Title": { "id": "title", "name": "Title", "type": "title", "title": {} },
                "When": { "id": "w", "name": "When", "type": "date", "date": {} },
                "Attendees": { "id": "a", "name": "Attendees", "type": "people", "people": {} }
            }),
        );
        meetings["database_parent"] = json!({ "type": "block_id", "block_id": toggle });
        Mock::given(method("POST"))
            .and(path("/v1/search"))
            .respond_with(list(json!([
                ds(shared_ds, "Tasks v2", hub, task_props(Some(registry_ds))),
                ds(
                    registry_ds,
                    "Projects",
                    hub,
                    json!({
                        "Name": { "id": "title", "name": "Name", "type": "title", "title": {} }
                    })
                ),
                ds(own_ds, "Tasks", task_list, task_props(None)),
                meetings,
                ds(old_ds, "Unity board", archive, task_props(None)),
            ])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{registry_ds}/query")))
            .respond_with(list(json!([
                page(
                    row_a,
                    "Garden",
                    json!({ "type": "data_source_id", "data_source_id": registry_ds })
                ),
                page(
                    row_b,
                    "Apollo",
                    json!({ "type": "data_source_id", "data_source_id": registry_ds })
                )
            ])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path_regex("/v1/data_sources/.*/query"))
            .respond_with(list(json!([])))
            .mount(&server)
            .await;
        for (id, title, parent) in [
            (
                hub,
                "Task Manager",
                json!({ "type": "workspace", "workspace": true }),
            ),
            (
                task_list,
                "Apollo Task List",
                json!({ "type": "page_id", "page_id": project }),
            ),
            (
                project,
                "Apollo",
                json!({ "type": "workspace", "workspace": true }),
            ),
            (
                vopus,
                "VOPUS HOME",
                json!({ "type": "workspace", "workspace": true }),
            ),
            (
                diaries,
                "Research diaries",
                json!({ "type": "page_id", "page_id": vopus }),
            ),
            (
                archive,
                "Archive",
                json!({ "type": "page_id", "page_id": vopus }),
            ),
        ] {
            Mock::given(method("GET"))
                .and(path(format!("/v1/pages/{id}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(page(id, title, parent)))
                .mount(&server)
                .await;
        }

        Mock::given(method("GET"))
            .and(path(format!("/v1/blocks/{toggle}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "block", "id": toggle, "type": "toggle", "has_children": true,
                "parent": { "type": "page_id", "page_id": diaries }, "toggle": {}
            })))
            .mount(&server)
            .await;

        let client = client(&server);
        let opts = ClassifyOptions::default();
        let d = Discoverer {
            client: &client,
            opts: &opts,
        }
        .discover(&[])
        .await
        .unwrap();
        let kind_of = |id: &str| {
            d.containers()
                .find(|c| c.data_source_id == id)
                .unwrap()
                .classification
                .kind
        };
        assert_eq!(kind_of(registry_ds), ContainerKind::Projects);
        assert_eq!(kind_of(shared_ds), ContainerKind::Tasks);
        assert_eq!(kind_of(meetings_ds), ContainerKind::Calendar);
        assert_eq!(kind_of(old_ds), ContainerKind::Other);

        let projects = d.to_projects("personal");
        let names: Vec<_> = projects
            .iter()
            .map(|p| (p.id.as_str(), p.task_containers.len()))
            .collect();
        // "Task Manager" only holds the shared database, so it is not a
        // project. The page "Apollo" and the registry row "Apollo" merge:
        // own task list first, then the shared one; the row is the page,
        // since relations point at it. "VOPUS HOME" gets the calendar from
        // two levels down, its archived board is left out, and "home" is
        // dropped from its id.
        assert_eq!(names, [("apollo", 2), ("vopus", 0), ("garden", 1)]);
        assert_eq!(projects[0].task_containers[0].container_id, own_ds);
        assert_eq!(projects[0].task_containers[1].container_id, shared_ds);
        assert_eq!(projects[0].page.as_ref().unwrap().external_id, row_b);
        assert_eq!(projects[1].calendar_containers[0].container_id, meetings_ds);
        assert_eq!(projects[2].page.as_ref().unwrap().external_id, row_a);
    }
}
