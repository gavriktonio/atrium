//! [`NotionConnector`]: the lifehub connector traits on top of the client,
//! the mapping engine and discovery.
//!
//! Writes are only ever issued by the hub's outbox, which also writes the
//! audit log; this type does not retry on its own beyond the client's
//! rate-limit handling.
//!
//! ## Idempotent `create_task`
//! The outbox passes the same idempotency key on every retry. Before
//! creating, the connector looks for a page that already carries the key:
//! 1. If the data source has a rich-text key property (configured with
//!    [`NotionOptions::idempotency_property`], or named `lifehub_id` /
//!    `lifehub key`), the key is written there and found with an exact
//!    filter. The property can be hidden in every Notion view.
//! 2. Otherwise the key is written as the last paragraph of the page body
//!    (`lifehub-key: <key>`, in grey), and candidates are pages with the same
//!    title created within [`NotionOptions::dedupe_window_days`]; their
//!    bodies are searched for the marker.
//!
//! Notion's query index can lag a write by a few seconds, so a retry fired
//! immediately after a timed-out create may still miss the first page. The
//! outbox's backoff (seconds to minutes) covers that window.
//!
//! ## Incremental sync
//! The cursor is the newest `last_edited_time` seen (RFC 3339). Each poll
//! asks for pages edited on or after `cursor - sync_overlap_secs`, so pages
//! seen before can come back; upserts must be idempotent. Pages moved to
//! the trash are reported in `removed` when they show up; pages deleted
//! for good never show up again, so the hub should reconcile with a
//! periodic full sync (`cursor = None`).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use lifehub_core::config::{NotionAccount, secret};
use lifehub_core::connector::{
    Capability, Connector, Cursor, Manifest, ProjectDiscovery, TaskChanges, TaskPatch, TaskQuery,
    TaskSink, TaskSource,
};
use lifehub_core::mapping::Mapping;
use lifehub_core::model::{ContainerRef, Project, SourceRef, Task, TaskDraft, TaskStatus};
use lifehub_core::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::{Page, PropertyKind, PropertySchema, write};
use crate::client::{CONNECTOR_ID, NotionClient, Query};
use crate::discovery::{ClassifyOptions, Discoverer, Discovery};
use crate::engine::{Directory, TaskMapper};
use crate::schema::{Schema, normalize_id};

/// Property names (lower-case) used for the idempotency key when
/// [`NotionOptions::idempotency_property`] is not set.
pub const DEFAULT_KEY_PROPERTIES: &[&str] =
    &["lifehub_id", "lifehub id", "lifehub key", "lifehub_key"];

/// Connector settings beyond the accounts in the hub config.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotionOptions {
    pub classify: ClassifyOptions,
    /// Rich-text property that stores lifehub's idempotency key.
    pub idempotency_property: Option<String>,
    /// Overlap when polling by `last_edited_time`, to cover index lag.
    pub sync_overlap_secs: i64,
    /// How far back to look for a duplicate marked in the page body.
    pub dedupe_window_days: i64,
}

impl Default for NotionOptions {
    fn default() -> Self {
        Self {
            classify: ClassifyOptions::default(),
            idempotency_property: None,
            sync_overlap_secs: 60,
            dedupe_window_days: 7,
        }
    }
}

struct Account {
    client: NotionClient,
    project_roots: Vec<String>,
}

type Key = (String, String);

pub struct NotionConnector {
    accounts: BTreeMap<String, Account>,
    /// (account, normalised data source id) → mapping.
    mappings: BTreeMap<Key, Mapping>,
    mappers: Mutex<HashMap<Key, Arc<TaskMapper>>>,
    directory: RwLock<Directory>,
    options: NotionOptions,
}

/// Splits `notion:<account>/<id>`.
pub fn parse_source(source: &str) -> Result<(String, String)> {
    let rest = source
        .strip_prefix("notion:")
        .ok_or_else(|| Error::Mapping(format!("source {source:?} is not a notion source")))?;
    let (account, id) = rest
        .split_once('/')
        .filter(|(a, i)| !a.is_empty() && !i.is_empty())
        .ok_or_else(|| Error::Mapping(format!("source {source:?} is not notion:<account>/<id>")))?;
    Ok((account.to_owned(), normalize_id(id)))
}

