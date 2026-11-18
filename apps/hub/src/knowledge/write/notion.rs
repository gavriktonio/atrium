//! [`NotionWrites`] over the hub's Notion clients: pages and rows created
//! with their body as blocks of the task-body dialect ([`atrium_notion::body`]),
//! bodies read and edited as task bodies are, moves through
//! `POST /v1/pages/{id}/move`, trash through `in_trash`.

use async_trait::async_trait;
use atrium_core::connector::{BodyEdit, PageBody};
use atrium_notion::api::{PropertyValue, write};
use atrium_notion::body;
use atrium_notion::client::Query;
use atrium_notion::schema::{Schema, normalize_id};
use atrium_notion::{NotionClient, NotionError};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Map, Value, json};

use super::{NewParent, NotionWrites, PartialCreate};
use crate::knowledge::NotionKnowledge;

/// Blocks Notion takes in one request.
const CHUNK: usize = 100;

impl NotionKnowledge {
    fn writing_client(&self, account: &str) -> anyhow::Result<&NotionClient> {
        Ok(self.hub().connector().client(account)?)
    }
}

fn parent_json(parent: &NewParent) -> Value {
    match parent {
        NewParent::Page { page_id } => json!({ "type": "page_id", "page_id": page_id }),
        NewParent::DataSource { data_source_id, .. } => {
            json!({ "type": "data_source_id", "data_source_id": data_source_id })
        }
    }
}

#[async_trait]
impl NotionWrites for NotionKnowledge {
    async fn schema(&self, account: &str, data_source_id: &str) -> anyhow::Result<Schema> {
        let ds = self
            .writing_client(account)?
            .retrieve_data_source(data_source_id)
            .await?;
        Ok(Schema::from_data_source(&ds))
    }

    async fn body(&self, account: &str, page_id: &str) -> anyhow::Result<PageBody> {
        let client = self.writing_client(account)?;
        Ok(atrium_notion::connector::page_body(client, page_id).await?)
    }

