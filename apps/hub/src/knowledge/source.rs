//! What the knowledge crawl reads from Notion ([`NotionPages`]), with the
//! real implementation over the hub's Notion clients ([`NotionKnowledge`])
//! and fakes in tests.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use atrium_notion::api::{Page, Parent, PropertyValue, write};
use atrium_notion::client::Query;
use atrium_notion::content::{self, RenderLimits, Rendered};
use atrium_notion::knowledge::{readable_value, type_name};
use atrium_notion::schema::normalize_id;
use atrium_notion::{NotionClient, NotionError};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::json;

/// Where a page sits in Notion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeParent {
    Page(String),
    /// A database row.
    DataSource {
        data_source_id: String,
        database_id: Option<String>,
    },
    /// A block (a column, a toggle, ...) of some page.
    Block(String),
    Workspace,
    Other,
}

impl NodeParent {
    fn from_api(p: &Parent) -> Self {
        match p {
            Parent::PageId { page_id } => Self::Page(normalize_id(page_id)),
            Parent::DataSourceId {
                data_source_id,
                database_id,
            } => Self::DataSource {
                data_source_id: normalize_id(data_source_id),
                database_id: database_id.as_deref().map(normalize_id),
            },
            Parent::DatabaseId { database_id } => Self::DataSource {
                data_source_id: normalize_id(database_id),
                database_id: Some(normalize_id(database_id)),
            },
            Parent::BlockId { block_id } => Self::Block(normalize_id(block_id)),
            Parent::Workspace { .. } => Self::Workspace,
            Parent::Other => Self::Other,
        }
    }
}

/// A page or database row, as the crawl needs it.
#[derive(Debug, Clone)]
pub struct PageNode {
    /// Normalized (hyphenated, lower-case).
    pub id: String,
    pub title: String,
    pub url: Option<String>,
    pub last_edited: DateTime<Utc>,
    pub trashed: bool,
    pub parent: NodeParent,
    /// Property name → readable values; relations are page ids. The title
    /// and empty values are left out.
    pub properties: BTreeMap<String, Vec<String>>,
    /// Property name → Notion type (`relation`, `checkbox`, ...), for every
    /// property, set or not.
    pub types: BTreeMap<String, String>,
}

impl PageNode {
    pub fn from_page(p: &Page) -> Self {
        let mut properties = BTreeMap::new();
        let mut types = BTreeMap::new();
        for (name, v) in &p.properties {
            types.insert(name.clone(), type_name(v).to_owned());
            if matches!(v, PropertyValue::Title(_)) {
                continue;
            }
            let values = readable_value(v);
            if !values.is_empty() {
                properties.insert(name.clone(), values);
            }
        }
        Self {
            id: normalize_id(&p.id),
            title: p.title().trim().to_owned(),
            url: p.url.clone(),
            last_edited: p.last_edited_time,
            trashed: p.is_trashed(),
            parent: NodeParent::from_api(&p.parent),
            properties,
            types,
        }
    }

    pub fn edited(&self) -> String {
        self.last_edited
            .to_rfc3339_opts(SecondsFormat::Millis, true)
    }
}

/// A database (container of one or more data sources).
#[derive(Debug, Clone)]
pub struct DatabaseNode {
    /// The database id (or the data source id, when only that is known).
    pub id: String,
    pub name: String,
    pub trashed: bool,
    /// Normalized data source ids.
    pub data_sources: Vec<String>,
}

/// Where knowledge comes from: Notion, or a fake in tests. Every id is
/// passed normalized.
#[async_trait]
pub trait NotionPages: Send + Sync {
    /// The account is configured.
    fn has_account(&self, account: &str) -> bool;
    /// The account may be written (source rows' status).
    fn is_writable(&self, account: &str) -> bool;
    async fn page(&self, account: &str, id: &str) -> anyhow::Result<PageNode>;
    /// The page's content as Markdown, with its child pages and databases.
    async fn render(
        &self,
        account: &str,
        id: &str,
        limits: RenderLimits,
    ) -> anyhow::Result<Rendered>;
    /// A database by its database id or one of its data source ids.
    async fn database(&self, account: &str, id: &str) -> anyhow::Result<DatabaseNode>;
    /// A data source's rows, all or those edited at or after `since`.
    async fn rows(
        &self,
        account: &str,
        data_source_id: &str,
        since: Option<DateTime<Utc>>,
    ) -> anyhow::Result<Vec<PageNode>>;
    /// Pages edited at or after `since`, most recent first, at most `max`.
    async fn recent_pages(
        &self,
        account: &str,
        since: DateTime<Utc>,
        max: usize,
    ) -> anyhow::Result<Vec<PageNode>>;
    /// The parent of a block.
    async fn block_parent(&self, account: &str, block_id: &str) -> anyhow::Result<NodeParent>;
    /// Sets a text property of a page. Only the outbox sender calls this.
    async fn set_text(
        &self,
        account: &str,
        page_id: &str,
        property: &str,
        text: &str,
    ) -> anyhow::Result<()>;
}

/// Notion says the object does not exist for this integration (deleted, or
/// never shared with it), or is not of the kind asked for.
pub fn is_missing(e: &anyhow::Error) -> bool {
    match e.downcast_ref::<NotionError>() {
        Some(NotionError::Api { status, code, .. }) => {
            *status == 404 || code == "object_not_found" || code == "validation_error"
        }
        _ => false,
    }
}

