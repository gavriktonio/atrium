//! [`NotionConnector`]: the Atrium connector traits on top of the client,
//! the mapping engine and discovery.
//!
//! Writes are only ever issued by the hub's outbox, which also writes the
//! audit log; this type does not retry on its own beyond the client's
//! rate-limit handling.
//!
//! ## Idempotent `create_task`
//! The outbox passes the same idempotency key on every retry.
//! - Calls with the same key are serialised in-process (per account, data
//!   source and key).
//! - An [`IdempotencyStore`] records the key: `Pending` before the create
//!   is sent, then `Committed` with the page id. A committed key returns
//!   its page without writing.
//! - The key is also written to Notion, so it can be found when the store
//!   has no record (e.g. an in-memory store after a restart). If the data
//!   source has a rich-text key property ([`NotionOptions::idempotency_property`],
//!   or one named `atrium_id` / `atrium key`), the key goes there and is
//!   found with an exact filter. Otherwise it becomes the last paragraph of
//!   the page body (`atrium-key: <key>`), matched exactly. The scan covers
//!   every page created since a pending create started (any title), or
//!   same-title pages from the last [`NotionOptions::dedupe_window_days`]
//!   when there is no record. All result pages are followed.
//! - A create with an ambiguous outcome (timeout, a 5xx after sending, or a
//!   2xx whose body is unusable) is never repeated. If Notion names the
//!   saved page (`additional_data.committed_resource_id`, or the `id` of the
//!   unusable body), the key is committed to it *before* the page is read.
//!   Otherwise the call fails with [`Error::NeedsReconciliation`] and the
//!   key stays `Pending`. Later attempts look for the page (any title, any
//!   age since the attempt) and keep failing with `NeedsReconciliation`
//!   while it is not found: the page may exist but be moved or unshared.
//!   Only [`NotionConnector::resolve_pending`] settles such a key.
//! - **The full guarantee needs a durable [`IdempotencyStore`]** (the hub
//!   provides SQLite). With the in-memory default, a restart loses the
//!   records, and an earlier page is then only found by its key property,
//!   or by its body marker if it still has the draft's title and was created
//!   within [`NotionOptions::dedupe_window_days`].
//!
//! ## Incremental sync
//! See [`TaskSource::task_changes`] on [`NotionConnector`] and
//! [`NotionConnector::reconcile`].

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use atrium_core::config::{NotionAccount, secret};
use atrium_core::connector::{
    BodyEdit, Capability, Connector, Cursor, EventChanges, Manifest, PageBody, ProjectDiscovery,
    TaskChanges, TaskPatch, TaskQuery, TaskSink, TaskSource,
};
use atrium_core::mapping::{Entity, Mapping};
use atrium_core::model::{
    ContainerRef, Event, EventDraft, EventPatch, Project, SourceRef, Task, TaskDraft, TaskStatus,
};
use atrium_core::{Error, Result};
use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::{Page, PropertyKind, PropertySchema, write};
use crate::client::{CONNECTOR_ID, NotionClient, NotionError, Query};
use crate::discovery::{ClassifyOptions, Discoverer, Discovery};
use crate::engine::events::EventMapper;
use crate::engine::{Directory, TaskMapper};
use crate::idempotency::{IdempotencyStore, KeyState, MemoryIdempotencyStore, Resolution};
use crate::schema::{Schema, normalize_id};

/// Property names (lower-case) used for the idempotency key when
/// [`NotionOptions::idempotency_property`] is not set. The `lifehub` names
/// are from before the rename to Atrium and still match existing databases.
pub const DEFAULT_KEY_PROPERTIES: &[&str] = &[
    "atrium_id",
    "atrium id",
    "atrium key",
    "atrium_key",
    "lifehub_id",
    "lifehub id",
    "lifehub key",
    "lifehub_key",
];

/// Connector settings beyond the accounts in the hub config.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotionOptions {
    pub classify: ClassifyOptions,
    /// Rich-text property that stores Atrium's idempotency key.
    pub idempotency_property: Option<String>,
    /// Overlap when polling by `last_edited_time`, to cover index lag.
    pub sync_overlap_secs: i64,
    /// How far back to look for a duplicate marked in the page body when
    /// the idempotency store has no record of the key.
    pub dedupe_window_days: i64,
    /// IANA time zone for calendars whose mapping names none (the hub
    /// passes `hub.timezone`). Default UTC.
    pub timezone: Option<String>,
}

impl Default for NotionOptions {
    fn default() -> Self {
        Self {
            classify: ClassifyOptions::default(),
            idempotency_property: None,
            sync_overlap_secs: 60,
            dedupe_window_days: 7,
            timezone: None,
        }
    }
}

struct Account {
    client: NotionClient,
    project_roots: Vec<String>,
    /// Writes (create/update) are refused before any request when false.
    writable: bool,
    /// Project names that replace page titles, by normalised page id.
    project_names: BTreeMap<String, String>,
}

type Key = (String, String);

/// A page to create, for [`NotionConnector::create_page_locked`].
struct NewPage<'a> {
    schema: &'a Schema,
    title: &'a str,
    properties: &'a (dyn Fn() -> Result<serde_json::Map<String, Value>> + Send + Sync),
    children: Vec<Value>,
}

pub struct NotionConnector {
    accounts: BTreeMap<String, Account>,
    /// (account, normalised data source id) → mapping.
    mappings: BTreeMap<Key, Mapping>,
    mappers: Mutex<HashMap<Key, Arc<TaskMapper>>>,
    event_mappers: Mutex<HashMap<Key, Arc<EventMapper>>>,
    /// Calendar → the series database its entries can link to (ADR 0039).
    series_links: BTreeMap<Key, String>,
    directory: RwLock<Directory>,
    options: NotionOptions,
    store: Arc<dyn IdempotencyStore>,
    key_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

/// What [`NotionConnector::check_pages`] found for one page id.
#[derive(Debug, Clone)]
pub enum PageCheck {
    /// The page is in this data source.
    Live(Box<Task>),
    /// The page is in the trash.
    Trashed,
    /// Deleted, or no longer shared with the integration.
    Gone,
    /// The page now belongs to another data source (or is not in one).
    Moved { data_source_id: Option<String> },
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

/// Reads and parses every `*.yaml` mapping in `dir`, in name order. Fails
/// on the first file that cannot be read or parsed, as the hub's startup
/// does, so `--check-config` can catch it first.
pub fn read_mappings_dir(dir: &Path) -> Result<Vec<Mapping>> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| Error::Config(format!("{}: {e}", dir.display())))?;
    let mut paths: Vec<_> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "yaml" || x == "yml"))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let text = std::fs::read_to_string(&path)
                .map_err(|e| Error::Config(format!("{}: {e}", path.display())))?;
            Mapping::from_yaml(&text)
                .map_err(|e| Error::Mapping(format!("{}: {e}", path.display())))
        })
        .collect()
}

fn key_of(c: &ContainerRef) -> Key {
    (c.account.clone(), normalize_id(&c.container_id))
}

fn marker(key: &str) -> String {
    format!("atrium-key: {key}")
}

/// The marker written before the rename to Atrium; still matched.
fn legacy_marker(key: &str) -> String {
    format!("lifehub-key: {key}")
}

/// Store key: `notion:<account>/<data_source_id>/<idempotency key>`.
fn scoped_key(target: &ContainerRef, key: &str) -> String {
    format!(
        "{CONNECTOR_ID}:{}/{}/{key}",
        target.account,
        normalize_id(&target.container_id)
    )
}

/// The marker paragraph carries the key and nothing else.
fn is_marker_block(block: &crate::api::Block, key: &str) -> bool {
    let text = block.text();
    let text = text.trim();
    block.kind == "paragraph" && (text == marker(key) || text == legacy_marker(key))
}