fn key_of(c: &ContainerRef) -> Key {
    (c.account.clone(), normalize_id(&c.container_id))
}

fn marker(key: &str) -> String {
    format!("lifehub-key: {key}")
}

fn timestamp(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Page body blocks for a new task: the Markdown body as plain paragraphs
/// (split on blank lines) and a source link.
pub fn body_blocks(body: Option<&str>, source_link: Option<&str>) -> Vec<Value> {
    let mut blocks: Vec<Value> = body
        .unwrap_or_default()
        .split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .take(90)
        .map(write::paragraph)
        .collect();
    if let Some(link) = source_link.filter(|l| !l.is_empty()) {
        let linkable = (link.starts_with("https://") || link.starts_with("http://"))
            && link.len() <= write::MAX_TEXT;
        let target = if linkable {
            json!({ "type": "text", "text": { "content": link, "link": { "url": link } } })
        } else {
            json!({ "type": "text", "text": { "content": link.chars().take(write::MAX_TEXT).collect::<String>() } })
        };
        blocks.push(json!({
            "object": "block", "type": "paragraph",
            "paragraph": { "rich_text": [{ "type": "text", "text": { "content": "Source: " } }, target] }
        }));
    }
    blocks
}

impl NotionConnector {
    pub fn new(options: NotionOptions) -> Self {
        Self {
            accounts: BTreeMap::new(),
            mappings: BTreeMap::new(),
            mappers: Mutex::new(HashMap::new()),
            directory: RwLock::new(Directory::default()),
            options,
        }
    }

    /// Builds a connector from the hub config, reading each token from the
    /// environment variable named by `token_env`.
    pub fn from_config(accounts: &[NotionAccount], options: NotionOptions) -> Result<Self> {
        let mut c = Self::new(options);
        for a in accounts {
            c.add_account(
                &a.id,
                NotionClient::new(secret(&a.token_env)?),
                a.project_roots.clone(),
            );
        }
        Ok(c)
    }

    pub fn add_account(&mut self, id: &str, client: NotionClient, project_roots: Vec<String>) {
        self.accounts.insert(
            id.to_owned(),
            Account {
                client,
                project_roots,
            },
        );
    }

    pub fn add_mapping(&mut self, mapping: Mapping) -> Result<()> {
        let (account, id) = parse_source(&mapping.source)?;
        if !self.accounts.contains_key(&account) {
            return Err(Error::Mapping(format!(
                "mapping {:?} names unknown account {account:?}",
                mapping.source
            )));
        }
        self.mappings.insert((account, id), mapping);
        Ok(())
    }

    /// Loads every `*.yaml` mapping in `dir` whose source is a configured
    /// Notion account. Returns how many were loaded.
    pub fn load_mappings_dir(&mut self, dir: &Path) -> Result<usize> {
        let entries =
            std::fs::read_dir(dir).map_err(|e| Error::Config(format!("{}: {e}", dir.display())))?;
        let mut paths: Vec<_> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "yaml" || x == "yml"))
            .collect();
        paths.sort();
        let mut n = 0;
        for path in paths {
            let text = std::fs::read_to_string(&path)
                .map_err(|e| Error::Config(format!("{}: {e}", path.display())))?;
            let m = Mapping::from_yaml(&text)
                .map_err(|e| Error::Mapping(format!("{}: {e}", path.display())))?;
            match parse_source(&m.source) {
                Ok((account, _)) if self.accounts.contains_key(&account) => {
                    self.add_mapping(m)?;
                    n += 1;
                }
                _ => {}
            }
        }
        Ok(n)
    }

    /// People and projects used to resolve assignees and relations.
    pub fn set_directory(&self, dir: Directory) {
        *self.directory.write().expect("directory lock") = dir;
    }

    fn directory(&self) -> Directory {
        self.directory.read().expect("directory lock").clone()
    }

    pub fn client(&self, account: &str) -> Result<&NotionClient> {
        self.accounts
            .get(account)
            .map(|a| &a.client)
            .ok_or_else(|| Error::Config(format!("unknown notion account {account:?}")))
    }

    pub fn container(&self, account: &str, data_source_id: &str) -> ContainerRef {
        ContainerRef {
            connector: CONNECTOR_ID.to_owned(),
            account: account.to_owned(),
            container_id: normalize_id(data_source_id),
        }
    }

    /// Drops the cached schema of a container, e.g. after a schema change.
    pub fn invalidate_schema(&self, container: &ContainerRef) {
        self.mappers
            .lock()
            .expect("mapper cache")
            .remove(&key_of(container));
    }

    /// The mapping engine for a container; fetches and caches its schema.
    pub async fn mapper(&self, container: &ContainerRef) -> Result<Arc<TaskMapper>> {
        if container.connector != CONNECTOR_ID {
            return Err(Error::Mapping(format!(
                "{container:?} is not a notion container"
            )));
        }
        let key = key_of(container);
        if let Some(m) = self.mappers.lock().expect("mapper cache").get(&key) {
            return Ok(m.clone());
        }
        let mapping = self
            .mappings
            .get(&key)
            .ok_or_else(|| Error::Mapping(format!("no mapping for notion:{}/{}", key.0, key.1)))?;
        let ds = self.client(&key.0)?.retrieve_data_source(&key.1).await?;
        let canonical = self.container(&key.0, &key.1);
        let mapper = TaskMapper::new(canonical, mapping, Schema::from_data_source(&ds))?;
        for w in mapper.warnings() {
            tracing::warn!(source = %mapping.source, "mapping: {w}");
        }
        let mapper = Arc::new(mapper);
        self.mappers
            .lock()
            .expect("mapper cache")
            .insert(key, mapper.clone());
        Ok(mapper)
    }

    pub async fn discover(&self, account: &str) -> Result<Discovery> {
        let a = self
            .accounts
            .get(account)
            .ok_or_else(|| Error::Config(format!("unknown notion account {account:?}")))?;
        Discoverer {
            client: &a.client,
            opts: &self.options.classify,
        }
        .discover(&a.project_roots)
        .await
    }

    fn key_property<'a>(&self, schema: &'a Schema) -> Option<&'a PropertySchema> {
        let is_text = |p: &&PropertySchema| matches!(p.kind, PropertyKind::RichText);
        match &self.options.idempotency_property {
            Some(name) => schema.get(name).filter(is_text),
            None => schema
                .properties
                .iter()
                .filter(is_text)
                .find(|p| DEFAULT_KEY_PROPERTIES.contains(&p.name.to_lowercase().as_str())),
        }
    }

    async fn find_existing(
        &self,
        client: &NotionClient,
        mapper: &TaskMapper,
        title: &str,
        key: &str,
    ) -> Result<Option<Page>> {
        let schema = mapper.schema();
        let ds = &schema.data_source_id;
        if let Some(prop) = self.key_property(schema) {
            let q = Query {
                filter: Some(json!({ "property": prop.name, "rich_text": { "equals": key } })),
                page_size: Some(1),
                ..Query::default()
            };
            return Ok(client
                .query_data_source(ds, &q, None)
                .await?
                .results
                .into_iter()
                .next());
        }
        let Some(title_prop) = schema.title_property() else {
            return Ok(None);
        };
        let since = Utc::now() - ChronoDuration::days(self.options.dedupe_window_days);
        let q = Query {
            filter: Some(json!({ "and": [
                { "property": title_prop.name, "title": { "equals": title } },
                { "timestamp": "created_time", "created_time": { "on_or_after": timestamp(since) } }
            ] })),
            page_size: Some(10),
            ..Query::default()
        };
        let needle = marker(key);
        for page in client.query_data_source(ds, &q, None).await?.results {
            let blocks = client.block_children_all(&page.id).await?;
            if blocks.iter().any(|b| b.text().contains(&needle)) {
                return Ok(Some(page));
            }
        }
        Ok(None)
    }

    fn mapped_containers(&self) -> Vec<ContainerRef> {
        self.mappings
            .keys()
            .map(|(a, id)| self.container(a, id))
            .collect()
    }
}

