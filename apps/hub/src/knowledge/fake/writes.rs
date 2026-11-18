//! [`NotionWrites`] for the invented workspace: databases get a schema,
//! writes change the fake pages (so a re-index sees them) and are logged,
//! and the next writes can be made to fail.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use async_trait::async_trait;
use atrium_core::connector::{BodyEdit, PageBody};
use atrium_notion::api::{PropertyKind, PropertySchema, SelectOption};
use atrium_notion::content::{ChildKind, ChildRef};
use atrium_notion::schema::Schema;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

use super::{FakeNotion, FakePage, api_error, uid};
use crate::knowledge::source::NodeParent;
use crate::knowledge::write::{NewParent, NotionWrites};

/// A property type of a fake schema.
#[derive(Debug, Clone, Copy)]
pub enum Kind {
    Title,
    Text,
    Select,
    MultiSelect,
    Status,
    People,
    Relation,
    Checkbox,
    Formula,
}

#[derive(Default)]
pub struct State {
    /// Data source id → schema.
    schemas: Mutex<HashMap<String, Schema>>,
    next: Mutex<u64>,
    /// `op page-or-parent` for every write that reached "Notion".
    pub log: Mutex<Vec<String>>,
    /// The next writes fail with these (status, code); 504 is ambiguous.
    pub fail: Mutex<VecDeque<(u16, &'static str)>>,
    /// The next create lands in Notion but its answer is lost (a timeout).
    pub lose_next_answer: Mutex<bool>,
}

fn option(name: &str) -> SelectOption {
    SelectOption {
        id: Some(format!("opt-{name}")),
        name: name.into(),
        color: None,
    }
}

/// Readable values of an encoded property payload, as the crawl shows them.
fn readable(v: &Value) -> Vec<String> {
    let Some((kind, inner)) = v.as_object().and_then(|o| o.iter().next()) else {
        return Vec::new();
    };
    let text = |arr: &Value| -> String {
        arr.as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["text"]["content"].as_str())
            .collect()
    };
    match kind.as_str() {
        "select" | "status" => inner["name"]
            .as_str()
            .map(str::to_owned)
            .into_iter()
            .collect(),
        "multi_select" => inner
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| o["name"].as_str().map(str::to_owned))
            .collect(),
        "rich_text" => Some(text(inner))
            .filter(|s| !s.is_empty())
            .into_iter()
            .collect(),
        "checkbox" => vec![
            if inner.as_bool() == Some(true) {
                "Yes"
            } else {
                "No"
            }
            .into(),
        ],
        "people" | "relation" => inner
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| o["id"].as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

impl FakeNotion {
    /// Gives data source `ds` a schema: `(name, kind, options)`.
    pub fn schema(&self, ds: &str, name: &str, props: &[(&str, Kind, &[&str])]) -> &Self {
        let properties = props
            .iter()
            .map(|(n, k, opts)| {
                let options: Vec<SelectOption> = opts.iter().map(|o| option(o)).collect();
                let kind = match k {
                    Kind::Title => PropertyKind::Title,
                    Kind::Text => PropertyKind::RichText,
                    Kind::Select => PropertyKind::Select { options },
                    Kind::MultiSelect => PropertyKind::MultiSelect { options },
                    Kind::Status => PropertyKind::Status {
                        options,
                        groups: Vec::new(),
                    },
                    Kind::People => PropertyKind::People,
                    Kind::Relation => PropertyKind::Relation {
                        data_source_id: None,
                        database_id: None,
                    },
                    Kind::Checkbox => PropertyKind::Checkbox,
                    Kind::Formula => PropertyKind::Formula { expression: None },
                };
                PropertySchema {
                    id: format!("p-{n}"),
                    name: (*n).into(),
                    kind,
                }
            })
            .collect();
        self.kb.schemas.lock().unwrap().insert(
            ds.into(),
            Schema {
                data_source_id: ds.into(),
                database_id: None,
                name: name.into(),
                url: None,
                properties,
            },
        );
        self
    }

    /// The body of a fake page.
    pub fn body_of(&self, account: &str, id: &str) -> String {
        self.pages.lock().unwrap()[&(account.to_owned(), id.to_owned())]
            .body
            .clone()
    }

    pub fn page_node(&self, account: &str, id: &str) -> crate::knowledge::source::PageNode {
        self.pages.lock().unwrap()[&(account.to_owned(), id.to_owned())]
            .node
            .clone()
    }