fn timestamp(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Page body blocks for a new page: the Markdown body ([`crate::body`])
/// and a source link.
pub fn body_blocks(body: Option<&str>, source_link: Option<&str>) -> Vec<Value> {
    let nodes = crate::body::limit_depth(
        crate::body::parse(body.unwrap_or_default()),
        crate::body::MAX_DEPTH,
    );
    let mut blocks: Vec<Value> = nodes.iter().take(90).map(crate::body::block_json).collect();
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
            event_mappers: Mutex::new(HashMap::new()),
            series_links: BTreeMap::new(),
            directory: RwLock::new(Directory::default()),
            options,
            store: Arc::new(MemoryIdempotencyStore::default()),
            key_locks: Mutex::new(HashMap::new()),
        }
    }

    /// Uses `store` for idempotency records (the hub passes a durable one).
    pub fn with_idempotency_store(mut self, store: Arc<dyn IdempotencyStore>) -> Self {
        self.store = store;
        self
    }

    /// Builds a connector from the hub config, reading each token from the
    /// environment variable named by `token_env`.
    pub fn from_config(accounts: &[NotionAccount], options: NotionOptions) -> Result<Self> {
        let mut c = Self::new(options);
        for a in accounts {
            if c.accounts.contains_key(&a.id) {
                return Err(Error::Config(format!(
                    "duplicate notion account {:?}",
                    a.id
                )));
            }
            c.add_account_with(
                &a.id,
                NotionClient::new(secret(&a.token_env)?),
                a.project_roots.clone(),
                a.writable,
            );
            c.set_project_names(&a.id, &a.project_names);
        }
        Ok(c)
    }

    /// Adds a writable account (tools and tests). The hub uses
    /// [`Self::from_config`], which honours each account's `writable` flag.
    pub fn add_account(&mut self, id: &str, client: NotionClient, project_roots: Vec<String>) {
        self.add_account_with(id, client, project_roots, true);
    }

    pub fn add_account_with(
        &mut self,
        id: &str,
        client: NotionClient,
        project_roots: Vec<String>,
        writable: bool,
    ) {
        // Read-only accounts get a client that refuses every write request
        // itself, so even direct `client()` users cannot write.
        let client = if writable {
            client
        } else {
            client.into_read_only()
        };
        self.accounts.insert(
            id.to_owned(),
            Account {
                client,
                project_roots,
                writable,
                project_names: BTreeMap::new(),
            },
        );
    }

    /// Names `account`'s projects by page id instead of by their pages'
    /// titles (`project_names` in the config). Blank names are ignored.
    pub fn set_project_names(&mut self, account: &str, names: &BTreeMap<String, String>) {
        if let Some(a) = self.accounts.get_mut(account) {
            a.project_names = names
                .iter()
                .filter(|(_, name)| !name.trim().is_empty())
                .map(|(page, name)| (normalize_id(page), name.trim().to_owned()))
                .collect();
        }
    }

    /// Fails unless writes to `account` are allowed.
    fn ensure_writable(&self, account: &str) -> Result<()> {
        let a = self
            .accounts
            .get(account)
            .ok_or_else(|| Error::Config(format!("unknown notion account {account:?}")))?;
        if a.writable {
            Ok(())
        } else {
            Err(Error::Config(format!(
                "notion account {account:?} is read-only"
            )))
        }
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
        let mut n = 0;
        for m in read_mappings_dir(dir)? {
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

    /// Entries of `calendar` link to their series in the database
    /// `series_data_source` through the calendar's relation to it.
    pub fn link_series(&mut self, calendar: &ContainerRef, series_data_source: &str) {
        self.series_links
            .insert(key_of(calendar), normalize_id(series_data_source));
    }

    /// People and projects used to resolve assignees and relations.
    pub fn set_directory(&self, dir: Directory) {
        *self.directory.write().expect("directory lock") = dir;
    }

    pub fn directory(&self) -> Directory {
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
        let key = key_of(container);
        self.mappers.lock().expect("mapper cache").remove(&key);
        self.event_mappers
            .lock()
            .expect("mapper cache")
            .remove(&key);
    }

    /// The `key_prefix` the container's mapping sets, if any.
    pub fn key_prefix(&self, container: &ContainerRef) -> Option<String> {
        self.mappings
            .get(&key_of(container))
            .and_then(|m| m.key_prefix.clone())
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
            .filter(|m| m.entity == Entity::Tasks)
            .ok_or_else(|| {
                Error::Mapping(format!("no task mapping for notion:{}/{}", key.0, key.1))
            })?;
        let ds = self.client(&key.0)?.retrieve_data_source(&key.1).await?;
        let canonical = self.container(&key.0, &key.1);
        let mut mapper = TaskMapper::new(canonical, mapping, Schema::from_data_source(&ds))?;
        let hidden: Vec<String> = mapper
            .schema()
            .properties
            .iter()
            .filter(|p| {
                self.key_property(mapper.schema())
                    .is_some_and(|k| k.name == p.name)
                    || DEFAULT_KEY_PROPERTIES.contains(&p.name.to_lowercase().as_str())
            })
            .map(|p| p.name.clone())
            .collect();
        mapper.hide(hidden);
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

    /// The mapping engine for a calendar container; fetches and caches its
    /// schema.
    pub async fn event_mapper(&self, container: &ContainerRef) -> Result<Arc<EventMapper>> {
        if container.connector != CONNECTOR_ID {
            return Err(Error::Mapping(format!(
                "{container:?} is not a notion container"
            )));
        }
        let key = key_of(container);
        if let Some(m) = self.event_mappers.lock().expect("mapper cache").get(&key) {
            return Ok(m.clone());
        }
        let mapping = self
            .mappings
            .get(&key)
            .filter(|m| m.entity == Entity::Events)
            .ok_or_else(|| {
                Error::Mapping(format!("no events mapping for notion:{}/{}", key.0, key.1))
            })?;
        let ds = self.client(&key.0)?.retrieve_data_source(&key.1).await?;
        let canonical = self.container(&key.0, &key.1);
        let tz = match &self.options.timezone {
            Some(z) => z
                .parse()
                .map_err(|_| Error::Config(format!("unknown time zone {z:?}")))?,
            None => chrono_tz::UTC,
        };
        let mut mapper = EventMapper::new(canonical, mapping, Schema::from_data_source(&ds), tz)?;
        if let Some(series) = self.series_links.get(&key) {
            mapper.link_series(series);
        }
        for w in mapper.warnings() {
            tracing::warn!(source = %mapping.source, "mapping: {w}");
        }
        let mapper = Arc::new(mapper);
        self.event_mappers
            .lock()
            .expect("mapper cache")
            .insert(key, mapper.clone());
        Ok(mapper)
    }

    /// Whether writes to `account` are allowed by the config.
    pub fn is_writable(&self, account: &str) -> bool {
        self.ensure_writable(account).is_ok()
    }

    pub async fn discover(&self, account: &str) -> Result<Discovery> {
        let a = self
            .accounts
            .get(account)
            .ok_or_else(|| Error::Config(format!("unknown notion account {account:?}")))?;
        let mut discovery = Discoverer {
            client: &a.client,
            opts: &self.options.classify,
        }
        .discover(&a.project_roots)
        .await?;
        discovery.rename_projects(&a.project_names);
        Ok(discovery)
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

    /// Looks in Notion for a page that carries `key`. `pending_since` is
    /// when an earlier create with this key was sent, if one was.
    async fn find_existing(
        &self,
        client: &NotionClient,
        schema: &Schema,
        title: &str,
        key: &str,
        pending_since: Option<DateTime<Utc>>,
    ) -> Result<Option<Page>> {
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
        let filter = match pending_since {
            // Every page created since the earlier attempt, whatever its
            // title is now (created_time is rounded to the minute).
            Some(t) => {
                let since = t - ChronoDuration::minutes(2);
                json!({ "timestamp": "created_time", "created_time": { "on_or_after": timestamp(since) } })
            }
            None => {
                let Some(title_prop) = schema.title_property() else {
                    return Ok(None);
                };
                let since = Utc::now() - ChronoDuration::days(self.options.dedupe_window_days);
                json!({ "and": [
                    { "property": title_prop.name, "title": { "equals": title } },
                    { "timestamp": "created_time", "created_time": { "on_or_after": timestamp(since) } }
                ] })
            }
        };
        let q = Query {
            filter: Some(filter),
            page_size: Some(100),
            ..Query::default()
        };
        for page in client.query_data_source_all(ds, &q).await? {
            let blocks = client.block_children_all(&page.id).await?;
            if blocks.iter().any(|b| is_marker_block(b, key)) {
                return Ok(Some(page));
            }
        }
        Ok(None)
    }

    /// Fetches the full value of properties the page object cut short
    /// (relations with `has_more`, people lists at the 25-entry limit).
    async fn complete(&self, client: &NotionClient, mut page: Page) -> Result<Page> {
        for name in page.truncated.clone() {
            let Some(prop_id) = page.property_ids.get(&name).cloned() else {
                continue;
            };
            let items = client.property_items_all(&page.id, &prop_id).await?;
            let raw = match page.properties.get(&name) {
                Some(crate::api::PropertyValue::Relation { .. }) => json!({
                    "id": prop_id, "type": "relation", "has_more": false,
                    "relation": items.iter().filter_map(|i| i.get("relation").cloned()).collect::<Vec<_>>(),
                }),
                Some(crate::api::PropertyValue::People(_)) => json!({
                    "id": prop_id, "type": "people",
                    "people": items.iter().filter_map(|i| i.get("people").cloned()).collect::<Vec<_>>(),
                }),
                _ => continue,
            };
            page.set_property(&name, raw);
            page.truncated.retain(|n| n != &name);
        }
        Ok(page)
    }

    async fn complete_all(&self, client: &NotionClient, pages: Vec<Page>) -> Result<Vec<Page>> {
        let mut out = Vec::with_capacity(pages.len());
        for p in pages {
            out.push(self.complete(client, p).await?);
        }
        Ok(out)
    }

    fn key_lock(&self, scoped: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.key_locks
            .lock()
            .expect("key locks")
            .entry(scoped.to_owned())
            .or_default()
            .clone()
    }

    fn release_key_lock(&self, scoped: &str, lock: Arc<tokio::sync::Mutex<()>>) {
        let mut locks = self.key_locks.lock().expect("key locks");
        // Only the map and this caller hold it: nobody is waiting.
        if Arc::strong_count(&lock) == 2 {
            locks.remove(scoped);
        }
    }

    /// Settles a key that an ambiguous create left `Pending`. Fails if the
    /// key is not pending.
    pub async fn resolve_pending(
        &self,
        target: &ContainerRef,
        idempotency_key: &str,
        resolution: Resolution,
    ) -> Result<()> {
        let scoped = scoped_key(target, idempotency_key);
        let lock = self.key_lock(&scoped);
        let result = {
            let _guard = lock.lock().await;
            match self.store.get(&scoped).await? {
                Some(KeyState::Pending { .. }) => match resolution {
                    Resolution::Recreate => self.store.remove(&scoped).await,
                    Resolution::Abandon => self.store.put(&scoped, KeyState::Abandoned).await,
                    Resolution::Committed(page_id) => {
                        self.store
                            .put(
                                &scoped,
                                KeyState::Committed {
                                    page_id: normalize_id(&page_id),
                                },
                            )
                            .await
                    }
                },
                other => Err(Error::connector(
                    CONNECTOR_ID,
                    format!("idempotency key {idempotency_key:?} is not pending ({other:?})"),
                )),
            }
        };
        self.release_key_lock(&scoped, lock);
        result
    }

    async fn create_locked(
        &self,
        draft: &TaskDraft,
        target: &ContainerRef,
        key: &str,
        scoped: &str,
    ) -> Result<Task> {
        let mapper = self.mapper(target).await?;
        let dir = self.directory();
        let new = NewPage {
            schema: mapper.schema(),
            title: &draft.title,
            properties: &|| mapper.draft_properties(draft, &dir),
            children: body_blocks(draft.body.as_deref(), draft.source_link.as_deref()),
        };
        let page = self.create_page_locked(target, new, key, scoped).await?;
        mapper.to_task(&page, &dir)
    }

    /// Creates a page once per idempotency key (see the module docs) and
    /// returns it, completed. Properties are only built when a page is
    /// actually created.
    async fn create_page_locked(
        &self,
        target: &ContainerRef,
        new: NewPage<'_>,
        key: &str,
        scoped: &str,
    ) -> Result<Page> {
        let client = self.client(&target.account)?;
        let pending_since = match self.store.get(scoped).await? {
            Some(KeyState::Committed { page_id }) => {
                let page = client.retrieve_page(&page_id).await?;
                return self.complete(client, page).await;
            }
            Some(KeyState::Abandoned) => {
                return Err(Error::connector(
                    CONNECTOR_ID,
                    format!("idempotency key {key:?} was abandoned; nothing is created"),
                ));
            }
            Some(KeyState::Pending { started_at }) => Some(started_at),
            None => None,
        };
        if let Some(page) = self
            .find_existing(client, new.schema, new.title, key, pending_since)
            .await?
        {
            tracing::info!(page = %page.id, "create: found page for idempotency key, not creating");
            self.store
                .put(
                    scoped,
                    KeyState::Committed {
                        page_id: normalize_id(&page.id),
                    },
                )
                .await?;
            return self.complete(client, page).await;
        }
        if let Some(started) = pending_since {
            // Not found does not mean not created: the page may have been
            // moved or unshared. Only resolve_pending may settle this.
            return Err(Error::NeedsReconciliation(format!(
                "create with idempotency key {key:?} sent at {} has an unknown outcome and no page carries the key; settle it with resolve_pending",
                timestamp(started)
            )));
        }

        let mut props = (new.properties)()?;
        let mut children = new.children;
        match self.key_property(new.schema) {
            Some(p) => {
                props.insert(
                    p.name.clone(),
                    json!({ "rich_text": write::rich_text(key) }),
                );
            }
            None => children.push(json!({
                "object": "block", "type": "paragraph",
                "paragraph": { "rich_text": [{
                    "type": "text", "text": { "content": marker(key) },
                    "annotations": { "color": "gray" }
                }] }
            })),
        }
        let mut body = json!({
            "parent": { "type": "data_source_id", "data_source_id": new.schema.data_source_id },
            "properties": props,
        });
        if !children.is_empty() {
            body["children"] = Value::Array(children);
        }

        self.store
            .put(
                scoped,
                KeyState::Pending {
                    started_at: Utc::now(),
                },
            )
            .await?;
        let page = match client.create_page(&body).await {
            Ok(page) => page,
            // Saved, but the response was unusable. Record the page first,
            // so a failed read below cannot lead to a second create.
            Err(e) if e.committed_id().is_some() => {
                let id = normalize_id(e.committed_id().unwrap_or_default());
                self.store
                    .put(
                        scoped,
                        KeyState::Committed {
                            page_id: id.clone(),
                        },
                    )
                    .await?;
                client.retrieve_page(&id).await?
            }
            Err(e) if e.is_ambiguous() => {
                return Err(Error::NeedsReconciliation(format!(
                    "create with idempotency key {key:?} may or may not have been saved: {e}"
                )));
            }
            Err(e) => {
                // Rejected: nothing was created, so the key is free again.
                self.store.remove(scoped).await?;
                return Err(e.into());
            }
        };
        self.store
            .put(
                scoped,
                KeyState::Committed {
                    page_id: normalize_id(&page.id),
                },
            )
            .await?;
        self.complete(client, page).await
    }

    /// Checks known page ids one by one (e.g. pages a full sync no longer
    /// returned): still here, trashed, gone, or moved elsewhere.
    pub async fn check_pages(
        &self,
        container: &ContainerRef,
        ids: &[String],
    ) -> Result<Vec<(String, PageCheck)>> {
        let mapper = self.mapper(container).await?;
        let client = self.client(&container.account)?;
        let dir = self.directory();
        let ds = &mapper.schema().data_source_id;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let check = match client.retrieve_page(id).await {
                Err(NotionError::Api {
                    status: 404 | 403, ..
                }) => PageCheck::Gone,
                Err(e) => return Err(e.into()),
                Ok(page) if page.is_trashed() => PageCheck::Trashed,
                Ok(page) => match page.parent.data_source_id() {
                    Some(parent) if crate::schema::same_id(parent, ds) => {
                        let page = self.complete(client, page).await?;
                        PageCheck::Live(Box::new(mapper.to_task(&page, &dir)?))
                    }
                    other => PageCheck::Moved {
                        data_source_id: other.map(normalize_id),
                    },
                },
            };
            out.push((normalize_id(id), check));
        }
        Ok(out)
    }

    /// Full sync plus a diff against the page ids the caller already knows
    /// for this container. Known pages missing from the full inventory
    /// (deleted, unshared, moved to another data source) are reported in
    /// `removed`, together with trashed pages. Use it periodically next to
    /// incremental `task_changes`, which cannot see disappearances.
    pub async fn reconcile(
        &self,
        container: &ContainerRef,
        known_ids: &[String],
    ) -> Result<TaskChanges> {
        let mut full = self.task_changes(container, None).await?;
        let live: Vec<String> = full
            .upserted
            .iter()
            .map(|t| normalize_id(&t.source.external_id))
            .collect();
        for id in known_ids {
            let id = normalize_id(id);
            let already = full.removed.iter().any(|r| r.external_id == id);
            if !live.contains(&id) && !already {
                full.removed.push(SourceRef {
                    container: self.container(&container.account, &container.container_id),
                    external_id: id,
                });
            }
        }
        Ok(full)
    }

    /// [`TaskSource::task_changes`] one result page (up to 100 Notion pages)
    /// at a time, so a full sync of a large data source never holds all of
    /// it in memory. `on_batch` gets each batch, whose `cursor` is the newest
    /// `last_edited_time` seen so far (pages come oldest edit first, so it
    /// is safe to store after each batch). Returns the final cursor.
    pub async fn task_changes_paged(
        &self,
        container: &ContainerRef,
        cursor: Option<&Cursor>,
        on_batch: &mut (dyn FnMut(TaskChanges) -> Result<()> + Send),
    ) -> Result<Cursor> {
        let mapper = self.mapper(container).await?;
        let dir = self.directory();
        self.pages_since(
            container,
            &mapper.schema().data_source_id,
            cursor,
            &mut |pages, removed, cursor| {
                let upserted = pages
                    .iter()
                    .map(|p| mapper.to_task(p, &dir))
                    .collect::<Result<Vec<_>>>()?;
                on_batch(TaskChanges {
                    upserted,
                    removed,
                    cursor,
                })
            },
        )
        .await
    }

    /// [`Self::task_changes_paged`] for a calendar container. Pages whose
    /// date is empty are not calendar entries and come back in `removed`,
    /// so an entry whose date was cleared leaves the caller's cache.
    pub async fn event_changes_paged(
        &self,
        container: &ContainerRef,
        cursor: Option<&Cursor>,
        on_batch: &mut (dyn FnMut(EventChanges) -> Result<()> + Send),
    ) -> Result<Cursor> {
        let mapper = self.event_mapper(container).await?;
        let dir = self.directory();
        self.pages_since(
            container,
            &mapper.schema().data_source_id,
            cursor,
            &mut |pages, mut removed, cursor| {
                let mut upserted = Vec::with_capacity(pages.len());
                for p in &pages {
                    match mapper.to_event(p, &dir)? {
                        Some(e) => upserted.push(e),
                        None => removed.push(SourceRef {
                            container: mapper.container().clone(),
                            external_id: normalize_id(&p.id),
                        }),
                    }
                }
                on_batch(EventChanges {
                    upserted,
                    removed,
                    cursor,
                })
            },
        )
        .await
    }

    /// Pages of data source `ds` edited since `cursor` (all of them when
    /// None), oldest edit first, one result page at a time: live pages
    /// (completed), trashed ones as refs, and the newest `last_edited_time`
    /// seen so far as the cursor.
    async fn pages_since(
        &self,
        container: &ContainerRef,
        ds: &str,
        cursor: Option<&Cursor>,
        on_batch: &mut (dyn FnMut(Vec<Page>, Vec<SourceRef>, Cursor) -> Result<()> + Send),
    ) -> Result<Cursor> {
        let since = cursor
            .map(|c| {
                DateTime::parse_from_rfc3339(c)
                    .map(|t| t.with_timezone(&Utc))
                    .map_err(|e| Error::connector(CONNECTOR_ID, format!("bad cursor {c:?}: {e}")))
            })
            .transpose()?;
        let q = Query {
            filter: since.map(|t| {
                let from = t - ChronoDuration::seconds(self.options.sync_overlap_secs);
                json!({ "timestamp": "last_edited_time", "last_edited_time": { "on_or_after": timestamp(from) } })
            }),
            sorts: vec![json!({ "timestamp": "last_edited_time", "direction": "ascending" })],
            page_size: Some(100),
            ..Query::default()
        };
        let client = self.client(&container.account)?;
        let canonical = self.container(&container.account, &container.container_id);
        let mut newest = since;
        let mut next: Option<String> = None;
        loop {
            let list = client.query_data_source(ds, &q, next.as_deref()).await?;
            let mut live = Vec::new();
            let mut removed = Vec::new();
            for page in list.results {
                newest = newest.max(Some(page.last_edited_time));
                if page.is_trashed() {
                    removed.push(SourceRef {
                        container: canonical.clone(),
                        external_id: normalize_id(&page.id),
                    });
                } else {
                    live.push(self.complete(client, page).await?);
                }
            }
            on_batch(
                live,
                removed,
                timestamp(newest.unwrap_or(DateTime::UNIX_EPOCH)),
            )?;
            match (list.has_more, list.next_cursor) {
                (true, Some(c)) => next = Some(c),
                _ => return Ok(timestamp(newest.unwrap_or(DateTime::UNIX_EPOCH))),
            }
        }
    }

    /// Calendar containers: every `entity: events` mapping.
    pub fn event_containers(&self) -> Vec<ContainerRef> {
        self.mappings
            .iter()
            .filter(|(_, m)| m.entity == Entity::Events)
            .map(|((a, id), _)| self.container(a, id))
            .collect()
    }

    /// One calendar entry, read from Notion. None when the page is trashed,
    /// gone, in another data source or has no date.
    pub async fn get_event(&self, source: &SourceRef) -> Result<Option<Event>> {
        let mapper = self.event_mapper(&source.container).await?;
        let client = self.client(&source.container.account)?;
        let page = match client.retrieve_page(&source.external_id).await {
            Err(NotionError::Api {
                status: 404 | 403, ..
            }) => return Ok(None),
            other => other?,
        };
        let here = page
            .parent
            .data_source_id()
            .is_some_and(|p| crate::schema::same_id(p, &mapper.schema().data_source_id));
        if page.is_trashed() || !here {
            return Ok(None);
        }
        let page = self.complete(client, page).await?;
        mapper.to_event(&page, &self.directory())
    }

    /// Creates a calendar entry once per idempotency key, like
    /// [`TaskSink::create_task`]. `draft.target` must be set.
    pub async fn create_event(&self, draft: &EventDraft, idempotency_key: &str) -> Result<Event> {
        let target = draft
            .target
            .as_ref()
            .ok_or_else(|| Error::Mapping("draft.target must be set".into()))?;
        self.ensure_writable(&target.account)?;
        let mapper = self.event_mapper(target).await?;
        let dir = self.directory();
        let scoped = scoped_key(target, idempotency_key);
        let lock = self.key_lock(&scoped);
        let result = {
            let _guard = lock.lock().await;
            let new = NewPage {
                schema: mapper.schema(),
                title: &draft.title,
                properties: &|| mapper.draft_properties(draft, &dir),
                children: body_blocks(draft.body.as_deref(), None),
            };
            self.create_page_locked(target, new, idempotency_key, &scoped)
                .await
        };
        self.release_key_lock(&scoped, lock);
        mapper
            .to_event(&result?, &dir)?
            .ok_or_else(|| Error::connector(CONNECTOR_ID, "the created page has no date"))
    }

    /// Changes a calendar entry; only the fields in `patch` are sent.
    pub async fn update_event(&self, source: &SourceRef, patch: &EventPatch) -> Result<Event> {
        self.ensure_writable(&source.container.account)?;
        let mapper = self.event_mapper(&source.container).await?;
        let client = self.client(&source.container.account)?;
        let dir = self.directory();
        let props = mapper.patch_properties(patch, &dir)?;
        // The body first, as for tasks: it is the part that can conflict.
        if let Some(edit) = &patch.body {
            edit_body(client, &source.external_id, edit).await?;
        }
        let page = if props.is_empty() {
            client.retrieve_page(&source.external_id).await?
        } else {
            client
                .update_page(&source.external_id, &json!({ "properties": props }))
                .await?
        };
        let page = self.complete(client, page).await?;
        mapper
            .to_event(&page, &dir)?
            .ok_or_else(|| Error::connector(CONNECTOR_ID, "the entry has no date after the update"))
    }

    /// Adds `markdown` under the heading `heading` on a calendar entry's
    /// page: right below it when the page has that heading (a template's
    /// "AI Summary"), else at the end with the heading first. Once only: a
    /// page whose blocks already hold the text's first block is left alone,
    /// so a retried write doesn't add it twice.
    pub async fn add_section(
        &self,
        source: &SourceRef,
        heading: &str,
        markdown: &str,
    ) -> Result<()> {
        use crate::body;
        self.ensure_writable(&source.container.account)?;
        self.event_mapper(&source.container).await?;
        let client = self.client(&source.container.account)?;
        let nodes = body::limit_depth(body::parse(markdown), body::MAX_DEPTH);
        let Some(first) = nodes.first() else {
            return Ok(());
        };
        let first_text: String = first.text.iter().map(|r| r.text.as_str()).collect();
        let blocks = client
            .block_children_up_to(&source.external_id, body::MAX_BLOCKS)
            .await?;
        if !first_text.trim().is_empty()
            && blocks.iter().any(|b| b.text().trim() == first_text.trim())
        {
            return Ok(());
        }
        let under = find_heading(&blocks, heading).map(|i| &blocks[i]);
        match under {
            Some(h) => insert_blocks(client, &source.external_id, Some(&h.id), &nodes).await,
            None => {
                let mut all = body::parse(&format!("## {heading}"));
                all.extend(nodes);
                insert_blocks(client, &source.external_id, None, &all).await
            }
        }
    }

    /// A calendar entry's page body, like a task's ([`TaskSink::task_body`]).
    pub async fn event_body(&self, source: &SourceRef) -> Result<PageBody> {
        self.event_mapper(&source.container).await?;
        let client = self.client(&source.container.account)?;
        read_body(client, &source.external_id).await
    }

    /// Moves a calendar entry's page to the trash (it can be restored in
    /// Notion). A page that is already gone counts as deleted.
    pub async fn delete_event(&self, source: &SourceRef) -> Result<()> {
        self.ensure_writable(&source.container.account)?;
        self.event_mapper(&source.container).await?;
        let client = self.client(&source.container.account)?;
        match client
            .update_page(&source.external_id, &json!({ "in_trash": true }))
            .await
        {
            Ok(_) | Err(NotionError::Api { status: 404, .. }) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    // ---- Control databases and occurrence pages (ADR 0039) ----

    /// A control database's schema and every live page in it.
    pub async fn control_pages(&self, container: &ContainerRef) -> Result<(Schema, Vec<Page>)> {
        let client = self.client(&container.account)?;
        let ds = client.retrieve_data_source(&container.container_id).await?;
        let schema = Schema::from_data_source(&ds);
        let pages = client
            .query_data_source_all(&schema.data_source_id, &Query::default())
            .await?;
        let live = pages.into_iter().filter(|p| !p.is_trashed()).collect();
        Ok((schema, self.complete_all(client, live).await?))
    }

    /// A page; None when it is gone, trashed or not shared.
    pub async fn page(&self, account: &str, id: &str) -> Result<Option<Page>> {
        let client = self.client(account)?;
        match client.retrieve_page(id).await {
            Ok(p) if p.is_trashed() => Ok(None),
            Ok(p) => Ok(Some(self.complete(client, p).await?)),
            Err(NotionError::Api {
                status: 404 | 403, ..
            }) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Creates a page in the calendar `target` with `properties`, once per
    /// idempotency key (like [`Self::create_event`]).
    pub async fn create_page_with(
        &self,
        target: &ContainerRef,
        title: &str,
        properties: &serde_json::Map<String, Value>,
        idempotency_key: &str,
    ) -> Result<Page> {
        self.ensure_writable(&target.account)?;
        let mapper = self.event_mapper(target).await?;
        let scoped = scoped_key(target, idempotency_key);
        let lock = self.key_lock(&scoped);
        let result = {
            let _guard = lock.lock().await;
            let new = NewPage {
                schema: mapper.schema(),
                title,
                properties: &|| Ok(properties.clone()),
                children: Vec::new(),
            };
            self.create_page_locked(target, new, idempotency_key, &scoped)
                .await
        };
        self.release_key_lock(&scoped, lock);
        result
    }

    /// Sets properties of a page in `account`.
    pub async fn update_properties(
        &self,
        account: &str,
        id: &str,
        properties: &serde_json::Map<String, Value>,
    ) -> Result<Page> {
        self.ensure_writable(account)?;
        let client = self.client(account)?;
        let page = client
            .update_page(id, &json!({ "properties": properties }))
            .await?;
        self.complete(client, page).await
    }

    /// Moves a page in `account` to the trash; one already gone counts.
    pub async fn trash_page(&self, account: &str, id: &str) -> Result<()> {
        self.ensure_writable(account)?;
        let client = self.client(account)?;
        match client.update_page(id, &json!({ "in_trash": true })).await {
            Ok(_) | Err(NotionError::Api { status: 404, .. }) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    fn mapped_containers(&self) -> Vec<ContainerRef> {
        self.mappings
            .iter()
            .filter(|(_, m)| m.entity == Entity::Tasks)
            .map(|((a, id), _)| self.container(a, id))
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
                Capability::EventsRead,
                Capability::EventsWrite,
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
            let client = self.client(&c.account)?;
            let pages = client
                .query_data_source_all(&mapper.schema().data_source_id, &q)
                .await?;
            let pages = self.complete_all(client, pages).await?;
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

    /// Changes in one data source.
    ///
    /// - `cursor = None` is a **full sync**: `upserted` is the complete
    ///   inventory of live pages, and `removed` lists pages found in the
    ///   trash. Any page the caller knew about that is in neither list has
    ///   disappeared (deleted, unshared or moved to another data source).
    ///   [`NotionConnector::reconcile`] does that diff.
    /// - `cursor = Some(_)` is **incremental**: pages edited since the cursor
    ///   (minus `sync_overlap_secs`), so pages seen before can come back and
    ///   upserts must be idempotent. Pages that vanish without an edit are
    ///   *not* reported here, so pair it with periodic reconciliation.
    ///
    /// The returned cursor is the newest `last_edited_time` seen (RFC 3339).
    async fn task_changes(
        &self,
        container: &ContainerRef,
        cursor: Option<&Cursor>,
    ) -> Result<TaskChanges> {
        let mut all = TaskChanges {
            upserted: Vec::new(),
            removed: Vec::new(),
            cursor: Cursor::new(),
        };
        all.cursor = self
            .task_changes_paged(container, cursor, &mut |batch| {
                all.upserted.extend(batch.upserted);
                all.removed.extend(batch.removed);
                Ok(())
            })
            .await?;
        Ok(all)
    }
}

#[async_trait]
impl TaskSink for NotionConnector {
    async fn create_task(&self, draft: &TaskDraft, idempotency_key: &str) -> Result<Task> {
        let target = draft
            .target
            .as_ref()
            .ok_or_else(|| Error::Mapping("draft.target must be set".into()))?;
        self.ensure_writable(&target.account)?;
        let scoped = scoped_key(target, idempotency_key);
        let lock = self.key_lock(&scoped);
        let result = {
            let _guard = lock.lock().await;
            self.create_locked(draft, target, idempotency_key, &scoped)
                .await
        };
        self.release_key_lock(&scoped, lock);
        result
    }

    async fn update_task(&self, task: &SourceRef, patch: &TaskPatch) -> Result<Task> {
        self.ensure_writable(&task.container.account)?;
        let mapper = self.mapper(&task.container).await?;
        let client = self.client(&task.container.account)?;
        let props = mapper.patch_properties(patch, &self.directory())?;
        if props.is_empty() && patch.body.is_none() {
            return Err(Error::Mapping("nothing to change".into()));
        }
        // The body first: it is the part that can conflict.
        if let Some(edit) = &patch.body {
            edit_body(client, &task.external_id, edit).await?;
        }
        let page = if props.is_empty() {
            client.retrieve_page(&task.external_id).await?
        } else {
            client
                .update_page(&task.external_id, &json!({ "properties": props }))
                .await?
        };
        let page = self.complete(client, page).await?;
        mapper.to_task(&page, &self.directory())
    }

    /// Moves the task's page to the trash, like [`NotionConnector::delete_event`].
    async fn delete_task(&self, task: &SourceRef) -> Result<Option<Task>> {
        self.ensure_writable(&task.container.account)?;
        let mapper = self.mapper(&task.container).await?;
        let client = self.client(&task.container.account)?;
        match client
            .update_page(&task.external_id, &json!({ "in_trash": true }))
            .await
        {
            // The page as Notion answered; its relations may be cut short,
            // which does not matter for a deleted task.
            Ok(page) => Ok(mapper.to_task(&page, &self.directory()).ok()),
            Err(NotionError::Api { status: 404, .. }) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    async fn task_body(&self, task: &SourceRef) -> Result<PageBody> {
        let client = self.client(&task.container.account)?;
        read_body(client, &task.external_id).await
    }
}

/// Page `page_id`'s body: editable Markdown when every block is in the
/// dialect, else the knowledge-base rendering, read-only, with the reason.
async fn read_body(client: &NotionClient, page_id: &str) -> Result<PageBody> {
    let loaded = crate::body::load(client, page_id).await?;
    if loaded.blocker.is_none() {
        let markdown = crate::body::render(&loaded.nodes());
        return Ok(PageBody {
            version: crate::body::version(&markdown),
            markdown,
            editable: true,
            reason: None,
            truncated: false,
        });
    }
    let r = crate::content::render_page(client, page_id, crate::content::RenderLimits::default())
        .await?;
    let markdown = crate::body::without_marker(&r.markdown);
    Ok(PageBody {
        version: crate::body::version(&markdown),
        markdown,
        editable: false,
        reason: loaded.blocker,
        truncated: r.truncated,
    })
}

/// Applies a body edit to page `page_id` (see [`crate::body`]). A replace
/// reads the blocks again and changes only what differs, so a retry after
/// a partial write finishes it. With a `base`, it refuses unless the body
/// is still at that version or already as asked.
async fn edit_body(client: &NotionClient, page_id: &str, edit: &BodyEdit) -> Result<()> {
    use crate::body::{self, Op};
    match edit {
        BodyEdit::Append { markdown } => {
            let nodes = body::limit_depth(body::parse(markdown), body::MAX_DEPTH);
            insert_blocks(client, page_id, None, &nodes).await
        }
        BodyEdit::AppendUnder { heading, markdown } => {
            append_under(client, page_id, heading, markdown).await
        }
        BodyEdit::Replace { markdown, base } => {
            let loaded = body::load(client, page_id).await?;
            if let Some(reason) = &loaded.blocker {
                return Err(Error::Mapping(format!(
                    "the body cannot be replaced, since {reason}: edit it in Notion, or append to it"
                )));
            }
            let new = body::limit_depth(body::parse(markdown), body::MAX_DEPTH);
            let current = body::render(&loaded.nodes());
            if let Some(base) = base
                && *base != body::version(&current)
                && body::render(&new) != current
            {
                return Err(Error::Conflict(
                    "the body changed in Notion since it was read: read it again".into(),
                ));
            }
            let old: Vec<(String, body::Node)> = loaded
                .items
                .into_iter()
                .filter_map(|i| i.node.map(|n| (i.id, n)))
                .collect();
            for op in body::plan(&old, &new) {
                match op {
                    Op::Update { id, node } => {
                        client.update_block(&id, &body::update_json(&node)).await?;
                    }
                    Op::Delete { id } => match client.delete_block(&id).await {
                        Ok(_) | Err(NotionError::Api { status: 404, .. }) => {}
                        Err(e) => return Err(e.into()),
                    },
                    Op::Insert { after, nodes } => {
                        insert_blocks(client, page_id, after.as_deref(), &nodes).await?;
                    }
                }
            }
            Ok(())
        }
    }
}

/// A heading's text as [`find_heading`] compares it: trimmed, spaces
/// collapsed, without a trailing colon, in lower case.
fn heading_key(text: &str) -> String {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    t.trim_end_matches(':').trim_end().to_lowercase()
}

/// The heading level (1–3) of a block, if it is a heading.
fn heading_level(b: &crate::api::Block) -> Option<u8> {
    b.kind.strip_prefix("heading_")?.parse().ok()
}

/// The first top-level heading of `blocks` named `heading`.
fn find_heading(blocks: &[crate::api::Block], heading: &str) -> Option<usize> {
    let want = heading_key(heading);
    blocks
        .iter()
        .position(|b| heading_level(b).is_some() && heading_key(&b.text()) == want)
}

/// Whether one of `blocks` reads `text` (trimmed), so adding it again
/// would repeat it.
fn holds(blocks: &[crate::api::Block], text: &str) -> bool {
    let text = text.trim();
    !text.is_empty() && blocks.iter().any(|b| b.text().trim() == text)
}

/// [`BodyEdit::AppendUnder`]: `markdown` at the end of the section under
/// `heading` on page `page_id` (before the next heading of the same or a
/// higher level, after its last non-empty block), inside it when it is a
/// toggle heading, or at the end of the page under a new `##` heading.
async fn append_under(
    client: &NotionClient,
    page_id: &str,
    heading: &str,
    markdown: &str,
) -> Result<()> {
    use crate::body;
    let heading = heading.trim();
    if heading.is_empty() {
        return Err(Error::Mapping("the heading to add under is empty".into()));
    }
    let nodes = body::limit_depth(body::parse(markdown), body::MAX_DEPTH);
    let Some(first) = nodes.first() else {
        return Ok(());
    };
    let first: String = first.text.iter().map(|r| r.text.as_str()).collect();
    let blocks = client
        .block_children_up_to(page_id, body::MAX_BLOCKS)
        .await?;
    let Some(i) = find_heading(&blocks, heading) else {
        let mut all = body::parse(&format!("## {heading}"));
        all.extend(nodes);
        return insert_blocks(client, page_id, None, &all).await;
    };
    let h = &blocks[i];
    let toggle = h
        .rest
        .get(&h.kind)
        .and_then(|v| v.get("is_toggleable"))
        .and_then(Value::as_bool)
        == Some(true);
    if toggle {
        let inside = if h.has_children {
            client.block_children_up_to(&h.id, body::MAX_BLOCKS).await?
        } else {
            Vec::new()
        };
        if holds(&inside, &first) {
            return Ok(());
        }
        return insert_blocks(client, &h.id, None, &nodes).await;
    }
    let level = heading_level(h).unwrap_or(1);
    let section: Vec<_> = blocks[i + 1..]
        .iter()
        .take_while(|b| heading_level(b).is_none_or(|l| l > level))
        .cloned()
        .collect();
    if holds(&section, &first) {
        return Ok(());
    }
    // After the section's last block with something in it, so the
    // spacing paragraphs before the next heading stay below.
    let after = section
        .iter()
        .rev()
        .find(|b| b.kind != "paragraph" || b.has_children || !b.text().trim().is_empty())
        .unwrap_or(h);
    insert_blocks(client, page_id, Some(&after.id), &nodes).await
}

/// Adds `nodes` to page `page_id` after block `after` (at the end when None).
async fn insert_blocks(
    client: &NotionClient,
    page_id: &str,
    after: Option<&str>,
    nodes: &[crate::body::Node],
) -> Result<()> {
    let mut after = after.map(str::to_owned);
    for chunk in nodes.chunks(100) {
        let children: Vec<Value> = chunk.iter().map(crate::body::block_json).collect();
        let created = client
            .append_children(page_id, &children, after.as_deref())
            .await?;
        if after.is_some()
            && let Some(last) = created.last()
        {
            after = Some(last.id.clone());
        }
    }
    Ok(())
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
    use crate::idempotency::Resolution;
    use chrono::NaiveDate;
    use std::time::Duration;
    use wiremock::matchers::{body_partial_json, method, path, path_regex, query_param};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    const DS: &str = "d5000000-0000-4000-8000-000000000001";

    fn ds_json(with_key: bool) -> Value {
        let mut v: Value =
            serde_json::from_str(include_str!("../tests/fixtures/data_source_tasks.json")).unwrap();
        if !with_key {
            v["properties"].as_object_mut().unwrap().remove("atrium_id");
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
        setup_with(
            with_key,
            NotionOptions::default(),
            Duration::from_secs(30),
            None,
        )
        .await
    }

    async fn setup_with(
        with_key: bool,
        options: NotionOptions,
        timeout: Duration,
        store: Option<Arc<dyn IdempotencyStore>>,
    ) -> (MockServer, NotionConnector) {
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
                timeout,
                ..ClientOptions::default()
            },
        );
        let mut c = NotionConnector::new(options);
        if let Some(store) = store {
            c = c.with_idempotency_store(store);
        }
        c.add_account("work", client, vec![]);
        c.add_mapping(
            Mapping::from_yaml(include_str!("../tests/fixtures/mapping_tasks.yaml")).unwrap(),
        )
        .unwrap();
        (server, c)
    }

    fn text_block(id: &str, kind: &str, text: &str) -> Value {
        json!({ "object": "block", "id": id, "type": kind, "has_children": false,
            kind: { "rich_text": [{ "type": "text", "plain_text": text, "text": { "content": text } }] } })
    }

    #[tokio::test]
    async fn append_under_finds_the_end_of_the_section() {
        let server = MockServer::start().await;
        let client = NotionClient::with_options(
            "t",
            ClientOptions {
                base_url: server.uri(),
                min_interval: Duration::ZERO,
                ..ClientOptions::default()
            },
        );
        let block = |id: &str, kind: &str, text: &str, extra: Value| {
            let mut inner = json!({ "rich_text": [{ "type": "text", "plain_text": text,
                "text": { "content": text }, "annotations": {} }] });
            if let (Some(o), Some(e)) = (inner.as_object_mut(), extra.as_object()) {
                o.extend(e.clone());
            }
            json!({ "object": "block", "id": id, "type": kind,
                    "has_children": extra.get("is_toggleable").is_some(), kind: inner })
        };
        let list = |results: Vec<Value>| {
            ResponseTemplate::new(200).set_body_json(
                json!({ "object": "list", "has_more": false, "next_cursor": null, "results": results }),
            )
        };
        // An h1 section holds its h2s; the next h1 ends it.
        Mock::given(method("GET"))
            .and(path("/v1/blocks/p1/children"))
            .respond_with(list(vec![
                block("a", "heading_1", "Meeting agenda", json!({})),
                block("b", "heading_2", "Tech", json!({})),
                block("c", "bulleted_list_item", "Builds", json!({})),
                block("d", "heading_1", "Notes", json!({})),
            ]))
            .mount(&server)
            .await;
        // A toggle heading takes the points inside it.
        Mock::given(method("GET"))
            .and(path("/v1/blocks/p2/children"))
            .respond_with(list(vec![block(
                "t",
                "heading_2",
                "Agenda",
                json!({ "is_toggleable": true }),
            )]))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/blocks/t/children"))
            .respond_with(list(vec![block("u", "to_do", "Old point", json!({}))]))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path_regex(r"^/v1/blocks/[^/]+/children$"))
            .respond_with(list(vec![]))
            .mount(&server)
            .await;
        let sent = || async {
            server
                .received_requests()
                .await
                .unwrap()
                .into_iter()
                .filter(|r| r.method.as_str() == "PATCH")
                .map(|r| {
                    (
                        r.url.path().to_owned(),
                        serde_json::from_slice::<Value>(&r.body).unwrap(),
                    )
                })
                .collect::<Vec<_>>()
        };
        append_under(&client, "p1", "meeting AGENDA", "- New point")
            .await
            .unwrap();
        let s = sent().await;
        assert_eq!(s[0].0, "/v1/blocks/p1/children");
        assert_eq!(s[0].1["after"], "c");
        append_under(&client, "p2", "Agenda", "- [ ] New point")
            .await
            .unwrap();
        let s = sent().await;
        assert_eq!(s[1].0, "/v1/blocks/t/children");
        assert!(s[1].1.get("after").is_none());
        assert_eq!(s[1].1["children"][0]["type"], "to_do");
        // Already inside: nothing is sent.
        append_under(&client, "p2", "Agenda", "- [ ] Old point")
            .await
            .unwrap();
        assert_eq!(sent().await.len(), 2);
        assert!(append_under(&client, "p2", " ", "x").await.is_err());
    }

    #[tokio::test]
    async fn task_body_reads_and_replaces_only_what_changed() {
        let (server, c) = setup(false).await;
        let page = "c0000000-0000-4000-8000-000000000001";
        Mock::given(method("GET"))
            .and(path(format!("/v1/blocks/{page}/children")))
            .respond_with(list(json!([
                text_block("b1", "heading_2", "Plan"),
                text_block("b2", "paragraph", "Keep me"),
                text_block("b3", "paragraph", ""),
                text_block("b4", "bulleted_list_item", "old item"),
                text_block("b5", "paragraph", "Drop me"),
                text_block("b6", "paragraph", "atrium-key: k-1"),
            ])))
            .mount(&server)
            .await;
        let task = SourceRef {
            container: c.container("work", DS),
            external_id: page.into(),
        };
        let body = c.task_body(&task).await.unwrap();
        assert!(body.editable);
        assert_eq!(
            body.markdown,
            "## Plan\n\nKeep me\n\n- old item\n\nDrop me\n"
        );

        Mock::given(method("PATCH"))
            .and(path("/v1/blocks/b4"))
            .and(body_partial_json(
                json!({ "bulleted_list_item": { "rich_text": [
                { "text": { "content": "new item" }, "annotations": { "bold": true } }
            ] } }),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(text_block(
                "b4",
                "bulleted_list_item",
                "new item",
            )))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/v1/blocks/b5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(text_block(
                "b5",
                "paragraph",
                "",
            )))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path(format!("/v1/blocks/{page}/children")))
            .and(body_partial_json(json!({ "after": "b4", "children": [{ "type": "to_do", "to_do": { "checked": false } }] })))
            .respond_with(list(json!([text_block("n1", "to_do", "call")])))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/pages/{page}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(page_json(page, "2026-11-08T10:00:00.000Z")),
            )
            .mount(&server)
            .await;
        let patch = TaskPatch {
            body: Some(BodyEdit::Replace {
                markdown: "## Plan\n\nKeep me\n\n- **new item**\n- [ ] call\n".into(),
                base: Some(body.version.clone()),
            }),
            ..TaskPatch::default()
        };
        c.update_task(&task, &patch).await.unwrap();

        // A stale version is refused before anything is written.
        let stale = TaskPatch {
            body: Some(BodyEdit::Replace {
                markdown: "Something else\n".into(),
                base: Some("0000000000000000".into()),
            }),
            ..TaskPatch::default()
        };
        let e = c.update_task(&task, &stale).await.unwrap_err();
        assert!(matches!(e, Error::Conflict(_)), "{e}");
    }

    #[tokio::test]
    async fn bodies_with_other_blocks_are_read_only() {
        let (server, c) = setup(false).await;
        let page = "c0000000-0000-4000-8000-000000000002";
        Mock::given(method("GET"))
            .and(path(format!("/v1/blocks/{page}/children")))
            .respond_with(list(json!([
                text_block("b1", "paragraph", "Intro"),
                { "object": "block", "id": "b2", "type": "image", "has_children": false,
                  "image": { "caption": [{ "type": "text", "plain_text": "Diagram" }] } },
            ])))
            .mount(&server)
            .await;
        let task = SourceRef {
            container: c.container("work", DS),
            external_id: page.into(),
        };
        let body = c.task_body(&task).await.unwrap();
        assert!(!body.editable);
        assert_eq!(
            body.reason.as_deref(),
            Some("it has an uploaded image, which Markdown cannot hold")
        );
        assert_eq!(body.markdown, "Intro\n\n(Image: Diagram)\n");
        let replace = TaskPatch {
            body: Some(BodyEdit::Replace {
                markdown: "Intro\n".into(),
                base: None,
            }),
            ..TaskPatch::default()
        };
        assert!(matches!(
            c.update_task(&task, &replace).await.unwrap_err(),
            Error::Mapping(_)
        ));
    }

    fn draft(c: &NotionConnector) -> TaskDraft {
        TaskDraft {
            title: "Write quarterly report".into(),
            target: Some(c.container("work", DS)),
            status: Some(TaskStatus::Todo),
            priority: Some(atrium_core::model::Priority::High),
            body: Some("Captured text.\n\nSecond paragraph.".into()),
            source_link: Some("https://example.com/thread/1".into()),
            ..TaskDraft::default()
        }
    }

    #[tokio::test]
    async fn read_only_accounts_refuse_writes_before_any_request() {
        let server = MockServer::start().await;
        let client = NotionClient::with_options(
            "t",
            ClientOptions {
                base_url: server.uri(),
                min_interval: Duration::ZERO,
                ..ClientOptions::default()
            },
        );
        let mut c = NotionConnector::new(NotionOptions::default());
        c.add_account_with("work", client, vec![], false);
        let err = c.create_task(&draft(&c), "k-ro").await.unwrap_err();
        assert!(err.to_string().contains("read-only"), "{err}");
        let task = SourceRef {
            container: c.container("work", DS),
            external_id: "p1".into(),
        };
        let err = c
            .update_task(&task, &TaskPatch::default())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("read-only"), "{err}");
        // The raw client refuses writes too, while reads still work.
        let raw = c.client("work").unwrap();
        assert!(raw.is_read_only());
        let err = raw.create_page(&json!({})).await.unwrap_err();
        assert!(matches!(err, NotionError::ReadOnly { .. }), "{err}");
        let err = raw.update_page("p1", &json!({})).await.unwrap_err();
        assert!(matches!(err, NotionError::ReadOnly { .. }), "{err}");
        assert!(server.received_requests().await.unwrap().is_empty());
        Mock::given(method("GET"))
            .and(path(format!("/v1/data_sources/{DS}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(ds_json(false)))
            .mount(&server)
            .await;
        raw.retrieve_data_source(DS).await.unwrap();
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
                json!({ "filter": { "property": "atrium_id", "rich_text": { "equals": "k-1" } } }),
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
                    "atrium_id": { "rich_text": [{ "text": { "content": "k-1" } }] }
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

        // Retry: the store knows the page; it is read, not created again.
        Mock::given(method("GET"))
            .and(path("/v1/pages/c0000000-0000-4000-8000-000000000001"))
            .respond_with(ResponseTemplate::new(200).set_body_json(page_json(
                "c0000000-0000-4000-8000-000000000001",
                "2026-11-08T10:00:00.000Z",
            )))
            .mount(&server)
            .await;
        let again = c.create_task(&draft(&c), "k-1").await.unwrap();
        assert_eq!(again.source, t.source);

        // Without a store record (e.g. after a restart with the in-memory
        // store), the key property in Notion finds it.
        let mut fresh = NotionConnector::new(NotionOptions::default());
        fresh.add_account("work", c.client("work").unwrap().clone(), vec![]);
        fresh
            .add_mapping(
                Mapping::from_yaml(include_str!("../tests/fixtures/mapping_tasks.yaml")).unwrap(),
            )
            .unwrap();
        Mock::given(method("POST"))
            .and(path(&query))
            .respond_with(list(json!([page_json(
                "c0000000-0000-4000-8000-000000000001",
                "2026-11-08T10:00:00.000Z"
            )])))
            .mount(&server)
            .await;
        let found = fresh.create_task(&draft(&fresh), "k-1").await.unwrap();
        assert_eq!(found.source, t.source);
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
                "paragraph": { "rich_text": [{ "plain_text": "atrium-key: other" }] } }]),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/blocks/{existing}/children")))
            .respond_with(list(
                json!([{ "object": "block", "id": "b2", "type": "paragraph", "has_children": false,
                "paragraph": { "rich_text": [{ "plain_text": "atrium-key: k-2" }] } }]),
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
        assert!(body["properties"].get("atrium_id").is_none());
        let last = body["children"].as_array().unwrap().last().unwrap().clone();
        assert_eq!(
            last["paragraph"]["rich_text"][0]["text"]["content"],
            "atrium-key: k-3"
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
    async fn empty_update_is_refused() {
        let (_server, c) = setup(true).await;
        let task = SourceRef {
            container: c.container("work", DS),
            external_id: "c0000000-0000-4000-8000-000000000001".into(),
        };
        let err = c
            .update_task(&task, &TaskPatch::default())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("nothing to change"), "{err}");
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

    fn count(requests: &[Request], method_name: &str, p: &str) -> usize {
        requests
            .iter()
            .filter(|r| r.method.as_str() == method_name && r.url.path() == p)
            .count()
    }

    fn marker_block(id: &str, text: &str) -> Value {
        json!({ "object": "block", "id": id, "type": "paragraph", "has_children": false,
            "paragraph": { "rich_text": [{ "type": "text", "plain_text": text }] } })
    }

    #[test]
    fn marker_from_before_the_rename_still_matches() {
        let block = |text| serde_json::from_value(marker_block("b", text)).unwrap();
        assert!(is_marker_block(&block("atrium-key: k-1"), "k-1"));
        assert!(is_marker_block(&block("lifehub-key: k-1"), "k-1"));
        assert!(!is_marker_block(&block("lifehub-key: k-10"), "k-1"));
    }

    const NEW_PAGE: &str = "c0000000-0000-4000-8000-0000000000a1";

    async fn mount_new_page(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path(format!("/v1/pages/{NEW_PAGE}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(page_json(NEW_PAGE, "2026-11-08T10:00:00.000Z")),
            )
            .mount(server)
            .await;
    }

    /// #1: two concurrent calls with one key create one page, even while
    /// Notion's index does not show the first page yet.
    #[tokio::test]
    async fn concurrent_creates_with_one_key_create_once() {
        let (server, c) = setup(true).await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .respond_with(list(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/pages"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(page_json(NEW_PAGE, "2026-11-08T10:00:00.000Z"))
                    .set_delay(Duration::from_millis(200)),
            )
            .mount(&server)
            .await;
        mount_new_page(&server).await;
        let d = draft(&c);
        let (a, b) = tokio::join!(c.create_task(&d, "k-c"), c.create_task(&d, "k-c"));
        assert_eq!(a.unwrap().source, b.unwrap().source);
        let reqs = server.received_requests().await.unwrap();
        assert_eq!(count(&reqs, "POST", "/v1/pages"), 1);
    }

    /// #1: a 503 that says the page was saved returns that page; the
    /// create is not repeated.
    #[tokio::test]
    async fn committed_resource_id_is_used_after_503() {
        let (server, c) = setup(true).await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .respond_with(list(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/pages"))
            .respond_with(ResponseTemplate::new(503).set_body_json(json!({
                "object": "error", "status": 503, "code": "service_unavailable",
                "message": "The change was saved, but the response could not be built in time.",
                "additional_data": { "committed_resource_id": NEW_PAGE }
            })))
            .expect(1)
            .mount(&server)
            .await;
        mount_new_page(&server).await;
        let t = c.create_task(&draft(&c), "k-503").await.unwrap();
        assert_eq!(t.source.external_id, NEW_PAGE);
        // The key is committed: a retry reads the page, nothing else.
        c.create_task(&draft(&c), "k-503").await.unwrap();
        let reqs = server.received_requests().await.unwrap();
        assert_eq!(count(&reqs, "POST", "/v1/pages"), 1);
    }

    /// #1: a timed-out create (committed or not, we cannot tell) is not
    /// repeated: the call and an immediate retry report NeedsReconciliation.
    #[tokio::test]
    async fn timed_out_create_needs_reconciliation() {
        let store: Arc<dyn IdempotencyStore> = Arc::new(MemoryIdempotencyStore::default());
        let (server, c) = setup_with(
            true,
            NotionOptions::default(),
            Duration::from_millis(300),
            Some(store.clone()),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .respond_with(list(json!([])))
            .up_to_n_times(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/pages"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(page_json(NEW_PAGE, "2026-11-08T10:00:00.000Z"))
                    .set_delay(Duration::from_secs(2)),
            )
            .mount(&server)
            .await;
        let first = c.create_task(&draft(&c), "k-t").await.unwrap_err();
        assert!(matches!(first, Error::NeedsReconciliation(_)), "{first:?}");
        let retry = c.create_task(&draft(&c), "k-t").await.unwrap_err();
        assert!(matches!(retry, Error::NeedsReconciliation(_)), "{retry:?}");

        // Once the page shows up in Notion, the next attempt returns it.
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .respond_with(list(json!([page_json(
                NEW_PAGE,
                "2026-11-08T10:00:00.000Z"
            )])))
            .mount(&server)
            .await;
        let t = c.create_task(&draft(&c), "k-t").await.unwrap();
        assert_eq!(t.source.external_id, NEW_PAGE);
        let reqs = server.received_requests().await.unwrap();
        assert_eq!(count(&reqs, "POST", "/v1/pages"), 1);
        let scoped = format!("notion:work/{DS}/k-t");
        assert_eq!(
            store.get(&scoped).await.unwrap(),
            Some(KeyState::Committed {
                page_id: NEW_PAGE.into()
            })
        );
    }

    async fn pending_setup(
        key: &str,
        started_at: DateTime<Utc>,
        with_key: bool,
    ) -> (
        MockServer,
        NotionConnector,
        Arc<dyn IdempotencyStore>,
        String,
    ) {
        let store: Arc<dyn IdempotencyStore> = Arc::new(MemoryIdempotencyStore::default());
        let scoped = format!("notion:work/{DS}/{key}");
        store
            .put(&scoped, KeyState::Pending { started_at })
            .await
            .unwrap();
        let (server, c) = setup_with(
            with_key,
            NotionOptions::default(),
            Duration::from_secs(30),
            Some(store.clone()),
        )
        .await;
        (server, c, store, scoped)
    }

    /// B: an unfound pending key stays pending however old it is; only
    /// resolve_pending(Recreate) allows a new create.
    #[tokio::test]
    async fn pending_key_needs_explicit_recreate() {
        let (server, c, store, scoped) =
            pending_setup("k-old", Utc::now() - ChronoDuration::days(30), true).await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .respond_with(list(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/pages"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(page_json(NEW_PAGE, "2026-11-08T10:00:00.000Z")),
            )
            .mount(&server)
            .await;
        for _ in 0..2 {
            let err = c.create_task(&draft(&c), "k-old").await.unwrap_err();
            assert!(matches!(err, Error::NeedsReconciliation(_)), "{err:?}");
        }
        let reqs = server.received_requests().await.unwrap();
        assert_eq!(count(&reqs, "POST", "/v1/pages"), 0);

        let target = c.container("work", DS);
        c.resolve_pending(&target, "k-old", Resolution::Recreate)
            .await
            .unwrap();
        c.create_task(&draft(&c), "k-old").await.unwrap();
        let reqs = server.received_requests().await.unwrap();
        assert_eq!(count(&reqs, "POST", "/v1/pages"), 1);
        assert!(matches!(
            store.get(&scoped).await.unwrap(),
            Some(KeyState::Committed { .. })
        ));
        // A committed key is not pending: resolving it again is refused.
        assert!(
            c.resolve_pending(&target, "k-old", Resolution::Recreate)
                .await
                .is_err()
        );
    }

    /// B: resolving to a known page commits the key to it; abandoning
    /// makes later attempts fail without writing.
    #[tokio::test]
    async fn pending_key_resolved_to_page_or_abandoned() {
        let (server, c, _store, _) = pending_setup("k-p", Utc::now(), true).await;
        mount_new_page(&server).await;
        Mock::given(method("POST"))
            .and(path("/v1/pages"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;
        let target = c.container("work", DS);
        c.resolve_pending(
            &target,
            "k-p",
            Resolution::Committed(NEW_PAGE.replace('-', "")),
        )
        .await
        .unwrap();
        let t = c.create_task(&draft(&c), "k-p").await.unwrap();
        assert_eq!(t.source.external_id, NEW_PAGE);

        let store: Arc<dyn IdempotencyStore> = Arc::new(MemoryIdempotencyStore::default());
        store
            .put(
                &format!("notion:work/{DS}/k-a"),
                KeyState::Pending {
                    started_at: Utc::now(),
                },
            )
            .await
            .unwrap();
        let c2 = NotionConnector::new(NotionOptions::default()).with_idempotency_store(store);
        let mut c2 = c2;
        c2.add_account("work", c.client("work").unwrap().clone(), vec![]);
        c2.add_mapping(
            Mapping::from_yaml(include_str!("../tests/fixtures/mapping_tasks.yaml")).unwrap(),
        )
        .unwrap();
        c2.resolve_pending(&target, "k-a", Resolution::Abandon)
            .await
            .unwrap();
        let err = c2.create_task(&draft(&c2), "k-a").await.unwrap_err();
        assert!(err.to_string().contains("abandoned"), "{err}");
    }

    /// A: a 2xx create whose body is unusable is ambiguous; neither the
    /// call nor an immediate retry with an empty lookup creates again.
    #[tokio::test]
    async fn malformed_success_response_needs_reconciliation() {
        let (server, c) = setup(true).await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .respond_with(list(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/pages"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>proxy error</html>"))
            .mount(&server)
            .await;
        for _ in 0..2 {
            let err = c.create_task(&draft(&c), "k-m").await.unwrap_err();
            assert!(matches!(err, Error::NeedsReconciliation(_)), "{err:?}");
        }
        let reqs = server.received_requests().await.unwrap();
        assert_eq!(count(&reqs, "POST", "/v1/pages"), 1);
    }

    /// A: a 2xx body that is JSON but not a full page still names the page.
    #[tokio::test]
    async fn partial_success_body_commits_its_id() {
        let (server, c) = setup(true).await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .respond_with(list(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/pages"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "object": "page", "id": NEW_PAGE })),
            )
            .expect(1)
            .mount(&server)
            .await;
        mount_new_page(&server).await;
        let t = c.create_task(&draft(&c), "k-pb").await.unwrap();
        assert_eq!(t.source.external_id, NEW_PAGE);
    }

    /// C: the committed id is stored before the page is read, so a failed
    /// read is followed by a retry that reads the same page.
    #[tokio::test]
    async fn committed_id_is_stored_before_the_read() {
        let store: Arc<dyn IdempotencyStore> = Arc::new(MemoryIdempotencyStore::default());
        let (server, c) = setup_with(
            true,
            NotionOptions::default(),
            Duration::from_secs(30),
            Some(store.clone()),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .respond_with(list(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/pages"))
            .respond_with(ResponseTemplate::new(503).set_body_json(json!({
                "object": "error", "status": 503, "code": "service_unavailable", "message": "saved",
                "additional_data": { "committed_resource_id": NEW_PAGE }
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/pages/{NEW_PAGE}")))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({
                "object": "error", "status": 403, "code": "restricted_resource", "message": "no"
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        mount_new_page(&server).await;
        assert!(c.create_task(&draft(&c), "k-c").await.is_err());
        assert_eq!(
            store.get(&format!("notion:work/{DS}/k-c")).await.unwrap(),
            Some(KeyState::Committed {
                page_id: NEW_PAGE.into()
            })
        );
        let t = c.create_task(&draft(&c), "k-c").await.unwrap();
        assert_eq!(t.source.external_id, NEW_PAGE);
    }

    /// D: with a pending record, recovery finds a renamed page created
    /// more than `dedupe_window_days` ago: no title filter, and the window
    /// starts at the pending attempt.
    #[tokio::test]
    async fn pending_recovery_ignores_title_and_window() {
        let started = Utc::now() - ChronoDuration::days(10);
        let (server, c, _store, _) = pending_setup("k-10d", started, false).await;
        let renamed = "c0000000-0000-4000-8000-0000000000c9";
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .respond_with(move |req: &Request| {
                let body: Value = req.body_json().unwrap();
                let f = &body["filter"];
                assert_eq!(f["timestamp"], "created_time", "no title filter: {f}");
                let since = f["created_time"]["on_or_after"].as_str().unwrap();
                let since = DateTime::parse_from_rfc3339(since).unwrap();
                assert!(since < Utc::now() - ChronoDuration::days(9), "{since}");
                let mut page = page_json(renamed, "2026-10-29T10:00:00.000Z");
                page["created_time"] = json!("2026-10-29T09:00:00.000Z");
                page["properties"]["Name"]["title"] = json!([{ "plain_text": "Renamed later" }]);
                list(json!([page]))
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/blocks/{renamed}/children")))
            .respond_with(list(json!([marker_block("b", "atrium-key: k-10d")])))
            .mount(&server)
            .await;
        let t = c.create_task(&draft(&c), "k-10d").await.unwrap();
        assert_eq!(t.source.external_id, renamed);
        assert_eq!(t.title, "Renamed later");
    }

    /// #1: a rejected create (4xx) frees the key instead of leaving it pending.
    #[tokio::test]
    async fn rejected_create_clears_the_pending_key() {
        let store: Arc<dyn IdempotencyStore> = Arc::new(MemoryIdempotencyStore::default());
        let (server, c) = setup_with(
            true,
            NotionOptions::default(),
            Duration::from_secs(30),
            Some(store.clone()),
        )
        .await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .respond_with(list(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/pages"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "object": "error", "status": 400, "code": "validation_error", "message": "bad"
            })))
            .mount(&server)
            .await;
        let err = c.create_task(&draft(&c), "k-bad").await.unwrap_err();
        assert!(matches!(err, Error::Connector { .. }), "{err:?}");
        assert_eq!(
            store.get(&format!("notion:work/{DS}/k-bad")).await.unwrap(),
            None
        );
    }

    /// #2 and #8: the marker scan follows every result page and matches the
    /// marker paragraph exactly (not `k-20` for `k-2`, not captured text
    /// that happens to contain the marker).
    #[tokio::test]
    async fn marker_scan_paginates_and_matches_exactly() {
        let (server, c) = setup(false).await;
        let (p1, p2, p3) = (
            "c0000000-0000-4000-8000-0000000000b1",
            "c0000000-0000-4000-8000-0000000000b2",
            "c0000000-0000-4000-8000-0000000000b3",
        );
        let query = format!("/v1/data_sources/{DS}/query");
        Mock::given(method("POST"))
            .and(path(&query))
            .and(body_partial_json(json!({ "start_cursor": "next" })))
            .respond_with(list(json!([page_json(p3, "2026-11-08T10:00:00.000Z")])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(&query))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "list", "has_more": true, "next_cursor": "next",
                "results": [page_json(p1, "2026-11-08T10:00:00.000Z"), page_json(p2, "2026-11-08T10:00:00.000Z")]
            })))
            .mount(&server)
            .await;
        for (id, text) in [
            (p1, "atrium-key: k-20"),
            (p2, "Captured: please see atrium-key: k-2 in the thread"),
            (p3, "atrium-key: k-2"),
        ] {
            Mock::given(method("GET"))
                .and(path(format!("/v1/blocks/{id}/children")))
                .respond_with(list(json!([marker_block("b", text)])))
                .mount(&server)
                .await;
        }
        Mock::given(method("POST"))
            .and(path("/v1/pages"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;
        let t = c.create_task(&draft(&c), "k-2").await.unwrap();
        assert_eq!(t.source.external_id, p3);
    }

    /// #8: prefix and embedded matches alone do not count; a page is created.
    #[tokio::test]
    async fn near_miss_markers_do_not_match() {
        let (server, c) = setup(false).await;
        let (p1, p2) = (
            "c0000000-0000-4000-8000-0000000000b1",
            "c0000000-0000-4000-8000-0000000000b2",
        );
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .respond_with(list(json!([
                page_json(p1, "2026-11-08T10:00:00.000Z"),
                page_json(p2, "2026-11-08T10:00:00.000Z")
            ])))
            .mount(&server)
            .await;
        for (id, text) in [(p1, "atrium-key: k-10"), (p2, "note: atrium-key: k-1")] {
            Mock::given(method("GET"))
                .and(path(format!("/v1/blocks/{id}/children")))
                .respond_with(list(json!([marker_block("b", text)])))
                .mount(&server)
                .await;
        }
        Mock::given(method("POST"))
            .and(path("/v1/pages"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(page_json(NEW_PAGE, "2026-11-08T10:00:00.000Z")),
            )
            .expect(1)
            .mount(&server)
            .await;
        let t = c.create_task(&draft(&c), "k-1").await.unwrap();
        assert_eq!(t.source.external_id, NEW_PAGE);
    }

    /// #2: after an ambiguous create, the scan covers every page created
    /// since, whatever its title is now (the user may have renamed it).
    #[tokio::test]
    async fn pending_scan_does_not_depend_on_title() {
        let store: Arc<dyn IdempotencyStore> = Arc::new(MemoryIdempotencyStore::default());
        let started = Utc::now() - ChronoDuration::seconds(30);
        let scoped = format!("notion:work/{DS}/k-r");
        store
            .put(
                &scoped,
                KeyState::Pending {
                    started_at: started,
                },
            )
            .await
            .unwrap();
        let (server, c) = setup_with(
            false,
            NotionOptions::default(),
            Duration::from_secs(30),
            Some(store),
        )
        .await;
        let renamed = "c0000000-0000-4000-8000-0000000000c1";
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .and(body_partial_json(
                json!({ "filter": { "timestamp": "created_time" } }),
            ))
            .respond_with(list(json!([page_json(
                renamed,
                "2026-11-08T10:00:00.000Z"
            )])))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/blocks/{renamed}/children")))
            .respond_with(list(json!([marker_block("b", "atrium-key: k-r")])))
            .mount(&server)
            .await;
        let mut d = draft(&c);
        d.title = "Original title".into();
        let t = c.create_task(&d, "k-r").await.unwrap();
        assert_eq!(t.source.external_id, renamed);
    }

    /// #4: a page synced before and missing from a later full sync is
    /// reported as removed, and check_pages explains why.
    #[tokio::test]
    async fn reconcile_reports_vanished_pages() {
        let (server, c) = setup(true).await;
        let (kept, deleted, moved, trashed) = (
            "c0000000-0000-4000-8000-0000000000d0",
            "c0000000-0000-4000-8000-0000000000d1",
            "c0000000-0000-4000-8000-0000000000d2",
            "c0000000-0000-4000-8000-0000000000d3",
        );
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .respond_with(list(json!([page_json(kept, "2026-11-08T09:00:00.000Z")])))
            .mount(&server)
            .await;
        let container = c.container("work", DS);
        let changes = c
            .reconcile(&container, &[kept.into(), deleted.replace('-', "")])
            .await
            .unwrap();
        assert_eq!(changes.upserted.len(), 1);
        let removed: Vec<_> = changes
            .removed
            .iter()
            .map(|r| r.external_id.as_str())
            .collect();
        assert_eq!(removed, [deleted]);

        Mock::given(method("GET"))
            .and(path(format!("/v1/pages/{deleted}")))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({
                "object": "error", "status": 404, "code": "object_not_found", "message": "gone"
            })))
            .mount(&server)
            .await;
        let mut elsewhere = page_json(moved, "2026-11-08T09:00:00.000Z");
        elsewhere["parent"] = json!({ "type": "data_source_id",
            "data_source_id": "d5000000-0000-4000-8000-0000000000ee", "database_id": "x" });
        Mock::given(method("GET"))
            .and(path(format!("/v1/pages/{moved}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(elsewhere))
            .mount(&server)
            .await;
        let mut binned = page_json(trashed, "2026-11-08T09:00:00.000Z");
        binned["in_trash"] = true.into();
        Mock::given(method("GET"))
            .and(path(format!("/v1/pages/{trashed}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(binned))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/pages/{kept}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(page_json(kept, "2026-11-08T09:00:00.000Z")),
            )
            .mount(&server)
            .await;
        let checks = c
            .check_pages(
                &container,
                &[deleted.into(), moved.into(), trashed.into(), kept.into()],
            )
            .await
            .unwrap();
        assert!(matches!(checks[0].1, PageCheck::Gone));
        assert!(matches!(
            &checks[1].1,
            PageCheck::Moved { data_source_id: Some(d) } if d == "d5000000-0000-4000-8000-0000000000ee"
        ));
        assert!(matches!(checks[2].1, PageCheck::Trashed));
        assert!(matches!(checks[3].1, PageCheck::Live(_)));
    }

    /// #6: relations with `has_more` and people lists at the 25-entry limit
    /// are completed from the paginated property endpoint.
    #[tokio::test]
    async fn truncated_relations_and_people_are_completed() {
        let (server, c) = setup(true).await;
        const PROJECT_PAGE: &str = "b0000000-0000-4000-8000-00000000a001";
        const ALEX: &str = "a5000000-0000-4000-8000-000000000001";
        let page_id = "c0000000-0000-4000-8000-0000000000f9";
        let mut page = page_json(page_id, "2026-11-08T09:00:00.000Z");
        let others: Vec<Value> = (0..25)
            .map(|i| json!({ "object": "user", "id": format!("a5000000-0000-4000-8000-0000000001{i:02}") }))
            .collect();
        page["properties"]["Owner"]["people"] = Value::Array(others.clone());
        page["properties"]["Project"] = json!({ "id": "pj%3A1", "type": "relation",
            "relation": [{ "id": "b0000000-0000-4000-8000-00000000ff00" }], "has_more": true });
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{DS}/query")))
            .respond_with(list(json!([page])))
            .mount(&server)
            .await;
        let item =
            |kind: &str, v: Value| json!({ "object": "property_item", "type": kind, kind: v });
        // Relation: two pages of property items; the project is on the second.
        Mock::given(method("GET"))
            .and(path(format!("/v1/pages/{page_id}/properties/pj%3A1")))
            .and(query_param("start_cursor", "r2"))
            .respond_with(list(json!([item(
                "relation",
                json!({ "id": PROJECT_PAGE })
            )])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/pages/{page_id}/properties/pj%3A1")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "list", "type": "property_item", "has_more": true, "next_cursor": "r2",
                "results": [item("relation", json!({ "id": "b0000000-0000-4000-8000-00000000ff00" }))]
            })))
            .mount(&server)
            .await;
        // People: the 26th person is the one the directory knows.
        let mut all: Vec<Value> = others.iter().map(|u| item("people", u.clone())).collect();
        all.push(item("people", json!({ "object": "user", "id": ALEX })));
        Mock::given(method("GET"))
            .and(path(format!("/v1/pages/{page_id}/properties/ow%3A1")))
            .respond_with(list(Value::Array(all)))
            .mount(&server)
            .await;

        let mut dir = Directory::default();
        dir.people.push(atrium_core::model::Person {
            id: "alex".into(),
            name: "Alex".into(),
            aliases: vec![],
            emails: vec![],
            identities: vec![atrium_core::model::Identity {
                connector: "notion".into(),
                account: "work".into(),
                external_id: ALEX.into(),
            }],
        });
        dir.projects.push(Project {
            id: "apollo".into(),
            name: "Apollo".into(),
            aliases: vec![],
            keywords: vec![],
            page: Some(SourceRef {
                container: c.container("work", "workspace"),
                external_id: PROJECT_PAGE.into(),
            }),
            task_containers: vec![],
            calendar_containers: vec![],
            people: vec![],
        });
        c.set_directory(dir);
        let changes = c
            .task_changes(&c.container("work", DS), None)
            .await
            .unwrap();
        let t = &changes.upserted[0];
        assert_eq!(t.project.as_deref(), Some("apollo"));
        assert_eq!(t.assignees.len(), 26);
        assert!(t.assignees.contains(&"alex".to_owned()));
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
