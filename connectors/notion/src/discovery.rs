//! Project discovery: project pages → child databases → data sources,
//! classified as task or calendar containers.
//!
//! With `project_roots`, every child page of a root is a project, and the
//! databases found under it (also inside columns, toggles and other
//! container blocks, but not inside sub-pages) are its containers. Without
//! roots, a search lists every data source shared with the integration, and
//! the page that holds a data source's database is taken as its project.
//!
//! Classification is a score over the schema, the name and a few sample
//! rows; [`ClassifyOptions`] can add keywords or pin a data source's kind.

use std::collections::BTreeMap;

use lifehub_core::Result;
use lifehub_core::model::{ContainerRef, Project, SourceRef};
use serde::{Deserialize, Serialize};

use crate::api::{Block, DataSource, Page, Parent, PropertyKind, PropertyValue, SearchResult};
use crate::client::{CONNECTOR_ID, NotionClient, NotionError, Query};
use crate::schema::{Schema, normalize_id};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerKind {
    Tasks,
    Calendar,
    /// Neither; listed by the dev CLI but not attached to the project.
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
    /// Rows sampled to see whether dates carry times or ranges (0 = none).
    pub sample_rows: u32,
    /// How deep to look for databases inside container blocks of a project page.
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
            sample_rows: 10,
            max_block_depth: 3,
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
    let has_checkbox = has(|k| matches!(k, PropertyKind::Checkbox));
    if has_date && (has_status || has_checkbox) {
        tasks += 3;
        reasons.push("date plus status/checkbox".to_owned());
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

    let dates: Vec<_> = samples
        .iter()
        .flat_map(|p| p.properties.values())
        .filter_map(|v| match v {
            PropertyValue::Date(Some(d)) => Some(d),
            _ => None,
        })
        .collect();
    if dates.iter().any(|d| d.is_range() || d.has_time()) {
        cal += 3;
        reasons.push("sample dates have times or ranges".to_owned());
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

pub struct Discoverer<'a> {
    pub client: &'a NotionClient,
    pub opts: &'a ClassifyOptions,
}

impl Discoverer<'_> {
    pub async fn discover(&self, roots: &[String]) -> Result<Discovery> {
        if roots.is_empty() {
            self.discover_by_search().await
        } else {
            self.discover_from_roots(roots).await
        }
    }

    async fn discover_from_roots(&self, roots: &[String]) -> Result<Discovery> {
        let mut out = Discovery::default();
        for root in roots {
            let root = normalize_id(root);
            for block in self.client.block_children_all(&root).await? {
                match block.kind.as_str() {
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

    /// Database ids under a page, descending into container blocks but not
    /// into sub-pages.
    async fn databases_under(&self, block_id: &str, depth: u32) -> Result<Vec<String>> {
        let mut out = Vec::new();
        let mut stack: Vec<(String, u32)> = vec![(block_id.to_owned(), depth)];
        while let Some((id, depth)) = stack.pop() {
            let children: Vec<Block> = self.client.block_children_all(&id).await?;
            for b in children {
                match b.kind.as_str() {
                    "child_database" => out.push(b.id.clone()),
                    "child_page" => {}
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

    async fn discover_by_search(&self) -> Result<Discovery> {
        let mut out = Discovery::default();
        let mut by_page: BTreeMap<String, Vec<DiscoveredContainer>> = BTreeMap::new();
        for r in self.client.search_all(None, Some("data_source")).await? {
            let SearchResult::DataSource(ds) = r else {
                continue;
            };
            if ds.in_trash {
                continue;
            }
            let c = self.classify_data_source(&ds).await?;
            match ds.database_parent.as_ref().and_then(Parent::page_id) {
                Some(page) => by_page.entry(normalize_id(page)).or_default().push(c),
                None => out.unattached.push(c),
            }
        }
        for (page_id, containers) in by_page {
            let page = self.client.retrieve_page(&page_id).await?;
            out.projects.push(DiscoveredProject {
                title: page.title(),
                url: page.url.clone(),
                page_id,
                root: None,
                containers,
            });
        }
        Ok(out)
    }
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
        let mut used: Vec<String> = Vec::new();
        let mut out = Vec::new();
        for p in &self.projects {
            let of = |k: ContainerKind| {
                p.containers
                    .iter()
                    .filter(|c| c.classification.kind == k)
                    .map(|c| container(&c.data_source_id))
                    .collect::<Vec<_>>()
            };
            let (tasks, calendars) = (of(ContainerKind::Tasks), of(ContainerKind::Calendar));
            if tasks.is_empty() && calendars.is_empty() {
                continue;
            }
            let mut id = slugify(&p.title);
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
                    external_id: p.page_id.clone(),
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
    use wiremock::matchers::{method, path};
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
                block("eeeeeeee-0000-4000-8000-000000000000", "child_page", "Sub page", true)
            ])),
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
        assert_eq!(d.skipped, ["dddddddd-0000-4000-8000-000000000000"]);

        let projects = d.to_projects("work");
        assert_eq!(projects[0].id, "apollo");
        assert_eq!(projects[0].task_containers[0].container_id, ds);
        assert_eq!(projects[0].page.as_ref().unwrap().external_id, proj);
    }
}