    pub fn kb_log(&self) -> Vec<String> {
        self.kb.log.lock().unwrap().clone()
    }

    fn written(&self, op: &str, id: &str) -> anyhow::Result<()> {
        self.check(id)?;
        if let Some((status, code)) = self.kb.fail.lock().unwrap().pop_front() {
            return Err(api_error(status, code));
        }
        self.kb.log.lock().unwrap().push(format!("{op} {id}"));
        Ok(())
    }

    fn with_page<T>(
        &self,
        account: &str,
        id: &str,
        f: impl FnOnce(&mut FakePage) -> T,
    ) -> anyhow::Result<T> {
        let mut pages = self.pages.lock().unwrap();
        let p = pages
            .get_mut(&(account.to_owned(), id.to_owned()))
            .ok_or_else(|| api_error(404, "object_not_found"))?;
        Ok(f(p))
    }

    /// Unlinks `id` from the page or database it is in.
    fn detach(&self, account: &str, id: &str, parent: &NodeParent) {
        match parent {
            NodeParent::Page(p) => {
                if let Some(pp) = self
                    .pages
                    .lock()
                    .unwrap()
                    .get_mut(&(account.to_owned(), p.clone()))
                {
                    pp.children.retain(|c| c.id != id);
                }
            }
            NodeParent::DataSource { data_source_id, .. } => {
                for ((a, _), (n, rows)) in self.dbs.lock().unwrap().iter_mut() {
                    if a == account && n.data_sources.contains(data_source_id) {
                        rows.retain(|r| r != id);
                    }
                }
            }
            _ => {}
        }
    }
}

#[async_trait]
impl NotionWrites for FakeNotion {
    async fn schema(&self, _account: &str, data_source_id: &str) -> anyhow::Result<Schema> {
        self.check(data_source_id)?;
        self.kb
            .schemas
            .lock()
            .unwrap()
            .get(data_source_id)
            .cloned()
            .ok_or_else(|| api_error(404, "object_not_found"))
    }

    async fn body(&self, account: &str, page_id: &str) -> anyhow::Result<PageBody> {
        self.check(page_id)?;
        self.with_page(account, page_id, |p| {
            let editable = p.children.is_empty();
            PageBody {
                version: atrium_notion::body::version(&p.body),
                markdown: p.body.clone(),
                editable,
                reason: (!editable).then(|| "it has sub-pages or databases".into()),
                truncated: false,
            }
        })
    }

    async fn create(
        &self,
        account: &str,
        parent: &NewParent,
        title: &str,
        properties: &Map<String, Value>,
        markdown: Option<&str>,
    ) -> anyhow::Result<String> {
        self.written("create", parent.id())?;
        let id = {
            let mut n = self.kb.next.lock().unwrap();
            *n += 1;
            uid(0xF000 + *n)
        };
        let node_parent = match parent {
            NewParent::Page { page_id } => NodeParent::Page(page_id.clone()),
            NewParent::DataSource { data_source_id, .. } => {
                let db = self
                    .dbs
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|((a, _), (n, _))| {
                        a == account && n.data_sources.contains(data_source_id)
                    })
                    .map(|((_, db), _)| db.clone());
                NodeParent::DataSource {
                    data_source_id: data_source_id.clone(),
                    database_id: db,
                }
            }
        };
        let mut node = Self::node(&id, title, node_parent, &Utc::now().to_rfc3339());
        for (name, v) in properties {
            let values = readable(v);
            let kind = v
                .as_object()
                .and_then(|o| o.keys().next().cloned())
                .unwrap_or_default();
            node.types.insert(name.clone(), kind);
            if !values.is_empty() {
                node.properties.insert(name.clone(), values);
            }
        }
        self.pages.lock().unwrap().insert(
            (account.into(), id.clone()),
            FakePage {
                node,
                body: markdown.unwrap_or_default().to_owned(),
                children: Vec::new(),
            },
        );
        match parent {
            NewParent::Page { page_id } => self.add_child(
                account,
                page_id,
                ChildRef {
                    kind: ChildKind::Page,
                    id: id.clone(),
                    title: title.into(),
                },
            ),
            NewParent::DataSource { data_source_id, .. } => {
                for ((a, _), (n, rows)) in self.dbs.lock().unwrap().iter_mut() {
                    if a == account && n.data_sources.contains(data_source_id) {
                        rows.push(id.clone());
                    }
                }
            }
        }
        let mut lose = self.kb.lose_next_answer.lock().unwrap();
        if *lose {
            *lose = false;
            return Err(api_error(504, "gateway_timeout"));
        }
        Ok(id)
    }