/// Notion refused for lack of access (403, or 404 for an unshared page).
pub fn is_unshared(e: &anyhow::Error) -> bool {
    match e.downcast_ref::<NotionError>() {
        Some(NotionError::Api { status, code, .. }) => {
            *status == 403
                || *status == 404
                || code == "object_not_found"
                || code == "restricted_resource"
        }
        _ => false,
    }
}

/// [`NotionPages`] over the hub's Notion clients. Page content comes from
/// the Markdown endpoint; an account where that endpoint is refused (an
/// older API, a 400) falls back to the block renderer for the rest of the
/// run (ADR 0040).
pub struct NotionKnowledge {
    hub: Arc<crate::notion::Hub>,
    blocks_only: Mutex<HashSet<String>>,
}

impl NotionKnowledge {
    pub fn new(hub: Arc<crate::notion::Hub>) -> Self {
        Self {
            hub,
            blocks_only: Mutex::new(HashSet::new()),
        }
    }

    fn client(&self, account: &str) -> anyhow::Result<&NotionClient> {
        Ok(self.hub.connector().client(account)?)
    }

    /// The hub it reads (and, for [`super::write`], writes) through.
    pub(crate) fn hub(&self) -> &Arc<crate::notion::Hub> {
        &self.hub
    }
}

#[async_trait]
impl NotionPages for NotionKnowledge {
    fn has_account(&self, account: &str) -> bool {
        self.client(account).is_ok()
    }

    fn is_writable(&self, account: &str) -> bool {
        self.hub.is_writable(account)
    }

    async fn page(&self, account: &str, id: &str) -> anyhow::Result<PageNode> {
        let p = self.client(account)?.retrieve_page(id).await?;
        Ok(PageNode::from_page(&p))
    }

    async fn render(
        &self,
        account: &str,
        id: &str,
        limits: RenderLimits,
    ) -> anyhow::Result<Rendered> {
        let client = self.client(account)?;
        let blocks_only = self
            .blocks_only
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(account);
        if !blocks_only {
            match content::render_markdown_endpoint(client, id, limits).await {
                Ok(r) => return Ok(r),
                Err(NotionError::Api { status, code, .. })
                    if status == 400 || code == "invalid_request_url" =>
                {
                    tracing::warn!(
                        %account, %code,
                        "kb: the Markdown endpoint is refused; rendering block by block"
                    );
                    self.blocks_only
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(account.to_owned());
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(content::render_page(client, id, limits).await?)
    }

    async fn database(&self, account: &str, id: &str) -> anyhow::Result<DatabaseNode> {
        let client = self.client(account)?;
        match client.retrieve_database(id).await {
            Ok(db) => Ok(DatabaseNode {
                id: normalize_id(&db.id),
                name: db.name().trim().to_owned(),
                trashed: db.in_trash,
                data_sources: db
                    .data_sources
                    .iter()
                    .map(|d| normalize_id(&d.id))
                    .collect(),
            }),
            Err(e) => {
                let e = anyhow::Error::from(e);
                if !is_missing(&e) {
                    return Err(e);
                }
                // Perhaps a data source id.
                let ds = client.retrieve_data_source(id).await?;
                Ok(DatabaseNode {
                    id: normalize_id(ds.database_id().unwrap_or(&ds.id)),
                    name: ds.name().trim().to_owned(),
                    trashed: ds.in_trash,
                    data_sources: vec![normalize_id(&ds.id)],
                })
            }
        }
    }

    async fn rows(
        &self,
        account: &str,
        data_source_id: &str,
        since: Option<DateTime<Utc>>,
    ) -> anyhow::Result<Vec<PageNode>> {
        let query = Query {
            filter: since.map(|t| {
                json!({
                    "timestamp": "last_edited_time",
                    "last_edited_time": { "on_or_after": t.to_rfc3339_opts(SecondsFormat::Secs, true) }
                })
            }),
            sorts: vec![json!({ "timestamp": "last_edited_time", "direction": "descending" })],
            page_size: Some(100),
            ..Query::default()
        };
        let rows = self
            .client(account)?
            .query_data_source_all(data_source_id, &query)
            .await?;
        Ok(rows.iter().map(PageNode::from_page).collect())
    }

    async fn recent_pages(
        &self,
        account: &str,
        since: DateTime<Utc>,
        max: usize,
    ) -> anyhow::Result<Vec<PageNode>> {
        let client = self.client(account)?;
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = client
                .search_page(Some("page"), cursor.as_deref(), 100)
                .await?;
            for r in page.results {
                let atrium_notion::api::SearchResult::Page(p) = r else {
                    continue;
                };
                if p.last_edited_time < since || out.len() >= max {
                    return Ok(out);
                }
                out.push(PageNode::from_page(&p));
            }
            match (page.has_more, page.next_cursor) {
                (true, Some(c)) => cursor = Some(c),
                _ => return Ok(out),
            }
        }
    }

    async fn block_parent(&self, account: &str, block_id: &str) -> anyhow::Result<NodeParent> {
        let b = self.client(account)?.retrieve_block(block_id).await?;
        Ok(b.parent
            .as_ref()
            .map_or(NodeParent::Other, NodeParent::from_api))
    }

    async fn set_text(
        &self,
        account: &str,
        page_id: &str,
        property: &str,
        text: &str,
    ) -> anyhow::Result<()> {
        self.client(account)?
            .update_page(
                page_id,
                &json!({ "properties": { property: { "rich_text": write::rich_text(text) } } }),
            )
            .await?;
        Ok(())
    }
}