impl Connector for NotionConnector {
    fn manifest(&self) -> Manifest {
        Manifest {
            id: CONNECTOR_ID.to_owned(),
            name: "Notion".to_owned(),
            capabilities: vec![
                Capability::TasksRead,
                Capability::TasksWrite,
                Capability::ProjectsDiscover,
            ],
        }
    }
}

#[async_trait]
impl TaskSource for NotionConnector {
    async fn task_containers(&self) -> Result<Vec<ContainerRef>> {
        Ok(self.mapped_containers())
    }

    async fn list_tasks(&self, query: &TaskQuery) -> Result<Vec<Task>> {
        let containers = if query.containers.is_empty() {
            self.mapped_containers()
        } else {
            query.containers.clone()
        };
        let dir = self.directory();
        let mut out = Vec::new();
        for c in &containers {
            let mapper = self.mapper(c).await?;
            let q = Query {
                filter: query
                    .due_on_or_before
                    .and_then(|d| mapper.due_on_or_before_filter(d)),
                ..Query::default()
            };
            let pages = self
                .client(&c.account)?
                .query_data_source_all(&mapper.schema().data_source_id, &q)
                .await?;
            for page in pages.iter().filter(|p| !p.is_trashed()) {
                let t = mapper.to_task(page, &dir)?;
                if let Some(limit) = query.due_on_or_before
                    && !t.due.is_some_and(|d| d <= limit)
                {
                    continue;
                }
                if !query.include_done
                    && matches!(t.status, Some(TaskStatus::Done | TaskStatus::Cancelled))
                {
                    continue;
                }
                out.push(t);
            }
        }
        out.sort_by(|a, b| {
            (a.due.is_none(), a.due, &a.title).cmp(&(b.due.is_none(), b.due, &b.title))
        });
        Ok(out)
    }