    async fn find_created(
        &self,
        account: &str,
        parent: &NewParent,
        title: &str,
        since: DateTime<Utc>,
    ) -> anyhow::Result<Option<String>> {
        let want = match parent {
            NewParent::Page { page_id } => NodeParent::Page(page_id.clone()),
            NewParent::DataSource { data_source_id, .. } => {
                let pages = self.pages.lock().unwrap();
                return Ok(pages
                    .iter()
                    .find(|((a, _), p)| {
                        a == account
                            && p.node.title == title
                            && p.node.last_edited >= since
                            && matches!(&p.node.parent, NodeParent::DataSource { data_source_id: d, .. } if d == data_source_id)
                    })
                    .map(|((_, id), _)| id.clone()));
            }
        };
        let pages = self.pages.lock().unwrap();
        Ok(pages
            .iter()
            .find(|((a, _), p)| {
                a == account
                    && p.node.title == title
                    && p.node.parent == want
                    && p.node.last_edited >= since
                    && !p.node.trashed
            })
            .map(|((_, id), _)| id.clone()))
    }

    async fn edit_body(&self, account: &str, page_id: &str, edit: &BodyEdit) -> anyhow::Result<()> {
        if let BodyEdit::Replace {
            markdown,
            base: Some(base),
        } = edit
        {
            let now = self.with_page(account, page_id, |p| p.body.clone())?;
            if *base != atrium_notion::body::version(&now) && *markdown != now {
                return Err(atrium_core::Error::Conflict(
                    "the body changed in Notion since it was read: read it again".into(),
                )
                .into());
            }
        }
        self.written("edit_body", page_id)?;
        self.with_page(account, page_id, |p| {
            match edit {
                BodyEdit::Append { markdown } => {
                    if !p.body.is_empty() {
                        p.body.push_str("\n\n");
                    }
                    p.body.push_str(markdown);
                }
                BodyEdit::Replace { markdown, .. } => p.body = markdown.clone(),
            }
            p.node.last_edited = Utc::now();
        })
    }

    async fn update(
        &self,
        account: &str,
        page_id: &str,
        title: Option<&str>,
        properties: &Map<String, Value>,
    ) -> anyhow::Result<()> {
        self.written("update", page_id)?;
        self.with_page(account, page_id, |p| {
            if let Some(t) = title {
                p.node.title = t.into();
            }
            for (name, v) in properties {
                let values = readable(v);
                if values.is_empty() {
                    p.node.properties.remove(name);
                } else {
                    p.node.properties.insert(name.clone(), values);
                }
            }
            p.node.last_edited = Utc::now();
        })
    }

    async fn move_page(
        &self,
        account: &str,
        page_id: &str,
        parent_page: &str,
    ) -> anyhow::Result<()> {
        self.written("move", page_id)?;
        let (old, title) = self.with_page(account, page_id, |p| {
            let old = std::mem::replace(&mut p.node.parent, NodeParent::Page(parent_page.into()));
            p.node.last_edited = Utc::now();
            (old, p.node.title.clone())
        })?;
        self.detach(account, page_id, &old);
        self.add_child(
            account,
            parent_page,
            ChildRef {
                kind: ChildKind::Page,
                id: page_id.into(),
                title,
            },
        );
        Ok(())
    }

    async fn has_children(&self, account: &str, page_id: &str) -> anyhow::Result<bool> {
        self.with_page(account, page_id, |p| !p.children.is_empty())
    }

    async fn trash(&self, account: &str, page_id: &str) -> anyhow::Result<()> {
        self.written("trash", page_id)?;
        let parent = self.with_page(account, page_id, |p| p.node.parent.clone())?;
        // Sub-pages go with it, as in Notion.
        let mut stack = vec![page_id.to_owned()];
        let mut pages = self.pages.lock().unwrap();
        while let Some(id) = stack.pop() {
            if let Some(p) = pages.get_mut(&(account.to_owned(), id)) {
                p.node.trashed = true;
                stack.extend(p.children.iter().map(|c| c.id.clone()));
            }
        }
        drop(pages);
        self.detach(account, page_id, &parent);
        Ok(())
    }
}
