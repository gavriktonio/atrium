//! An invented Notion workspace for tests: pages, databases and rows, by
//! account, with failures and unshared objects on demand.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;

use async_trait::async_trait;
use atrium_notion::NotionError;
use atrium_notion::content::{ChildKind, ChildRef, RenderLimits, Rendered};
use chrono::{DateTime, Utc};

use super::source::{DatabaseNode, NodeParent, NotionPages, PageNode};

mod writes;
pub use writes::Kind;

/// A made-up id: `a0000000-0000-4000-8000-<n as 12 hex digits>`.
pub fn uid(n: u64) -> String {
    format!("a0000000-0000-4000-8000-{n:012x}")
}

pub fn t(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

pub const T0: &str = "2026-11-01T10:00:00Z";

#[derive(Clone)]
struct FakePage {
    node: PageNode,
    body: String,
    children: Vec<ChildRef>,
}

/// A database and its rows' page ids.
type FakeDb = (DatabaseNode, Vec<String>);

#[derive(Default)]
pub struct FakeNotion {
    accounts: Vec<String>,
    read_only: HashSet<String>,
    pages: Mutex<HashMap<(String, String), FakePage>>,
    /// Database id → node, and its data source's rows (page ids).
    dbs: Mutex<HashMap<(String, String), FakeDb>>,
    /// Ids whose reads fail with a 502.
    pub failing: Mutex<HashSet<String>>,
    /// Ids Notion answers 404 for.
    pub unshared: Mutex<HashSet<String>>,
    pub renders: Mutex<Vec<String>>,
    pub writes: Mutex<Vec<(String, String, String, String)>>,
    /// Knowledge writes ([`super::write::NotionWrites`]).
    pub kb: writes::State,
}

fn api_error(status: u16, code: &str) -> anyhow::Error {
    NotionError::Api {
        status,
        code: code.into(),
        message: "invented".into(),
        committed_resource_id: None,
    }
    .into()
}

impl FakeNotion {
    pub fn new(accounts: &[&str]) -> Self {
        Self {
            accounts: accounts.iter().map(|a| a.to_string()).collect(),
            ..Self::default()
        }
    }

    pub fn read_only(mut self, account: &str) -> Self {
        self.read_only.insert(account.into());
        self
    }

    fn check(&self, id: &str) -> anyhow::Result<()> {
        if self.failing.lock().unwrap().contains(id) {
            return Err(api_error(502, "bad_gateway"));
        }
        if self.unshared.lock().unwrap().contains(id) {
            return Err(api_error(404, "object_not_found"));
        }
        Ok(())
    }

    fn node(id: &str, title: &str, parent: NodeParent, edited: &str) -> PageNode {
        PageNode {
            id: id.into(),
            title: title.into(),
            url: Some(format!("https://www.notion.so/{}", id.replace('-', ""))),
            last_edited: t(edited),
            trashed: false,
            parent,
            properties: BTreeMap::new(),
            types: BTreeMap::from([("Name".to_owned(), "title".to_owned())]),
        }
    }

    fn add_child(&self, account: &str, parent: &str, child: ChildRef) {
        if let Some(p) = self
            .pages
            .lock()
            .unwrap()
            .get_mut(&(account.into(), parent.into()))
        {
            p.children.push(child);
        }
    }

    /// A page at the top of the workspace (or of nothing known).
    pub fn page(&self, account: &str, id: &str, title: &str, body: &str) -> &Self {
        self.pages.lock().unwrap().insert(
            (account.into(), id.into()),
            FakePage {
                node: Self::node(id, title, NodeParent::Workspace, T0),
                body: body.into(),
                children: Vec::new(),
            },
        );
        self
    }

    /// A sub-page of `parent`.
    pub fn sub_page(
        &self,
        account: &str,
        parent: &str,
        id: &str,
        title: &str,
        body: &str,
    ) -> &Self {
        self.pages.lock().unwrap().insert(
            (account.into(), id.into()),
            FakePage {
                node: Self::node(id, title, NodeParent::Page(parent.into()), T0),
                body: body.into(),
                children: Vec::new(),
            },
        );
        self.add_child(
            account,
            parent,
            ChildRef {
                kind: ChildKind::Page,
                id: id.into(),
                title: title.into(),
            },
        );
        self
    }

    /// A database with one data source (`ds`), on page `parent` if given.
    pub fn database(
        &self,
        account: &str,
        parent: Option<&str>,
        id: &str,
        ds: &str,
        name: &str,
    ) -> &Self {
        self.dbs.lock().unwrap().insert(
            (account.into(), id.into()),
            (
                DatabaseNode {
                    id: id.into(),
                    name: name.into(),
                    trashed: false,
                    data_sources: vec![ds.into()],
                },
                Vec::new(),
            ),
        );
        if let Some(p) = parent {
            self.add_child(
                account,
                p,
                ChildRef {
                    kind: ChildKind::Database,
                    id: id.into(),
                    title: name.into(),
                },
            );
        }
        self
    }

    /// A row of database `db` with properties `(name, type, values)`.
    pub fn row(
        &self,
        account: &str,
        db: &str,
        id: &str,
        title: &str,
        props: &[(&str, &str, &[&str])],
        body: &str,
    ) -> &Self {
        let ds = {
            let mut dbs = self.dbs.lock().unwrap();
            let (node, rows) = dbs.get_mut(&(account.into(), db.into())).expect("database");
            rows.push(id.into());
            node.data_sources[0].clone()
        };
        let mut node = Self::node(
            id,
            title,
            NodeParent::DataSource {
                data_source_id: ds,
                database_id: Some(db.into()),
            },
            T0,
        );
        for (name, kind, values) in props {
            node.types.insert(name.to_string(), kind.to_string());
            let values: Vec<String> = values.iter().map(|v| v.to_string()).collect();
            if !values.is_empty() {
                node.properties.insert(name.to_string(), values);
            }
        }
        self.pages.lock().unwrap().insert(
            (account.into(), id.into()),
            FakePage {
                node,
                body: body.into(),
                children: Vec::new(),
            },
        );
        self
    }

    /// Changes a page's body (and title) and edit time.
    pub fn edit(
        &self,
        account: &str,
        id: &str,
        title: Option<&str>,
        body: &str,
        at: &str,
    ) -> &Self {
        let mut pages = self.pages.lock().unwrap();
        let p = pages.get_mut(&(account.into(), id.into())).expect("page");
        p.body = body.into();
        p.node.last_edited = t(at);
        if let Some(t) = title {
            p.node.title = t.into();
        }
        self
    }

    /// Changes one property of a row.
    pub fn set_property(&self, account: &str, id: &str, name: &str, values: &[&str], at: &str) {
        let mut pages = self.pages.lock().unwrap();
        let p = pages.get_mut(&(account.into(), id.into())).expect("page");
        p.node
            .properties
            .insert(name.into(), values.iter().map(|v| v.to_string()).collect());
        p.node.last_edited = t(at);
    }

    pub fn trash(&self, account: &str, id: &str) {
        let mut pages = self.pages.lock().unwrap();
        pages
            .get_mut(&(account.into(), id.into()))
            .unwrap()
            .node
            .trashed = true;
    }

    /// Removes `child` from `parent`'s content (a move away, or a delete).
    pub fn unlink(&self, account: &str, parent: &str, child: &str) {
        let mut pages = self.pages.lock().unwrap();
        let p = pages.get_mut(&(account.into(), parent.into())).unwrap();
        p.children.retain(|c| c.id != child);
    }

    pub fn renders(&self) -> usize {
        self.renders.lock().unwrap().len()
    }
}

#[async_trait]
impl NotionPages for FakeNotion {
    fn has_account(&self, account: &str) -> bool {
        self.accounts.iter().any(|a| a == account)
    }

    fn is_writable(&self, account: &str) -> bool {
        self.has_account(account) && !self.read_only.contains(account)
    }

    async fn page(&self, account: &str, id: &str) -> anyhow::Result<PageNode> {
        self.check(id)?;
        let pages = self.pages.lock().unwrap();
        match pages.get(&(account.into(), id.into())) {
            Some(p) => Ok(p.node.clone()),
            // A database id asked for as a page.
            None if self
                .dbs
                .lock()
                .unwrap()
                .contains_key(&(account.into(), id.into())) =>
            {
                Err(api_error(400, "validation_error"))
            }
            None => Err(api_error(404, "object_not_found")),
        }
    }

    async fn render(&self, account: &str, id: &str, _: RenderLimits) -> anyhow::Result<Rendered> {
        self.check(id)?;
        self.renders.lock().unwrap().push(id.into());
        let pages = self.pages.lock().unwrap();
        let p = pages
            .get(&(account.into(), id.into()))
            .ok_or_else(|| api_error(404, "object_not_found"))?;
        Ok(Rendered {
            markdown: p.body.clone(),
            blocks: 1,
            truncated: false,
            children: p.children.clone(),
        })
    }

    async fn database(&self, account: &str, id: &str) -> anyhow::Result<DatabaseNode> {
        self.check(id)?;
        let dbs = self.dbs.lock().unwrap();
        dbs.iter()
            .find(|((a, db), (n, _))| {
                a == account && (db == id || n.data_sources.iter().any(|d| d == id))
            })
            .map(|(_, (n, _))| n.clone())
            .ok_or_else(|| api_error(404, "object_not_found"))
    }

    async fn rows(
        &self,
        account: &str,
        data_source_id: &str,
        since: Option<DateTime<Utc>>,
    ) -> anyhow::Result<Vec<PageNode>> {
        self.check(data_source_id)?;
        let ids = {
            let dbs = self.dbs.lock().unwrap();
            dbs.iter()
                .find(|((a, _), (n, _))| {
                    a == account && n.data_sources.iter().any(|d| d == data_source_id)
                })
                .map(|(_, (_, rows))| rows.clone())
                .ok_or_else(|| api_error(404, "object_not_found"))?
        };
        let pages = self.pages.lock().unwrap();
        Ok(ids
            .iter()
            .filter_map(|id| pages.get(&(account.into(), id.clone())))
            .map(|p| p.node.clone())
            .filter(|n| !n.trashed && since.is_none_or(|s| n.last_edited >= s))
            .collect())
    }

    async fn recent_pages(
        &self,
        account: &str,
        since: DateTime<Utc>,
        max: usize,
    ) -> anyhow::Result<Vec<PageNode>> {
        let pages = self.pages.lock().unwrap();
        let mut out: Vec<PageNode> = pages
            .iter()
            .filter(|((a, _), p)| a == account && !p.node.trashed && p.node.last_edited >= since)
            .map(|(_, p)| p.node.clone())
            .collect();
        out.sort_by(|a, b| b.last_edited.cmp(&a.last_edited).then(a.id.cmp(&b.id)));
        out.truncate(max);
        Ok(out)
    }

    async fn block_parent(&self, _: &str, _: &str) -> anyhow::Result<NodeParent> {
        Ok(NodeParent::Other)
    }

    async fn set_text(
        &self,
        account: &str,
        page_id: &str,
        property: &str,
        text: &str,
    ) -> anyhow::Result<()> {
        self.check(page_id)?;
        self.writes.lock().unwrap().push((
            account.into(),
            page_id.into(),
            property.into(),
            text.into(),
        ));
        // The row shows the text now.
        if let Some(p) = self
            .pages
            .lock()
            .unwrap()
            .get_mut(&(account.into(), page_id.into()))
        {
            p.node.properties.insert(property.into(), vec![text.into()]);
        }
        Ok(())
    }
}