    async fn task_changes(
        &self,
        container: &ContainerRef,
        cursor: Option<&Cursor>,
    ) -> Result<TaskChanges> {
        let since = cursor
            .map(|c| {
                DateTime::parse_from_rfc3339(c)
                    .map(|t| t.with_timezone(&Utc))
                    .map_err(|e| Error::connector(CONNECTOR_ID, format!("bad cursor {c:?}: {e}")))
            })
            .transpose()?;
        let mapper = self.mapper(container).await?;
        let q = Query {
            filter: since.map(|t| {
                let from = t - ChronoDuration::seconds(self.options.sync_overlap_secs);
                json!({ "timestamp": "last_edited_time", "last_edited_time": { "on_or_after": timestamp(from) } })
            }),
            sorts: vec![json!({ "timestamp": "last_edited_time", "direction": "ascending" })],
            page_size: Some(100),
        };
        let pages = self
            .client(&container.account)?
            .query_data_source_all(&mapper.schema().data_source_id, &q)
            .await?;
        let dir = self.directory();
        let mut newest = since;
        let mut upserted = Vec::new();
        let mut removed = Vec::new();
        for page in &pages {
            newest = newest.max(Some(page.last_edited_time));
            if page.is_trashed() {
                removed.push(SourceRef {
                    container: mapper.container().clone(),
                    external_id: normalize_id(&page.id),
                });
            } else {
                upserted.push(mapper.to_task(page, &dir)?);
            }
        }
        Ok(TaskChanges {
            upserted,
            removed,
            cursor: timestamp(newest.unwrap_or(DateTime::UNIX_EPOCH)),
        })
    }
}

#[async_trait]
impl TaskSink for NotionConnector {
    async fn create_task(&self, draft: &TaskDraft, idempotency_key: &str) -> Result<Task> {
        let target = draft
            .target
            .as_ref()
            .ok_or_else(|| Error::Mapping("draft.target must be set".into()))?;
        let mapper = self.mapper(target).await?;
        let client = self.client(&target.account)?;
        let dir = self.directory();
        if let Some(page) = self
            .find_existing(client, &mapper, &draft.title, idempotency_key)
            .await?
        {
            tracing::info!(page = %page.id, "create_task: found page for idempotency key, not creating");
            return mapper.to_task(&page, &dir);
        }
        let mut props = mapper.draft_properties(draft, &dir)?;
        let mut children = body_blocks(draft.body.as_deref(), draft.source_link.as_deref());
        match self.key_property(mapper.schema()) {
            Some(p) => {
                props.insert(
                    p.name.clone(),
                    json!({ "rich_text": write::rich_text(idempotency_key) }),
                );
            }
            None => children.push(json!({
                "object": "block", "type": "paragraph",
                "paragraph": { "rich_text": [{
                    "type": "text", "text": { "content": marker(idempotency_key) },
                    "annotations": { "color": "gray" }
                }] }
            })),
        }
        let mut body = json!({
            "parent": { "type": "data_source_id", "data_source_id": mapper.schema().data_source_id },
            "properties": props,
        });
        if !children.is_empty() {
            body["children"] = Value::Array(children);
        }
        let page = client.create_page(&body).await?;
        mapper.to_task(&page, &dir)
    }