    async fn create(
        &self,
        account: &str,
        parent: &NewParent,
        title: &str,
        properties: &Map<String, Value>,
        markdown: Option<&str>,
    ) -> anyhow::Result<String> {
        let client = self.writing_client(account)?;
        let mut props = properties.clone();
        let title_name = match parent {
            NewParent::Page { .. } => "title",
            NewParent::DataSource { title_property, .. } => title_property.as_str(),
        };
        props.insert(
            title_name.to_owned(),
            json!({ "title": write::rich_text(title) }),
        );
        let nodes = body::limit_depth(body::parse(markdown.unwrap_or_default()), body::MAX_DEPTH);
        let blocks: Vec<Value> = nodes.iter().map(body::block_json).collect();
        let (first, rest) = blocks.split_at(blocks.len().min(CHUNK));
        let mut req = json!({ "parent": parent_json(parent), "properties": props });
        if !first.is_empty() {
            req["children"] = Value::Array(first.to_vec());
        }
        let page = client.create_page(&req).await?;
        let id = normalize_id(&page.id);
        for chunk in rest.chunks(CHUNK) {
            if let Err(e) = client.append_children(&id, chunk, None).await {
                return Err(PartialCreate {
                    page_id: id,
                    error: e.to_string(),
                }
                .into());
            }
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
        let client = self.writing_client(account)?;
        let want = title.trim();
        match parent {
            NewParent::Page { page_id } => {
                for b in client.block_children_all(page_id).await? {
                    if b.kind == "child_page" && b.child_title().map(str::trim) == Some(want) {
                        let p = client.retrieve_page(&b.id).await?;
                        if p.created_time >= since && !p.is_trashed() {
                            return Ok(Some(normalize_id(&p.id)));
                        }
                    }
                }
                Ok(None)
            }
            NewParent::DataSource { data_source_id, .. } => {
                let q = Query {
                    filter: Some(json!({
                        "timestamp": "created_time",
                        "created_time": { "on_or_after": since.to_rfc3339_opts(SecondsFormat::Secs, true) }
                    })),
                    page_size: Some(100),
                    ..Query::default()
                };
                let rows = client.query_data_source_all(data_source_id, &q).await?;
                Ok(rows
                    .iter()
                    .find(|p| !p.is_trashed() && p.title().trim() == want)
                    .map(|p| normalize_id(&p.id)))
            }
        }
    }

    async fn edit_body(&self, account: &str, page_id: &str, edit: &BodyEdit) -> anyhow::Result<()> {
        let client = self.writing_client(account)?;
        Ok(atrium_notion::connector::edit_body(client, page_id, edit).await?)
    }

    async fn update(
        &self,
        account: &str,
        page_id: &str,
        title: Option<&str>,
        properties: &Map<String, Value>,
    ) -> anyhow::Result<()> {
        let client = self.writing_client(account)?;
        let mut props = properties.clone();
        if let Some(t) = title {
            // Rows name their title property; pages call it `title`.
            let page = client.retrieve_page(page_id).await?;
            let name = page
                .properties
                .iter()
                .find(|(_, v)| matches!(v, PropertyValue::Title(_)))
                .map(|(n, _)| n.clone())
                .unwrap_or_else(|| "title".into());
            props.insert(name, json!({ "title": write::rich_text(t) }));
        }
        client
            .update_page(page_id, &json!({ "properties": props }))
            .await?;
        Ok(())
    }

    async fn move_page(
        &self,
        account: &str,
        page_id: &str,
        parent_page: &str,
    ) -> anyhow::Result<()> {
        self.writing_client(account)?
            .move_page(
                page_id,
                &json!({ "parent": { "type": "page_id", "page_id": parent_page } }),
            )
            .await?;
        Ok(())
    }

    async fn has_children(&self, account: &str, page_id: &str) -> anyhow::Result<bool> {
        let blocks = self
            .writing_client(account)?
            .block_children_all(page_id)
            .await?;
        Ok(blocks
            .iter()
            .any(|b| b.kind == "child_page" || b.kind == "child_database"))
    }

    async fn trash(&self, account: &str, page_id: &str) -> anyhow::Result<()> {
        match self
            .writing_client(account)?
            .update_page(page_id, &json!({ "in_trash": true }))
            .await
        {
            Ok(_) | Err(NotionError::Api { status: 404, .. }) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    //! The Notion requests behind each write, against a mock server.
    //! Invented content only.

    use std::sync::Arc;
    use std::time::Duration;

    use atrium_core::config::Config;
    use atrium_notion::client::ClientOptions;
    use atrium_notion::{NotionClient, NotionConnector, NotionOptions};
    use atrium_store::Db;
    use serde_json::{Value, json};
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    const PAGE: &str = "c0000000-0000-4000-8000-0000000000e1";
    const PARENT: &str = "c0000000-0000-4000-8000-0000000000e0";
    const DS: &str = "d5000000-0000-4000-8000-0000000000e2";

    fn page(id: &str) -> Value {
        let mut p: Value = serde_json::from_str(include_str!(
            "../../../../../connectors/notion/tests/fixtures/page_task.json"
        ))
        .unwrap();
        p["id"] = id.into();
        p
    }

    async fn writer() -> (MockServer, NotionKnowledge) {
        let server = MockServer::start().await;
        let client = NotionClient::with_options(
            "t",
            ClientOptions {
                base_url: server.uri(),
                min_interval: Duration::ZERO,
                ..ClientOptions::default()
            },
        );
        let mut connector = NotionConnector::new(NotionOptions::default());
        connector.add_account("personal", client, vec![]);
        let config = Config::from_yaml(
            "hub: { bind: '127.0.0.1:7410', data_dir: /nonexistent }\n\
             notion: [{ id: personal, token_env: PATH, writable: true }]",
        )
        .unwrap();
        let db = Db::open_in_memory().unwrap();
        let hub = crate::notion::Hub::with_connector(config, connector, db).unwrap();
        (server, NotionKnowledge::new(Arc::new(hub)))
    }

    #[tokio::test]
    async fn rows_and_child_pages_are_created_with_their_title_and_blocks() {
        let (server, w) = writer().await;
        Mock::given(method("POST"))
            .and(path("/v1/pages"))
            .and(body_partial_json(json!({
                "parent": { "type": "data_source_id", "data_source_id": DS },
                "properties": {
                    "Name": { "title": [{ "text": { "content": "Pick a host" } }] },
                    "Status": { "select": { "name": "Proposed" } }
                },
                "children": [{ "type": "paragraph" }]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(page(PAGE)))
            .expect(1)
            .mount(&server)
            .await;
        let parent = NewParent::DataSource {
            data_source_id: DS.into(),
            title_property: "Name".into(),
        };
        let mut props = Map::new();
        props.insert("Status".into(), json!({ "select": { "name": "Proposed" } }));
        let id = w
            .create(
                "personal",
                &parent,
                "Pick a host",
                &props,
                Some("Cheap and close."),
            )
            .await
            .unwrap();
        assert_eq!(id, PAGE);

        // A long body: the first 100 blocks with the page, the rest appended.
        Mock::given(method("POST"))
            .and(path("/v1/pages"))
            .and(body_partial_json(json!({
                "parent": { "type": "page_id", "page_id": PARENT },
                "properties": { "title": { "title": [{ "text": { "content": "Log" } }] } }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(page(PAGE)))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path(format!("/v1/blocks/{PAGE}/children")))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({ "object": "list", "results": [], "next_cursor": null, "has_more": false }),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let md: Vec<String> = (0..150).map(|i| format!("Line {i}.")).collect();
        let parent = NewParent::Page {
            page_id: PARENT.into(),
        };
        w.create(
            "personal",
            &parent,
            "Log",
            &Map::new(),
            Some(&md.join("\n\n")),
        )
        .await
        .unwrap();
        let sent = server.received_requests().await.unwrap();
        let create: Value = serde_json::from_slice(&sent[1].body).unwrap();
        assert_eq!(create["children"].as_array().unwrap().len(), 100);
    }

    #[tokio::test]
    async fn titles_moves_and_trash_use_the_page_endpoints() {
        let (server, w) = writer().await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/pages/{PAGE}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(page(PAGE)))
            .mount(&server)
            .await;
        // The fixture's title property is `Name`.
        Mock::given(method("PATCH"))
            .and(path(format!("/v1/pages/{PAGE}")))
            .and(body_partial_json(json!({
                "properties": { "Name": { "title": [{ "text": { "content": "Renamed" } }] } }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(page(PAGE)))
            .expect(1)
            .mount(&server)
            .await;
        w.update("personal", PAGE, Some("Renamed"), &Map::new())
            .await
            .unwrap();
        Mock::given(method("POST"))
            .and(path(format!("/v1/pages/{PAGE}/move")))
            .and(body_partial_json(
                json!({ "parent": { "type": "page_id", "page_id": PARENT } }),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(page(PAGE)))
            .expect(1)
            .mount(&server)
            .await;
        w.move_page("personal", PAGE, PARENT).await.unwrap();
        Mock::given(method("PATCH"))
            .and(path(format!("/v1/pages/{PAGE}")))
            .and(body_partial_json(json!({ "in_trash": true })))
            .respond_with(ResponseTemplate::new(200).set_body_json(page(PAGE)))
            .expect(1)
            .mount(&server)
            .await;
        w.trash("personal", PAGE).await.unwrap();
        Mock::given(method("GET"))
            .and(path(format!("/v1/blocks/{PAGE}/children")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "object": "list", "next_cursor": null, "has_more": false,
                "results": [
                    { "object": "block", "id": "b1", "type": "paragraph", "paragraph": { "rich_text": [] } },
                    { "object": "block", "id": "b2", "type": "child_page", "child_page": { "title": "Inside" } }
                ]
            })))
            .mount(&server)
            .await;
        assert!(w.has_children("personal", PAGE).await.unwrap());
    }
}