    async fn update_task(&self, task: &SourceRef, patch: &TaskPatch) -> Result<Task> {
        let mapper = self.mapper(&task.container).await?;
        let client = self.client(&task.container.account)?;
        let props = mapper.patch_properties(patch)?;
        let page = if props.is_empty() {
            client.retrieve_page(&task.external_id).await?
        } else {
            client
                .update_page(&task.external_id, &json!({ "properties": props }))
                .await?
        };
        mapper.to_task(&page, &self.directory())
    }
}

#[async_trait]
impl ProjectDiscovery for NotionConnector {
    async fn discover_projects(&self) -> Result<Vec<Project>> {
        let mut out = Vec::new();
        for account in self.accounts.keys() {
            out.extend(self.discover(account).await?.to_projects(account));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::ClientOptions;
    use chrono::NaiveDate;
    use std::time::Duration;
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    const DS: &str = "d5000000-0000-4000-8000-000000000001";

    fn ds_json(with_key: bool) -> Value {
        let mut v: Value =
            serde_json::from_str(include_str!("../tests/fixtures/data_source_tasks.json")).unwrap();
        if !with_key {
            v["properties"]
                .as_object_mut()
                .unwrap()
                .remove("lifehub_id");
        }
        v
    }

    fn page_json(id: &str, edited: &str) -> Value {
        let mut p: Value =
            serde_json::from_str(include_str!("../tests/fixtures/page_task.json")).unwrap();
        p["id"] = id.into();
        p["last_edited_time"] = edited.into();
        p
    }

    fn list(results: Value) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "results": results, "next_cursor": null, "has_more": false
        }))
    }

    async fn setup(with_key: bool) -> (MockServer, NotionConnector) {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/data_sources/{DS}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(ds_json(with_key)))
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
        let mut c = NotionConnector::new(NotionOptions::default());
        c.add_account("work", client, vec![]);
        c.add_mapping(
            Mapping::from_yaml(include_str!("../tests/fixtures/mapping_tasks.yaml")).unwrap(),
        )
        .unwrap();
        (server, c)
    }

    fn draft(c: &NotionConnector) -> TaskDraft {
        TaskDraft {
            title: "Write quarterly report".into(),
            target: Some(c.container("work", DS)),
            priority: Some(lifehub_core::model::Priority::High),
            body: Some("Captured text.\n\nSecond paragraph.".into()),
            source_link: Some("https://example.com/thread/1".into()),
            ..TaskDraft::default()
        }
    }

    #[test]
    fn parses_sources() {
        assert_eq!(
            parse_source("notion:work/D5000000000040008000000000000001").unwrap(),
            ("work".to_owned(), DS.to_owned())
        );
        assert!(parse_source("gcal:work/x").is_err());
        assert!(parse_source("notion:work").is_err());
    }

    #[tokio::test]
    async fn create_task_writes_key_property_and_is_idempotent() {
        let (server, c) = setup(true).await;
        let query = format!("/v1/data_sources/{DS}/query");
        // First attempt: nothing carries the key yet.
        Mock::given(method("POST"))
            .and(path(&query))
            .and(body_partial_json(
                json!({ "filter": { "property": "lifehub_id", "rich_text": { "equals": "k-1" } } }),
            ))
            .respond_with(list(json!([])))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/pages"))
            .and(body_partial_json(json!({
                "parent": { "type": "data_source_id", "data_source_id": DS },
                "properties": {
                    "Name": { "title": [{ "text": { "content": "Write quarterly report" } }] },
                    "Prio": { "select": { "name": "P1" } },
                    "lifehub_id": { "rich_text": [{ "text": { "content": "k-1" } }] }
                }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(page_json(
                "c0000000-0000-4000-8000-000000000001",
                "2026-11-08T10:00:00.000Z",
            )))
            .expect(1)
            .mount(&server)
            .await;
        let t = c.create_task(&draft(&c), "k-1").await.unwrap();
        assert_eq!(t.title, "Write quarterly report");

        // Retry: the key is found, nothing is created.
        Mock::given(method("POST"))
            .and(path(&query))
            .respond_with(list(json!([page_json(
                "c0000000-0000-4000-8000-000000000001",
                "2026-11-08T10:00:00.000Z"
            )])))
            .mount(&server)
            .await;
        let again = c.create_task(&draft(&c), "k-1").await.unwrap();
        assert_eq!(again.source, t.source);
        let requests = server.received_requests().await.unwrap();
        let creates = requests
            .iter()
            .filter(|r| r.url.path() == "/v1/pages")
            .count();
        assert_eq!(creates, 1);
        let body: Value = requests
            .iter()
            .find(|r| r.url.path() == "/v1/pages")
            .unwrap()
            .body_json()
            .unwrap();
        let children = body["children"].as_array().unwrap();
        assert_eq!(children.len(), 3, "two paragraphs and the source link");
    }

    #[tokio::test]
    async fn create_task_falls_back_to_body_marker() {
        let (server, c) = setup(false).await;
        let existing = "c0000000-0000-4000-8000-0000000000e1";
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .and(body_partial_json(json!({ "filter": { "and": [{ "property": "Name", "title": { "equals": "Write quarterly report" } }] } })))
            .respond_with(list(json!([
                page_json("c0000000-0000-4000-8000-0000000000e0", "2026-11-08T10:00:00.000Z"),
                page_json(existing, "2026-11-08T10:00:00.000Z")
            ])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(
                "/v1/blocks/c0000000-0000-4000-8000-0000000000e0/children",
            ))
            .respond_with(list(
                json!([{ "object": "block", "id": "b1", "type": "paragraph", "has_children": false,
                "paragraph": { "rich_text": [{ "plain_text": "lifehub-key: other" }] } }]),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/blocks/{existing}/children")))
            .respond_with(list(
                json!([{ "object": "block", "id": "b2", "type": "paragraph", "has_children": false,
                "paragraph": { "rich_text": [{ "plain_text": "lifehub-key: k-2" }] } }]),
            ))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/pages"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;
        let t = c.create_task(&draft(&c), "k-2").await.unwrap();
        assert_eq!(t.source.external_id, existing);
    }

    #[tokio::test]
    async fn create_task_marks_body_when_no_key_property() {
        let (server, c) = setup(false).await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .respond_with(list(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/pages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(page_json(
                "c0000000-0000-4000-8000-000000000002",
                "2026-11-08T10:00:00.000Z",
            )))
            .mount(&server)
            .await;
        c.create_task(&draft(&c), "k-3").await.unwrap();
        let reqs = server.received_requests().await.unwrap();
        let body: Value = reqs
            .iter()
            .find(|r| r.url.path() == "/v1/pages")
            .unwrap()
            .body_json()
            .unwrap();
        assert!(body["properties"].get("lifehub_id").is_none());
        let last = body["children"].as_array().unwrap().last().unwrap().clone();
        assert_eq!(
            last["paragraph"]["rich_text"][0]["text"]["content"],
            "lifehub-key: k-3"
        );
    }

    #[tokio::test]
    async fn task_changes_uses_cursor_and_reports_trash() {
        let (server, c) = setup(true).await;
        let mut trashed = page_json(
            "c0000000-0000-4000-8000-0000000000f2",
            "2026-11-08T09:05:00.000Z",
        );
        trashed["in_trash"] = true.into();
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .and(body_partial_json(json!({
                "filter": { "timestamp": "last_edited_time", "last_edited_time": { "on_or_after": "2026-11-08T08:59:00.000Z" } },
                "sorts": [{ "timestamp": "last_edited_time", "direction": "ascending" }]
            })))
            .respond_with(list(json!([page_json("c0000000-0000-4000-8000-0000000000f1", "2026-11-08T09:02:00.000Z"), trashed])))
            .expect(1)
            .mount(&server)
            .await;
        let container = c.container("work", DS);
        let changes = c
            .task_changes(&container, Some(&"2026-11-08T09:00:00.000Z".to_owned()))
            .await
            .unwrap();
        assert_eq!(changes.upserted.len(), 1);
        assert_eq!(
            changes.removed[0].external_id,
            "c0000000-0000-4000-8000-0000000000f2"
        );
        assert_eq!(changes.cursor, "2026-11-08T09:05:00.000Z");
        assert!(
            c.task_changes(&container, Some(&"yesterday".to_owned()))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn full_sync_without_cursor_has_no_filter() {
        let (server, c) = setup(true).await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .respond_with(|req: &Request| {
                let body: Value = req.body_json().unwrap();
                assert!(body.get("filter").is_none());
                list(json!([]))
            })
            .mount(&server)
            .await;
        let changes = c
            .task_changes(&c.container("work", DS), None)
            .await
            .unwrap();
        assert!(changes.upserted.is_empty());
        assert_eq!(changes.cursor, "1970-01-01T00:00:00.000Z");
    }

    #[tokio::test]
    async fn list_tasks_filters_due_and_done() {
        let (server, c) = setup(true).await;
        let mut done = page_json(
            "c0000000-0000-4000-8000-0000000000d1",
            "2026-11-08T09:00:00.000Z",
        );
        done["properties"]["Stage"]["status"] = json!({ "name": "Done ✅" });
        let mut later = page_json(
            "c0000000-0000-4000-8000-0000000000d2",
            "2026-11-08T09:00:00.000Z",
        );
        later["properties"]["Deadline"]["date"] = json!({ "start": "2027-01-01" });
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .and(body_partial_json(json!({ "filter": { "property": "Deadline", "date": { "on_or_before": "2026-11-30" } } })))
            .respond_with(list(json!([page_json("c0000000-0000-4000-8000-0000000000d0", "2026-11-08T09:00:00.000Z"), done, later])))
            .mount(&server)
            .await;
        let q = TaskQuery {
            due_on_or_before: NaiveDate::from_ymd_opt(2026, 11, 30),
            ..TaskQuery::default()
        };
        let tasks = c.list_tasks(&q).await.unwrap();
        let ids: Vec<_> = tasks
            .iter()
            .map(|t| t.source.external_id.as_str())
            .collect();
        assert_eq!(ids, ["c0000000-0000-4000-8000-0000000000d0"]);
        assert_eq!(
            c.task_containers().await.unwrap(),
            [c.container("work", DS)]
        );
    }

    #[tokio::test]
    async fn update_task_patches_mapped_properties() {
        let (server, c) = setup(true).await;
        let id = "c0000000-0000-4000-8000-000000000001";
        Mock::given(method("PATCH"))
            .and(path(format!("/v1/pages/{id}")))
            .and(body_partial_json(
                json!({ "properties": { "Stage": { "status": { "name": "Backlog" } } } }),
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(page_json(id, "2026-11-08T10:00:00.000Z")),
            )
            .expect(1)
            .mount(&server)
            .await;
        let task = SourceRef {
            container: c.container("work", DS),
            external_id: id.into(),
        };
        let patch = TaskPatch {
            status: Some(TaskStatus::Todo),
            ..TaskPatch::default()
        };
        c.update_task(&task, &patch).await.unwrap();
    }

    #[tokio::test]
    async fn schema_is_fetched_once() {
        let (server, c) = setup(true).await;
        let container = c.container("work", DS);
        c.mapper(&container).await.unwrap();
        c.mapper(&container).await.unwrap();
        let fetches = server.received_requests().await.unwrap().len();
        assert_eq!(fetches, 1);
        assert!(
            c.mapper(&c.container("work", "d5000000-0000-4000-8000-00000000dead"))
                .await
                .is_err()
        );
    }

    #[test]
    fn body_blocks_handle_links_and_long_text() {
        let blocks = body_blocks(Some(&"x".repeat(2500)), Some("raycast://not-http"));
        assert_eq!(blocks.len(), 2);
        assert_eq!(
            blocks[0]["paragraph"]["rich_text"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert!(
            blocks[1]["paragraph"]["rich_text"][1]["text"]
                .get("link")
                .is_none()
        );
        assert!(body_blocks(None, None).is_empty());
    }
}
