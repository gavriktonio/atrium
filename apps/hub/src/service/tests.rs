//! The task, project, suggestion, search and event routes and the MCP tools,
//! end to end through the router, against a mocked Notion with a writable
//! `personal` account and a read-only `work` account. Invented data only.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use atrium_core::api::{HubEvent, WriteStatus, database_ref, task_ref};
use atrium_core::config::Config;
use atrium_core::model::{
    ContainerRef, Identity, Person, Priority, Project, SourceRef, Task, TaskSize, TaskStatus,
};
use atrium_notion::client::ClientOptions;
use atrium_notion::content::{RenderLimits, Rendered};
use atrium_notion::{NotionClient, NotionConnector, NotionOptions};
use atrium_store::Db;
use atrium_store::outbox::Status;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use chrono::{NaiveDate, Utc};
use chrono_tz::Tz;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::api::{Api, routes};
use crate::knowledge::{Knowledge, PageInfo, PageSource};
use crate::registry::{Registry, Target};
use crate::tokens::Scope;

const TOKEN: &str = "test-token-0123456789";
/// The personal task database (the fixture data source).
const DS: &str = "d5000000-0000-4000-8000-000000000001";
/// The work task database (read-only account).
const WORK_DS: &str = "d5000000-0000-4000-8000-0000000000f0";
const NEW_PAGE: &str = "c0000000-0000-4000-8000-0000000000a1";
const OLD_PAGE: &str = "c0000000-0000-4000-8000-0000000000b1";
const HOME_PAGE: &str = "a0000000-0000-4000-8000-00000000000a";
const HARBOR_PAGE: &str = "a0000000-0000-4000-8000-0000000000ff";

fn fixture_page(id: &str) -> Value {
    let mut p: Value = serde_json::from_str(include_str!(
        "../../../../connectors/notion/tests/fixtures/page_task.json"
    ))
    .unwrap();
    p["id"] = id.into();
    p["url"] = format!("https://www.notion.so/{}", id.replace('-', "")).into();
    p["last_edited_time"] = "2026-11-08T10:00:00.000Z".into();
    p
}

fn container(account: &str, id: &str) -> ContainerRef {
    ContainerRef {
        connector: "notion".into(),
        account: account.into(),
        container_id: id.into(),
    }
}

fn task(c: &ContainerRef, id: &str, title: &str, due: Option<NaiveDate>) -> Task {
    Task {
        source: SourceRef {
            container: c.clone(),
            external_id: id.into(),
        },
        title: title.into(),
        status: Some(TaskStatus::Todo),
        priority: None,
        due,
        project: None,
        assignees: vec!["anton".into()],
        size: None,
        parent: None,
        subtasks: vec![],
        blocked_by: vec![],
        blocking: vec![],
        url: None,
        updated_at: "2026-11-01T10:00:00Z".parse().unwrap(),
        created_at: None,
        extra: Default::default(),
        status_option: None,
        properties: Default::default(),
    }
}

fn project(id: &str, account: &str, page: &str, targets: Vec<ContainerRef>) -> Project {
    Project {
        id: id.into(),
        name: id.to_uppercase(),
        aliases: vec![],
        keywords: vec![],
        page: Some(SourceRef {
            container: container(account, "workspace"),
            external_id: page.into(),
        }),
        task_containers: targets,
        calendar_containers: vec![],
        people: vec!["anton".into()],
    }
}

fn person(id: &str, accounts: &[&str]) -> Person {
    Person {
        id: id.into(),
        name: id.to_uppercase(),
        aliases: vec![],
        emails: vec![],
        identities: accounts
            .iter()
            .map(|a| Identity {
                connector: "notion".into(),
                account: (*a).into(),
                external_id: format!("b0000000-0000-4000-8000-{id:0>12}"),
            })
            .collect(),
    }
}

/// Invented project pages for the knowledge base.
struct Pages;

#[async_trait]
impl PageSource for Pages {
    fn has_account(&self, _: &str) -> bool {
        true
    }

    async fn page(&self, _: &str, page_id: &str) -> anyhow::Result<PageInfo> {
        let title = if page_id == HOME_PAGE {
            "Home"
        } else {
            "Harbor"
        };
        Ok(PageInfo {
            title: title.into(),
            url: Some(format!(
                "https://www.notion.so/{}",
                page_id.replace('-', "")
            )),
            last_edited: "2026-11-01T10:00:00Z".parse().unwrap(),
            trashed: false,
        })
    }

    async fn render(&self, _: &str, page_id: &str, _: RenderLimits) -> anyhow::Result<Rendered> {
        let markdown = if page_id == HOME_PAGE {
            "# Home\n\nThe roof launch plan: fix the gutter before winter."
        } else {
            "# Harbor\n\nThe berth pricing launch is planned for March."
        };
        Ok(Rendered {
            markdown: markdown.into(),
            blocks: 1,
            truncated: false,
        })
    }
}

struct Setup {
    server: MockServer,
    db: Db,
    api: Arc<Api>,
    personal: ContainerRef,
    work: ContainerRef,
    today: NaiveDate,
}

impl Setup {
    fn app(&self) -> Router {
        routes(self.api.clone())
    }

    fn token(&self, name: &str, scopes: &[&str]) -> String {
        let scopes: Vec<Scope> = scopes.iter().map(|s| s.parse().unwrap()).collect();
        self.api.tokens.create(name, &scopes, None).unwrap().token
    }

    async fn call(
        &self,
        method: &str,
        uri: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        let req = match body {
            Some(b) => req
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(b.to_string())),
            None => req.body(Body::empty()),
        }
        .unwrap();
        let res = self.app().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// One MCP JSON-RPC request over Streamable HTTP; returns the `result`
    /// (or the whole message for a protocol error).
    async fn mcp(&self, token: &str, id: u64, method: &str, params: Value) -> (StatusCode, Value) {
        self.mcp_from(None, token, id, method, params).await
    }

    /// Like [`Self::mcp`], sent with an `Origin` header (as a browser does).
    async fn mcp_from(
        &self,
        origin: Option<&str>,
        token: &str,
        id: u64,
        method: &str,
        params: Value,
    ) -> (StatusCode, Value) {
        let body = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let mut req = Request::post("/mcp")
            .header(header::HOST, "hermes-live:7410")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-06-18");
        if let Some(o) = origin {
            req = req.header(header::ORIGIN, o);
        }
        let req = req.body(Body::from(body.to_string())).unwrap();
        let res = self.app().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let msg: Value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        match msg.get("result") {
            Some(r) => (status, r.clone()),
            None => (status, msg),
        }
    }

    fn audited_actor(&self) -> Value {
        let audit = self.db.recent_audit(1).unwrap();
        audit[0].detail.as_ref().unwrap()["actor"].clone()
    }

    async fn requests(&self, verb: &str, p: &str) -> usize {
        let reqs = self.server.received_requests().await.unwrap();
        reqs.iter()
            .filter(|r| r.method.as_str() == verb && r.url.path() == p)
            .count()
    }

    fn work_ref(&self) -> String {
        task_ref(&SourceRef {
            container: self.work.clone(),
            external_id: "c0000000-0000-4000-8000-0000000000c1".into(),
        })
    }

    fn old_ref(&self) -> String {
        task_ref(&SourceRef {
            container: self.personal.clone(),
            external_id: OLD_PAGE.into(),
        })
    }
}

async fn setup() -> Setup {
    let server = MockServer::start().await;
    let ds: Value = serde_json::from_str(include_str!(
        "../../../../connectors/notion/tests/fixtures/data_source_tasks.json"
    ))
    .unwrap();
    Mock::given(method("GET"))
        .and(path(format!("/v1/data_sources/{DS}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(ds))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/v1/data_sources/{DS}/query")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "results": [], "next_cursor": null, "has_more": false
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/pages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(fixture_page(NEW_PAGE)))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/pages/{NEW_PAGE}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(fixture_page(NEW_PAGE)))
        .mount(&server)
        .await;
    let mut undated = fixture_page(OLD_PAGE);
    undated["properties"]["Deadline"]["date"] = Value::Null;
    Mock::given(method("PATCH"))
        .and(path(format!("/v1/pages/{OLD_PAGE}")))
        .and(body_partial_json(
            json!({ "properties": { "Deadline": { "date": null } } }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(undated))
        .mount(&server)
        .await;

    let client = || {
        NotionClient::with_options(
            "t",
            ClientOptions {
                base_url: server.uri(),
                min_interval: Duration::ZERO,
                ..ClientOptions::default()
            },
        )
    };
    let mut connector = NotionConnector::new(NotionOptions::default());
    connector.add_account("personal", client(), vec![]);
    connector.add_account_with("work", client(), vec![], false);
    let yaml = include_str!("../../../../connectors/notion/tests/fixtures/mapping_tasks.yaml");
    let mapping = |y: String| atrium_core::mapping::Mapping::from_yaml(&y).unwrap();
    connector
        .add_mapping(mapping(yaml.replace("notion:work/", "notion:personal/")))
        .unwrap();
    connector
        .add_mapping(mapping(yaml.replace(DS, WORK_DS)))
        .unwrap();
    let personal = connector.container("personal", DS);
    let work = connector.container("work", WORK_DS);
    let config = Config::from_yaml(
        "hub: { bind: '127.0.0.1:7410', data_dir: /nonexistent }\n\
         notion: [{ id: personal, token_env: PATH, writable: true },\n\
                  { id: work, token_env: PATH, writable: false }]",
    )
    .unwrap();
    let db = Db::open_in_memory().unwrap();
    crate::migrate(&db).unwrap();
    let tasks = crate::tasks::Cache::new(db.clone());
    let events = crate::events::Bus::default();
    let hub = Arc::new(
        crate::notion::Hub::with_connector(config.clone(), connector, db.clone())
            .unwrap()
            .with_task_cache(tasks.clone())
            .with_events(events.clone()),
    );

    let projects = vec![
        project("home", "personal", HOME_PAGE, vec![personal.clone()]),
        project("harbor", "work", HARBOR_PAGE, vec![]),
    ];
    let reg = Registry {
        projects: projects.clone(),
        people: vec![
            person("anton", &["personal", "work"]),
            person("sam", &["work"]),
        ],
        targets: vec![Target {
            container: personal.clone(),
            name: "Tasks".into(),
            project: Some("HOME".into()),
            people: vec!["anton".into()],
            project_id: Some("home".into()),
            key_prefix: None,
            project_field: true,
            size_field: true,
            subtask_field: true,
            dependency_field: true,
            status_field: true,
        }],
        read_only: vec![Target {
            container: work.clone(),
            name: "Sprint board".into(),
            project: Some("HARBOR".into()),
            people: vec![],
            project_id: Some("harbor".into()),
            key_prefix: None,
            project_field: false,
            size_field: false,
            subtask_field: false,
            dependency_field: false,
            status_field: false,
        }],
        discovered: vec![],
        refreshed_at: Some(Utc::now()),
    };
    hub.connector().set_directory(reg.directory());

    let knowledge = Knowledge::open(db.clone(), &config).unwrap();
    knowledge.ingest(&projects, &[], &Pages).await.unwrap();

    // Both databases have an assignee field; tasks are cached directly.
    let today = Utc::now().date_naive();
    for c in [&personal, &work] {
        tasks.finish_incremental(c, true, Utc::now()).unwrap();
    }
    tasks
        .upsert(&task(&personal, "p1", "Pay the rent", Some(today)))
        .unwrap();
    tasks
        .upsert(&task(&personal, OLD_PAGE, "Fix the gutter", Some(today)))
        .unwrap();
    tasks
        .upsert(&task(&personal, "p3", "Water the plants", None))
        .unwrap();
    tasks
        .upsert(&task(
            &work,
            "c0000000-0000-4000-8000-0000000000c1",
            "Review the berth contract",
            Some(today),
        ))
        .unwrap();

    let registry = Arc::new(RwLock::new(reg));
    let calendars = Arc::new(
        crate::calendar::Calendars::for_tests(
            hub.clone(),
            vec![],
            crate::meetings::Cache::new(db.clone()),
            atrium_store::outbox::Outbox::new(db.clone()),
            registry.clone(),
            Tz::UTC,
        )
        .with_events(events.clone()),
    );
    let api = Arc::new(Api {
        calendars,
        hub,
        inbox: crate::inbox::Store::new(db.clone()),
        local_jobs: crate::local_jobs::Queue::new(db.clone()),
        messages: crate::messages::Store::new(db.clone()),
        classifier: Some(Arc::new(crate::classify::MailClassifier::with_ollama(
            &server.uri(),
            db.clone(),
        ))),
        archive: crate::projects::Archive::new(db.clone()),
        handoffs: crate::handoffs::Handoffs::new(db.clone()),
        registry,
        ai: None,
        knowledge: Some(Arc::new(knowledge)),
        token: Some(TOKEN.into()),
        tokens: crate::tokens::Store::new(db.clone()),
        me: Some("anton".into()),
        timezone: Tz::UTC,
        guess_timeout: Duration::from_secs(5),
        send_timeout: Duration::from_secs(10),
        tasks,
        events,
        mcp_allowed_origins: vec!["https://dashboard.example:443".into()],
    });
    Setup {
        server,
        db,
        api,
        personal,
        work,
        today,
    }
}

fn titles(tasks: &Value) -> Vec<String> {
    let mut t: Vec<String> = tasks
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["title"].as_str().unwrap().to_owned())
        .collect();
    t.sort();
    t
}

/// The next `n` SSE messages (event name, data) from a stream, skipping
/// comments.
async fn sse_events(body: Body, n: usize) -> Vec<(String, Value)> {
    let mut body = body;
    let mut buf = String::new();
    let mut out = Vec::new();
    while out.len() < n {
        let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
            .await
            .expect("an event within 5 s")
            .unwrap()
            .unwrap();
        let Ok(data) = frame.into_data() else {
            continue;
        };
        buf.push_str(std::str::from_utf8(&data).unwrap());
        while let Some(end) = buf.find("\n\n") {
            let msg: String = buf.drain(..end + 2).collect();
            let field = |name: &str| {
                msg.lines()
                    .find_map(|l| l.strip_prefix(&format!("{name}: ")))
                    .map(str::to_owned)
            };
            if let (Some(event), Some(data)) = (field("event"), field("data")) {
                out.push((event, serde_json::from_str(&data).unwrap()));
            }
        }
    }
    out
}

async fn open_events(s: &Setup, token: &str) -> axum::response::Response {
    let req = Request::get("/v1/events")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    s.app().oneshot(req).await.unwrap()
}

#[tokio::test]
async fn a_personal_only_token_sees_no_work_tasks_anywhere() {
    let s = setup().await;
    let t = s.token("personal", &["tasks:read:personal", "search", "events"]);

    let (status, body) = s.call("GET", "/v1/today", &t, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["date"], s.today.to_string());
    assert_eq!(body["me"], "anton");
    assert_eq!(titles(&body["tasks"]), ["Fix the gutter", "Pay the rent"]);
    // The `*` token sees the work task too.
    let (_, all) = s.call("GET", "/v1/today", TOKEN, None).await;
    assert_eq!(all["tasks"].as_array().unwrap().len(), 3);

    let (_, body) = s.call("GET", "/v1/tasks", &t, None).await;
    assert_eq!(
        titles(&body["tasks"]),
        ["Fix the gutter", "Pay the rent", "Water the plants"]
    );
    let (_, body) = s
        .call("GET", "/v1/tasks?assignee=me&text=RENT", &t, None)
        .await;
    assert_eq!(titles(&body["tasks"]), ["Pay the rent"]);
    let (_, body) = s.call("GET", "/v1/tasks?limit=1", &t, None).await;
    assert_eq!(body["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(body["truncated"], true);
    let (status, body) = s.call("GET", "/v1/tasks?account=work", &t, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, _) = s
        .call("GET", "/v1/tasks?due_on_or_before=friday", &t, None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = s
        .call("GET", &format!("/v1/tasks/{}", s.work_ref()), &t, None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = s
        .call("GET", &format!("/v1/tasks/{}", s.old_ref()), &t, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ref"], s.old_ref());
    assert_eq!(body["writable"], true);
    let (status, _) = s.call("GET", "/v1/tasks/not-a-ref", &t, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (_, body) = s.call("GET", "/v1/projects", &t, None).await;
    let ids: Vec<&str> = body["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["home"]);
    assert_eq!(body["databases"].as_array().unwrap().len(), 1);
    assert_eq!(body["databases"][0]["ref"], database_ref(&s.personal));
    let people: Vec<&str> = body["people"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(people, ["anton"], "sam is only in work");

    // Who's who: the people in the accounts the token reads, with those
    // accounts only.
    let (status, body) = s.call("GET", "/v1/people", &t, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({
            "people": [{ "id": "anton", "name": "ANTON", "accounts": ["personal"] }],
            "me": "anton",
        })
    );
    let (_, body) = s.call("GET", "/v1/people", TOKEN, None).await;
    assert_eq!(body["people"][0]["accounts"], json!(["personal", "work"]));
    assert_eq!(body["people"][1]["id"], "sam");
    let calendar = s.token("calendar-only", &["meetings:read:work"]);
    let (status, _) = s.call("GET", "/v1/people", &calendar, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (_, body) = s.call("GET", "/v1/sync-status", &t, None).await;
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(body[0]["container"]["account"], "personal");

    let (status, body) = s.call("GET", "/v1/search?q=launch", &t, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let hits: Vec<&str> = body["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["title"].as_str().unwrap())
        .collect();
    assert_eq!(hits, ["Home"]);
    let (_, body) = s.call("GET", "/v1/search?q=launch", TOKEN, None).await;
    assert_eq!(body["hits"].as_array().unwrap().len(), 2);

    // Events: the work one is filtered out.
    let res = open_events(&s, &t).await;
    assert_eq!(res.status(), StatusCode::OK);
    for account in ["work", "personal"] {
        s.api.events.emit(HubEvent::TaskChanged {
            account: account.into(),
            database: format!("notion:{account}:x"),
            task: None,
        });
    }
    let got = sse_events(res.into_body(), 1).await;
    assert_eq!(got[0].0, "task.changed");
    assert_eq!(got[0].1["account"], "personal");
}

fn ids(list: &Value) -> Vec<&str> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn archived_projects_are_hidden_unless_asked_for() {
    let s = setup().await;
    // The work task is harbor's (its database's project), and so is a
    // meeting today.
    let mut berth = task(
        &s.work,
        "c0000000-0000-4000-8000-0000000000c1",
        "Review the berth contract",
        Some(s.today),
    );
    berth.project = Some("harbor".into());
    s.api.tasks.upsert(&berth).unwrap();
    let day = s.today.format("%Y-%m-%d");
    let mut meeting = crate::meetings::tests::event(
        &container("work", "e0000000-0000-4000-8000-000000000001"),
        "m1",
        "Berth walk",
        &format!("{day}T10:00:00Z"),
        &format!("{day}T11:00:00Z"),
    );
    meeting.project = Some("harbor".into());
    s.api.calendars.cache().upsert(&meeting).unwrap();
    let reader = s.token(
        "reader",
        &["tasks:read", "meetings:read", "search", "events"],
    );

    // Archiving needs write access to every account of the project.
    let personal = s.token("pw", &["tasks:read", "tasks:write:personal"]);
    let archive = Some(json!({ "archived": true }));
    for t in [&personal, &reader] {
        let (status, body) = s
            .call("PATCH", "/v1/projects/harbor", t, archive.clone())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }
    let (status, _) = s
        .call("PATCH", "/v1/projects/nope", TOKEN, archive.clone())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = s
        .call("PATCH", "/v1/projects/harbor", TOKEN, Some(json!({})))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let events = open_events(&s, &reader).await;
    // A calendar-only token is told too: its entries are hidden.
    let calendar = s.token("calendar", &["meetings:read:work", "events"]);
    let calendar_events = open_events(&s, &calendar).await;
    let (status, body) = s
        .call("PATCH", "/v1/projects/harbor", TOKEN, archive.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (&body["id"], &body["archived"]),
        (&json!("harbor"), &json!(true))
    );
    let got = sse_events(events.into_body(), 1).await;
    assert_eq!(got[0].0, "project.changed");
    assert_eq!(got[0].1["project"], "harbor");
    assert_eq!(got[0].1["account"], "work");
    let got = sse_events(calendar_events.into_body(), 1).await;
    assert_eq!(got[0].0, "project.changed");

    // Lists leave it out...
    let (_, body) = s.call("GET", "/v1/projects", &reader, None).await;
    assert_eq!(ids(&body["projects"]), ["home"]);
    assert_eq!(
        body["databases"].as_array().unwrap().len(),
        1,
        "its database too"
    );
    let (_, body) = s.call("GET", "/v1/today", &reader, None).await;
    assert_eq!(titles(&body["tasks"]), ["Fix the gutter", "Pay the rent"]);
    let (_, body) = s.call("GET", "/v1/tasks", &reader, None).await;
    assert!(!titles(&body["tasks"]).contains(&"Review the berth contract".into()));
    let (_, body) = s.call("GET", "/v1/meetings", &reader, None).await;
    assert!(body["meetings"].as_array().unwrap().is_empty(), "{body}");
    let (_, body) = s.call("GET", "/v1/search?q=launch", &reader, None).await;
    assert_eq!(body["hits"].as_array().unwrap().len(), 1);
    assert_eq!(body["hits"][0]["title"], "Home");
    let (_, body) = s.call("GET", "/v1/form-options", TOKEN, None).await;
    assert_eq!(ids(&body["projects"]), ["home"]);

    // ...unless asked for, or named.
    let (_, body) = s
        .call("GET", "/v1/projects?include_archived=true", &reader, None)
        .await;
    assert_eq!(ids(&body["projects"]), ["home", "harbor"]);
    assert_eq!(body["projects"][0]["archived"], false);
    assert_eq!(body["projects"][1]["archived"], true);
    assert_eq!(body["databases"].as_array().unwrap().len(), 2);
    for uri in [
        "/v1/tasks?include_archived=true",
        "/v1/tasks?project=harbor",
    ] {
        let (_, body) = s.call("GET", uri, &reader, None).await;
        assert!(
            titles(&body["tasks"]).contains(&"Review the berth contract".into()),
            "{uri}"
        );
    }
    let (status, body) = s
        .call("GET", "/v1/tasks/review?project=harbor", &reader, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["counts"]["open"], 1);
    for uri in [
        "/v1/meetings?include_archived=true",
        "/v1/meetings?project=harbor",
    ] {
        let (_, body) = s.call("GET", uri, &reader, None).await;
        assert_eq!(body["meetings"][0]["title"], "Berth walk", "{uri}");
    }
    for uri in [
        "/v1/search?q=launch&include_archived=true",
        "/v1/search?q=launch&project=harbor",
    ] {
        let (_, body) = s.call("GET", uri, &reader, None).await;
        let hits = body["hits"].as_array().unwrap();
        assert!(hits.iter().any(|h| h["title"] == "Harbor"), "{uri}: {body}");
    }
    let (status, _) = s
        .call(
            "GET",
            &format!("/v1/databases/{}", database_ref(&s.work)),
            &reader,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // Agents see the same through MCP.
    let text = |r: &Value| -> Value {
        serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let list = |id, include: bool| {
        let s = &s;
        let reader = reader.clone();
        async move {
            let args =
                json!({ "name": "list_projects", "arguments": { "include_archived": include } });
            text(&s.mcp(&reader, id, "tools/call", args).await.1)
        }
    };
    assert_eq!(ids(&list(1, false).await["projects"]), ["home"]);
    assert_eq!(ids(&list(2, true).await["projects"]), ["home", "harbor"]);

    // Restored, it is back everywhere.
    let (_, r) = s
        .mcp(
            TOKEN,
            3,
            "tools/call",
            json!({ "name": "update_project", "arguments": { "project": "harbor", "archived": false } }),
        )
        .await;
    assert_eq!(text(&r)["archived"], false, "{r}");
    let (_, body) = s.call("GET", "/v1/projects", &reader, None).await;
    assert_eq!(ids(&body["projects"]), ["home", "harbor"]);
    let (_, body) = s.call("GET", "/v1/today", &reader, None).await;
    assert_eq!(body["tasks"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn reads_need_a_tasks_read_scope() {
    let s = setup().await;
    let t = s.token("writer", &["tasks:write:personal", "suggestions:write"]);
    for uri in [
        "/v1/today",
        "/v1/tasks",
        "/v1/tasks/review?project=home",
        "/v1/projects",
        "/v1/sync-status",
        "/v1/events",
        "/v1/search?q=launch",
    ] {
        let (status, body) = s.call("GET", uri, &t, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
    }
    let (_, body) = s.call("GET", "/v1/today", &t, None).await;
    assert_eq!(body["error"], "token \"writer\" lacks the scope tasks:read");
    // A scope for an account that is not configured reads nothing, never
    // everything.
    let ghost = s.token("ghost", &["tasks:read:ghost"]);
    let (status, body) = s.call("GET", "/v1/today", &ghost, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["tasks"].as_array().unwrap().is_empty());
    let (_, body) = s.call("GET", "/v1/tasks", &ghost, None).await;
    assert!(body["tasks"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn review_flags_open_tasks_by_their_fields_alone() {
    let s = setup().await;
    let ago = |d: i64| Utc::now() - chrono::Duration::days(d);
    let add = |id: &str, title: &str, f: &dyn Fn(&mut Task)| {
        let mut t = task(&s.personal, id, title, None);
        t.project = Some("home".into());
        t.updated_at = ago(1);
        f(&mut t);
        s.api.tasks.upsert(&t).unwrap();
    };
    add("r1", "Fresh", &|_| {});
    add("r2", "Forgotten", &|t| {
        t.updated_at = ago(40);
        t.assignees.clear();
    });
    add("r3", "Idle and urgent", &|t| {
        t.updated_at = ago(20);
        t.priority = Some(Priority::High);
        t.status = Some(TaskStatus::InProgress);
    });
    add("r4", "Late", &|t| {
        t.due = Some(s.today - chrono::Duration::days(3))
    });
    add("r5", "Stuck", &|t| t.status = Some(TaskStatus::Blocked));
    add("r6", "Shipped", &|t| {
        t.updated_at = ago(3);
        t.status = Some(TaskStatus::Done);
    });
    add("r7", "Shipped long ago", &|t| {
        t.updated_at = ago(100);
        t.status = Some(TaskStatus::Done);
    });
    let reader = s.token("reader", &["tasks:read:personal"]);

    let (status, body) = s
        .call("GET", "/v1/tasks/review?project=home", &reader, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let flagged: Vec<(String, Value)> = body["flagged"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            (
                t["title"].as_str().unwrap().to_owned(),
                t["warnings"].clone(),
            )
        })
        .collect();
    assert_eq!(
        flagged,
        [
            ("Late".to_owned(), json!(["overdue"])),
            ("Stuck".to_owned(), json!(["blocked"])),
            (
                "Idle and urgent".to_owned(),
                json!(["idle_priority", "idle_in_progress"])
            ),
            ("Forgotten".to_owned(), json!(["stale", "unassigned"])),
        ]
    );
    assert!(body["flagged"][0]["ref"].as_str().unwrap().ends_with(":r4"));
    assert_eq!(
        body["counts"],
        json!({ "open": 5, "todo": 3, "in_progress": 1, "blocked": 1, "no_status": 0,
                "no_due": 4, "unassigned": 1 })
    );
    assert_eq!(
        body["people"],
        json!([{ "person": "anton", "open": 4, "in_progress": 1 }])
    );
    assert_eq!(titles(&body["recently_done"]), ["Shipped"]);
    assert_eq!(body["stale_days"], 30);
    assert_eq!(body["date"], s.today.to_string());

    let (_, body) = s
        .call(
            "GET",
            "/v1/tasks/review?project=home&stale_days=10&idle_days=30",
            &reader,
            None,
        )
        .await;
    assert_eq!(body["flagged"][2]["warnings"], json!(["stale"]));

    for (uri, want) in [
        ("/v1/tasks/review?project=nowhere", StatusCode::BAD_REQUEST),
        ("/v1/tasks/review", StatusCode::BAD_REQUEST),
        (
            "/v1/tasks/review?project=home&stale_days=0",
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (status, body) = s.call("GET", uri, &reader, None).await;
        assert_eq!(status, want, "{uri}: {body}");
    }
    // The project lives in the personal account.
    let work = s.token("work-reader", &["tasks:read:work"]);
    let (status, _) = s
        .call("GET", "/v1/tasks/review?project=home", &work, None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// Gives both test databases prefixes (`TAS`, `SPR`) and numbers them:
/// TAS-1 is "Fix the gutter", TAS-2 "Pay the rent", TAS-3 "Water the plants".
fn number_tasks(s: &Setup) {
    let want = |c: &ContainerRef, name: &str| crate::tasks::PrefixWant {
        container: c.clone(),
        name: name.into(),
        explicit: None,
    };
    let problems = s
        .api
        .tasks
        .ensure_prefixes(&[want(&s.personal, "Tasks"), want(&s.work, "Sprint board")])
        .unwrap();
    assert!(problems.is_empty(), "{problems:?}");
    s.api.tasks.number(&s.personal).unwrap();
    s.api.tasks.number(&s.work).unwrap();
}

#[tokio::test]
async fn tasks_are_named_by_key_notion_url_or_page_id() {
    let s = setup().await;
    number_tasks(&s);
    let reader = s.token("reader", &["tasks:read:personal"]);
    let (_, list) = s.call("GET", "/v1/tasks", &reader, None).await;
    let keys: Vec<&str> = list["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys.len(), 3);
    assert!(keys.iter().all(|k| k.starts_with("TAS-")), "{keys:?}");

    let page = OLD_PAGE.replace('-', "");
    let url = format!("https:%2F%2Fwww.notion.so%2FFix-the-gutter-{page}%3Fpvs%3D4");
    for name in [
        "TAS-1",
        "tas-1",
        "%23TAS1",
        "TAS-001",
        page.as_str(),
        OLD_PAGE,
        url.as_str(),
    ] {
        let (status, body) = s
            .call("GET", &format!("/v1/tasks/{name}"), &reader, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{name}: {body}");
        assert_eq!(body["title"], "Fix the gutter", "{name}");
        assert_eq!(body["key"], "TAS-1", "{name}");
    }
    let (_, projects) = s.call("GET", "/v1/projects", &reader, None).await;
    assert_eq!(projects["databases"][0]["key_prefix"], "TAS");

    for (name, want, text) in [
        ("TAZ-1", StatusCode::BAD_REQUEST, "did you mean TAS?"),
        ("TAS-99", StatusCode::NOT_FOUND, "no task TAS-99"),
        // The work database is not readable: its prefix looks unknown.
        ("SPR-1", StatusCode::BAD_REQUEST, "the prefixes are TAS"),
        ("1", StatusCode::BAD_REQUEST, "is not a task key"),
    ] {
        let (status, body) = s
            .call("GET", &format!("/v1/tasks/{name}"), &reader, None)
            .await;
        assert_eq!(status, want, "{name}: {body}");
        assert!(
            body["error"].as_str().unwrap().contains(text),
            "{name}: {body}"
        );
    }

    // A deleted task's key says so, with its last title.
    s.api
        .tasks
        .retain_containers("notion", std::slice::from_ref(&s.work))
        .unwrap();
    let (status, body) = s.call("GET", "/v1/tasks/TAS-2", &reader, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body["error"],
        "TAS-2 (\"Pay the rent\") is no longer in Notion"
    );
}

#[tokio::test]
async fn a_hand_off_shows_its_thread_on_every_read() {
    let s = setup().await;
    number_tasks(&s);
    let writer = s.token("mac", &["tasks:read:personal", "tasks:write:personal"]);
    let reader = s.token("pixel", &["tasks:read:personal"]);
    let link = "https://app.t3.codes/threads/env/mcp%3Aabc";
    let req = json!({ "thread_id": "mcp:abc", "link": link, "model": "Opus", "branch": "task/tas-1-fix-the-gutter" });

    let (status, _) = s
        .call(
            "POST",
            "/v1/tasks/TAS-1/handoff",
            &reader,
            Some(req.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let bad = json!({ "thread_id": "mcp:abc", "link": "javascript:alert(1)" });
    let (status, _) = s
        .call("POST", "/v1/tasks/TAS-1/handoff", &writer, Some(bad))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = s
        .call(
            "POST",
            "/v1/tasks/TAS-99/handoff",
            &writer,
            Some(req.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, task) = s
        .call("POST", "/v1/tasks/TAS-1/handoff", &writer, Some(req))
        .await;
    assert_eq!(status, StatusCode::OK, "{task}");
    assert_eq!(task["thread"]["link"], link);
    assert_eq!(task["thread"]["started_by"], "mac");
    assert_eq!(
        s.requests("PATCH", &format!("/v1/pages/{OLD_PAGE}")).await,
        0,
        "Notion is not changed"
    );

    // Another device sees it in lists and reads.
    let (_, one) = s.call("GET", "/v1/tasks/TAS-1", &reader, None).await;
    assert_eq!(one["thread"]["model"], "Opus");
    let (_, list) = s.call("GET", "/v1/tasks", &reader, None).await;
    let threads: Vec<&Value> = list["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["thread"])
        .collect();
    assert_eq!(threads.iter().filter(|t| !t.is_null()).count(), 1);

    // The write scope alone is enough, for recording and for the answer.
    let write_only = s.token("script", &["tasks:write:personal"]);
    let third = json!({ "thread_id": "mcp:w", "link": "https://app.t3.codes/threads/env/mcp%3Aw" });
    let (status, task) = s
        .call("POST", "/v1/tasks/TAS-1/handoff", &write_only, Some(third))
        .await;
    assert_eq!(status, StatusCode::OK, "{task}");
    assert_eq!(task["thread"]["started_by"], "script");

    // The latest hand-off wins.
    let again =
        json!({ "thread_id": "mcp:def", "link": "https://app.t3.codes/threads/env/mcp%3Adef" });
    s.call("POST", "/v1/tasks/TAS-1/handoff", &writer, Some(again))
        .await;
    let (_, one) = s.call("GET", "/v1/tasks/TAS-1", &reader, None).await;
    assert_eq!(one["thread"]["thread_id"], "mcp:def");
    assert!(one["thread"].get("model").is_none());
}

#[tokio::test]
async fn expect_title_refuses_an_update_of_the_wrong_task() {
    let s = setup().await;
    number_tasks(&s);
    let writer = s.token("writer", &["tasks:read:personal", "tasks:write:personal"]);
    let patch = format!("/v1/pages/{OLD_PAGE}");
    let (status, body) = s
        .call(
            "PATCH",
            "/v1/tasks/TAS-1",
            &writer,
            Some(json!({ "clear_due": true, "expect_title": "pay the RENT" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body["error"],
        "TAS-1 is \"Fix the gutter\", which does not contain \"pay the rent\": nothing was changed"
    );
    let (status, _) = s
        .call(
            "PATCH",
            "/v1/tasks/TAS-1",
            &writer,
            Some(json!({ "clear_due": true, "expect_title": "  " })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(s.requests("PATCH", &patch).await, 0, "nothing was sent");

    let (status, body) = s
        .call(
            "PATCH",
            "/v1/tasks/tas-1",
            &writer,
            Some(json!({ "clear_due": true, "expect_title": "fix  the gutter" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "sent", "{body}");
    assert_eq!(body["task"]["key"], "TAS-1", "{body}");
    assert_eq!(s.requests("PATCH", &patch).await, 1);
}

#[tokio::test]
async fn every_task_has_a_status() {
    let s = setup().await;
    // TAS-1 was made in Notion without a status.
    let mut gutter = task(&s.personal, OLD_PAGE, "Fix the gutter", Some(s.today));
    gutter.status = None;
    s.api.tasks.upsert(&gutter).unwrap();
    number_tasks(&s);
    let writer = s.token("writer", &["tasks:read:personal", "tasks:write:personal"]);

    // A new task needs one, and the error says how to pick it.
    let (status, body) = s
        .call(
            "POST",
            "/v1/tasks",
            &writer,
            Some(json!({ "title": "Sweep the yard", "project": "home" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let error = body["error"].as_str().unwrap();
    assert!(error.starts_with("a task needs a status"), "{error}");
    assert!(error.contains("ask the user"), "{error}");
    assert_eq!(s.requests("POST", "/v1/pages").await, 0, "nothing was sent");
    // So does a suggestion for a known database; one without a database
    // leaves the choice to the user.
    let (status, _) = s
        .call(
            "POST",
            "/v1/suggestions",
            TOKEN,
            Some(json!({ "title": "Sweep the yard", "project": "home" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = s
        .call(
            "POST",
            "/v1/suggestions",
            TOKEN,
            Some(json!({ "title": "Sweep" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // A change to a task without a status has to give it one.
    let patch = format!("/v1/pages/{OLD_PAGE}");
    let (status, body) = s
        .call(
            "PATCH",
            "/v1/tasks/TAS-1",
            &writer,
            Some(json!({ "clear_due": true })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .starts_with("TAS-1 has no status"),
        "{body}"
    );
    assert_eq!(s.requests("PATCH", &patch).await, 0, "nothing was sent");
    let (status, body) = s
        .call(
            "PATCH",
            "/v1/tasks/TAS-1",
            &writer,
            Some(json!({ "clear_due": true, "status": "todo" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "sent", "{body}");
    assert_eq!(s.requests("PATCH", &patch).await, 1);
}

#[tokio::test]
async fn tasks_move_between_projects_in_their_database() {
    let s = setup().await;
    let t = s.token("atrium-app", &["tasks:read", "tasks:write:personal"]);
    let (_, body) = s.call("GET", "/v1/projects", &t, None).await;
    let moves = |db: &ContainerRef| {
        body["databases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["ref"] == database_ref(db))
            .map(|d| d["project_field"].clone())
    };
    assert_eq!(moves(&s.personal), Some(json!(true)), "{body}");
    assert_eq!(moves(&s.work), Some(json!(false)), "read-only: {body}");

    let uri = format!("/v1/tasks/{}", s.old_ref());
    let page = format!("/v1/pages/{OLD_PAGE}");
    let (status, res) = s
        .call("PATCH", &uri, &t, Some(json!({ "project": "nowhere" })))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{res}");
    let (status, res) = s
        .call("PATCH", &uri, &t, Some(json!({ "project": "harbor" })))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "another workspace: {res}");
    assert_eq!(s.requests("PATCH", &page).await, 0, "nothing was sent");

    Mock::given(method("PATCH"))
        .and(path(&page))
        .respond_with(ResponseTemplate::new(200).set_body_json(fixture_page(OLD_PAGE)))
        .mount(&s.server)
        .await;
    let (status, res) = s
        .call("PATCH", &uri, &t, Some(json!({ "project": "home" })))
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["status"], "sent", "{res}");
    let reqs = s.server.received_requests().await.unwrap();
    let sent: Value = serde_json::from_slice(
        &reqs
            .iter()
            .rfind(|r| r.method.as_str() == "PATCH" && r.url.path() == page)
            .unwrap()
            .body,
    )
    .unwrap();
    let relation = sent["properties"]["Project"]["relation"][0]["id"]
        .as_str()
        .unwrap_or_default()
        .replace('-', "");
    assert_eq!(relation, HOME_PAGE.replace('-', ""), "{sent}");
}

/// "Water the plants" (p3) as a parent task: a done subtask, then
/// "Buy soil" (k2) with a subtask of its own, "Pick a bag" (k3).
fn plant_family(s: &Setup) -> [String; 3] {
    let c = &s.personal;
    let mut p3 = task(c, "p3", "Water the plants", None);
    p3.subtasks = vec!["k1".into(), "k2".into()];
    p3.size = Some(TaskSize::Feature);
    let mut k1 = task(c, "k1", "Fill the can", None);
    k1.parent = Some("p3".into());
    k1.status = Some(TaskStatus::Done);
    let mut k2 = task(c, "k2", "Buy soil", None);
    k2.parent = Some("p3".into());
    k2.subtasks = vec!["k3".into()];
    let mut k3 = task(c, "k3", "Pick a bag", None);
    k3.parent = Some("k2".into());
    k3.size = Some(TaskSize::Quick);
    for t in [&p3, &k1, &k2, &k3] {
        s.api.tasks.upsert(t).unwrap();
    }
    ["p3", "k2", "k3"].map(|id| {
        task_ref(&SourceRef {
            container: c.clone(),
            external_id: id.into(),
        })
    })
}

#[tokio::test]
async fn parent_tasks_list_their_subtasks_progress_and_next_one() {
    let s = setup().await;
    let [p3, k2, k3] = plant_family(&s);
    let t = s.token("atrium-app", &["tasks:read"]);
    let (status, body) = s.call("GET", "/v1/tasks?limit=200", &t, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let find = |r: &str| {
        body["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["ref"] == r)
            .cloned()
            .unwrap_or_else(|| panic!("{r} in {body}"))
    };
    let parent = find(&p3);
    assert_eq!(parent["size"], "feature");
    // The done subtask counts, though open lists leave it out.
    assert_eq!(parent["progress"], json!({ "done": 1, "total": 2 }));
    assert_eq!(parent["next"]["title"], "Pick a bag");
    let titles: Vec<&str> = parent["subtasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["Fill the can", "Buy soil"]);
    assert_eq!(parent["subtasks"][0]["status"], "done");
    assert_eq!(
        parent["subtasks"][1]["progress"],
        json!({ "done": 0, "total": 1 })
    );
    assert_eq!(find(&k3)["parent"]["title"], "Buy soil");

    let (sr, tr) = (&s, &t);
    let list = |q: &str| {
        let q = q.to_owned();
        async move {
            let (status, body) = sr.call("GET", &format!("/v1/tasks?{q}"), tr, None).await;
            assert_eq!(status, StatusCode::OK, "{q}: {body}");
            body["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x["title"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(
        list(&format!("parent={p3}&include_done=true")).await,
        ["Fill the can", "Buy soil"]
    );
    assert_eq!(list(&format!("parent={k2}")).await, ["Pick a bag"]);
    assert_eq!(list("size=quick").await, ["Pick a bag"]);
    let top = list("top_level=true&limit=200").await;
    assert!(
        top.contains(&"Water the plants".to_owned()) && !top.contains(&"Buy soil".to_owned()),
        "{top:?}"
    );

    let (_, one) = s.call("GET", &format!("/v1/tasks/{k2}"), &t, None).await;
    assert_eq!(one["parent"]["title"], "Water the plants", "{one}");
    assert_eq!(one["next"]["title"], "Pick a bag", "{one}");

    let (_, body) = s.call("GET", "/v1/projects", &t, None).await;
    let db = body["databases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["ref"] == database_ref(&s.personal))
        .unwrap()
        .clone();
    assert_eq!(
        (db["size_field"].clone(), db["subtask_field"].clone()),
        (json!(true), json!(true))
    );
}

#[tokio::test]
async fn subtask_changes_are_checked_before_they_are_queued() {
    let s = setup().await;
    let [p3, k2, k3] = plant_family(&s);
    let t = s.token("atrium-app", &["tasks:read", "tasks:write:personal"]);
    let (sr, tr) = (&s, &t);
    let patch = |r: &str, body: Value| {
        let uri = format!("/v1/tasks/{r}");
        async move { sr.call("PATCH", &uri, tr, Some(body)).await }
    };
    let bad = [
        (p3.clone(), json!({ "parent": p3 }), "own subtask"),
        (p3.clone(), json!({ "parent": k3 }), "own subtask"),
        (k3.clone(), json!({ "subtasks": [p3] }), "own subtask"),
        (k2.clone(), json!({ "subtasks": [s.work_ref()] }), ""),
        (k2.clone(), json!({ "size": "huge" }), ""),
    ];
    for (r, body, why) in bad {
        let (status, res) = patch(&r, body.clone()).await;
        assert!(status.is_client_error(), "{body}: {status} {res}");
        assert!(res.to_string().contains(why), "{body}: {res}");
    }
    let (status, res) = s
        .call(
            "PATCH",
            &format!("/v1/tasks/{}", s.work_ref()),
            TOKEN,
            Some(json!({ "size": null })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "read-only account: {res}");
    assert!(
        s.api.hub.outbox().counts().unwrap().is_empty(),
        "nothing was queued"
    );

    // A subtask goes in its parent's database and project; the fixture
    // database maps no sub-items, so Notion is never asked.
    let (status, res) = s
        .call(
            "POST",
            "/v1/tasks",
            &t,
            Some(json!({ "title": "Rinse the pots", "parent": "p3-not-a-ref" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{res}");
    let (status, res) = s
        .call(
            "POST",
            "/v1/tasks",
            &t,
            Some(json!({ "title": "Rinse the pots", "parent": p3, "database": database_ref(&s.work) })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{res}");
    assert!(res.to_string().contains("parent's database"), "{res}");
}

/// "Get the license" (d1) waits for "Build the app" (d2, open) and "Open
/// the account" (d3, done); "Ship it" (d4) waits for the license.
fn license_chain(s: &Setup) -> [String; 4] {
    let c = &s.personal;
    let mut d1 = task(c, "d1", "Get the license", None);
    d1.blocked_by = vec!["d2".into(), "d3".into()];
    d1.blocking = vec!["d4".into()];
    let mut d2 = task(c, "d2", "Build the app", None);
    d2.blocking = vec!["d1".into()];
    let mut d3 = task(c, "d3", "Open the account", None);
    d3.blocking = vec!["d1".into()];
    d3.status = Some(TaskStatus::Done);
    let mut d4 = task(c, "d4", "Ship it", None);
    d4.blocked_by = vec!["d1".into()];
    for t in [&d1, &d2, &d3, &d4] {
        s.api.tasks.upsert(t).unwrap();
    }
    ["d1", "d2", "d3", "d4"].map(|id| {
        task_ref(&SourceRef {
            container: c.clone(),
            external_id: id.into(),
        })
    })
}

#[tokio::test]
async fn tasks_list_what_blocks_them() {
    let s = setup().await;
    let [d1, d2, _, d4] = license_chain(&s);
    let t = s.token("atrium-app", &["tasks:read"]);
    let (_, one) = s.call("GET", &format!("/v1/tasks/{d1}"), &t, None).await;
    assert_eq!(one["blocked"], true, "{one}");
    assert_eq!(one["blocked_by"][0]["title"], "Build the app", "{one}");
    assert_eq!(one["blocked_by"][1]["status"], "done", "{one}");
    assert_eq!(one["blocking"][0]["title"], "Ship it", "{one}");
    let (_, two) = s.call("GET", &format!("/v1/tasks/{d2}"), &t, None).await;
    assert!(two.get("blocked").is_none(), "{two}");
    assert_eq!(two["blocking"][0]["title"], "Get the license", "{two}");

    let (sr, tr) = (&s, &t);
    let list = |q: &str| {
        let q = q.to_owned();
        async move {
            let (status, body) = sr.call("GET", &format!("/v1/tasks?{q}"), tr, None).await;
            assert_eq!(status, StatusCode::OK, "{q}: {body}");
            let mut v: Vec<String> = body["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x["title"].as_str().unwrap().to_owned())
                .collect();
            v.sort();
            v
        }
    };
    assert_eq!(
        list("blocked=true&limit=200").await,
        ["Get the license", "Ship it"]
    );
    let ready = list("blocked=false&limit=200").await;
    assert!(
        ready.contains(&"Build the app".to_owned()) && !ready.contains(&"Ship it".to_owned()),
        "{ready:?}"
    );
    let (_, ship) = s.call("GET", &format!("/v1/tasks/{d4}"), &t, None).await;
    assert_eq!(ship["blocked"], true, "{ship}");

    let (_, body) = s.call("GET", "/v1/projects", &t, None).await;
    let db = body["databases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["ref"] == database_ref(&s.personal))
        .unwrap()
        .clone();
    assert_eq!(db["dependency_field"], true);
}

#[tokio::test]
async fn blockers_are_checked_before_they_are_queued() {
    let s = setup().await;
    let [d1, d2, _, d4] = license_chain(&s);
    let t = s.token("atrium-app", &["tasks:read", "tasks:write:personal"]);
    let (sr, tr) = (&s, &t);
    let patch = |r: &str, body: Value| {
        let uri = format!("/v1/tasks/{r}");
        async move { sr.call("PATCH", &uri, tr, Some(body)).await }
    };
    let bad = [
        (d1.clone(), json!({ "blocked_by": [d1] }), "cannot loop"),
        // d2 blocked by d4: d4 waits for d1, which waits for d2.
        (d2.clone(), json!({ "blocked_by": [d4] }), "cannot loop"),
        (d1.clone(), json!({ "blocked_by": [s.work_ref()] }), ""),
    ];
    for (r, body, why) in bad {
        let (status, res) = patch(&r, body.clone()).await;
        assert!(status.is_client_error(), "{body}: {status} {res}");
        assert!(res.to_string().contains(why), "{body}: {res}");
    }
    let (status, res) = s
        .call(
            "PATCH",
            &format!("/v1/tasks/{}", s.work_ref()),
            TOKEN,
            Some(json!({ "blocked_by": [] })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "read-only account: {res}");
    let (status, res) = s
        .call(
            "POST",
            "/v1/tasks",
            &t,
            Some(json!({ "title": "Pay the fee", "database": database_ref(&s.personal), "blocked_by": [s.work_ref()] })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{res}");
    assert!(res.to_string().contains("own database"), "{res}");
    // A new task that d2 waits for, itself waiting for d4: d4 waits for d1,
    // which waits for d2.
    let db = database_ref(&s.personal);
    let new = [
        (
            json!({ "title": "Sign it", "database": db, "blocked_by": [d4], "blocking": [d2] }),
            "cannot loop",
        ),
        (
            json!({ "title": "Sign it", "database": db, "blocked_by": [d4], "blocking": [d4] }),
            "cannot loop",
        ),
        (
            json!({ "title": "Sign it", "database": db, "blocking": [s.work_ref()] }),
            "own database",
        ),
    ];
    for (body, why) in new {
        let (status, res) = s.call("POST", "/v1/tasks", &t, Some(body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {res}");
        assert!(res.to_string().contains(why), "{body}: {res}");
    }
    assert!(
        s.api.hub.outbox().counts().unwrap().is_empty(),
        "nothing was queued"
    );
}

#[tokio::test]
async fn tasks_are_deleted_to_the_trash_through_the_outbox() {
    let s = setup().await;
    let t = s.token("hermes", &["tasks:read", "tasks:write:personal"]);
    let uri = format!("/v1/tasks/{}", s.old_ref());
    let page = format!("/v1/pages/{OLD_PAGE}");
    let (status, res) = s
        .call("DELETE", &format!("{uri}?expect_title=rent"), &t, None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{res}");
    let (status, _) = s
        .call(
            "DELETE",
            &format!("/v1/tasks/{}", s.work_ref()),
            TOKEN,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "read-only account");
    let (status, _) = s
        .call("DELETE", &format!("/v1/tasks/{}", s.work_ref()), &t, None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(s.requests("PATCH", &page).await, 0, "nothing was sent");

    let mut trashed = fixture_page(OLD_PAGE);
    trashed["in_trash"] = true.into();
    Mock::given(method("PATCH"))
        .and(path(&page))
        .and(body_partial_json(json!({ "in_trash": true })))
        .respond_with(ResponseTemplate::new(200).set_body_json(trashed))
        .mount(&s.server)
        .await;
    let (status, res) = s
        .call("DELETE", &format!("{uri}?expect_title=gutter"), &t, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["status"], "sent", "{res}");
    assert_eq!(s.requests("PATCH", &page).await, 1);
    assert_eq!(s.audited_actor(), "hermes");
    let audit = s.db.recent_audit(1).unwrap();
    assert_eq!(audit[0].action, "task.delete");
    let source = atrium_core::api::parse_task_ref(&s.old_ref()).unwrap();
    assert!(
        s.api.tasks.get(&source).unwrap().is_none(),
        "dropped from the cache"
    );
    let (status, _) = s.call("GET", &uri, &t, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[test]
fn keys_page_ids_and_near_misses_parse() {
    use super::{one_edit, page_id, parse_key};
    let key = |s: &str| parse_key(s);
    assert_eq!(key("VOP-42"), Some(("VOP".into(), 42)));
    assert_eq!(key("#vop042"), Some(("VOP".into(), 42)));
    for bad in [
        "VOP-",
        "-42",
        "VOP42X",
        "TOOLONG-1",
        "V0P-1",
        "VOP-12345678",
        "42",
        "VOP--1",
    ] {
        assert_eq!(key(bad), None, "{bad}");
    }
    let id = "c0000000-0000-4000-8000-0000000000b1";
    assert_eq!(page_id(id).as_deref(), Some(id));
    assert_eq!(
        page_id(&id.replace('-', "").to_uppercase()).as_deref(),
        Some(id)
    );
    assert_eq!(
        page_id("https://www.notion.so/team/Fix-the-gutter-c00000000000400080000000000000b1?pvs=4")
            .as_deref(),
        Some(id)
    );
    assert_eq!(
        page_id(
            "https://www.notion.so/ws/77ade4f1450f82a08ce20712ef4f3d7e?v=1&p=c00000000000400080000000000000b1&pm=s"
        )
        .as_deref(),
        Some(id),
        "a database view link names the page in p="
    );
    assert_eq!(page_id("c0000000"), None);
    assert_eq!(page_id("https://www.notion.so/short-abc"), None);
    assert!(one_edit("VOP", "VPO") && one_edit("VOP", "VO") && one_edit("VOP", "VOPS"));
    assert!(one_edit("VOP", "VXP") && !one_edit("VOP", "VOP") && !one_edit("VOP", "XRI"));
}

mod review {
    use super::super::{ReviewLimits, review_of};
    use super::*;
    use atrium_core::model::Priority;

    const LIMITS: ReviewLimits = ReviewLimits {
        stale_days: 30,
        idle_days: 14,
        done_days: 14,
    };

    fn at(id: &str, edited: &str, f: impl Fn(&mut Task)) -> Task {
        let mut t = task(&container("work", "ds"), id, id, None);
        t.updated_at = edited.parse().unwrap();
        f(&mut t);
        t
    }

    fn date() -> NaiveDate {
        "2026-11-10".parse().unwrap()
    }

    #[test]
    fn reviews_count_tasks_waiting_on_open_blockers_as_blocked() {
        let tasks = vec![
            at("Waits", "2026-11-09T10:00:00Z", |t| {
                t.status = Some(TaskStatus::Todo);
            }),
            at("Freed", "2026-11-09T10:00:00Z", |t| {
                t.status = Some(TaskStatus::Blocked);
            }),
        ];
        let waiting: HashMap<SourceRef, bool> = [
            (tasks[0].source.clone(), true),
            (tasks[1].source.clone(), false),
        ]
        .into();
        let r = review_of(&tasks, date(), Tz::UTC, &[], &waiting, LIMITS);
        // Waits by its blocker, Freed by its status.
        assert_eq!((r.counts.blocked, r.counts.todo), (2, 0));
        let warnings = |title: &str| {
            r.flagged
                .iter()
                .find(|(t, _)| t.title == title)
                .map(|(_, w)| w.clone())
                .unwrap_or_default()
        };
        assert!(warnings("Waits").contains(&atrium_core::api::TaskWarning::Blocked));
        let freed = warnings("Freed");
        assert!(
            freed.contains(&atrium_core::api::TaskWarning::Blocked)
                && freed.contains(&atrium_core::api::TaskWarning::Unblocked)
        );
    }

    fn warnings(tasks: &[Task], tz: Tz) -> Vec<(String, Vec<String>)> {
        review_of(tasks, date(), tz, &[], &HashMap::new(), LIMITS)
            .flagged
            .into_iter()
            .map(|(t, w)| {
                let w = w.iter().map(|w| {
                    serde_json::to_value(w)
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .to_owned()
                });
                (t.title.clone(), w.collect())
            })
            .collect()
    }

    #[test]
    fn ages_are_calendar_days_in_the_hub_time_zone() {
        // 22:30 UTC on 11 Oct is already 12 Oct in Amsterdam (CEST).
        let tasks = [at("late evening", "2026-10-11T22:30:00Z", |_| {})];
        let amsterdam: Tz = "Europe/Amsterdam".parse().unwrap();
        assert!(warnings(&tasks, amsterdam).is_empty(), "29 days there");
        assert_eq!(
            warnings(&tasks, Tz::UTC),
            [("late evening".to_owned(), vec!["stale".to_owned()])],
            "30 days in UTC"
        );
    }

    #[test]
    fn a_task_without_any_status_is_flagged() {
        let tasks = [
            at("none", "2026-11-09T12:00:00Z", |t| t.status = None),
            // An option the mapping does not know is still a status.
            at("own option", "2026-11-09T12:00:00Z", |t| {
                t.status = None;
                t.status_option = Some("Someday".into());
            }),
        ];
        assert_eq!(
            warnings(&tasks, Tz::UTC),
            [("none".to_owned(), vec!["no_status".to_owned()])]
        );
    }

    #[test]
    fn limits_are_inclusive() {
        let high = |t: &mut Task| t.priority = Some(Priority::High);
        let done = |t: &mut Task| t.status = Some(TaskStatus::Done);
        let tasks = [
            at("idle 14", "2026-10-27T12:00:00Z", high),
            at("idle 13", "2026-10-28T12:00:00Z", high),
            at("stale 30", "2026-10-11T12:00:00Z", |_| {}),
            at("stale 29", "2026-10-12T12:00:00Z", |_| {}),
            at("done 14", "2026-10-27T12:00:00Z", done),
            at("done 15", "2026-10-26T12:00:00Z", done),
        ];
        assert_eq!(
            warnings(&tasks, Tz::UTC),
            [
                ("idle 14".to_owned(), vec!["idle_priority".to_owned()]),
                ("stale 30".to_owned(), vec!["stale".to_owned()]),
            ]
        );
        let r = review_of(&tasks, date(), Tz::UTC, &[], &HashMap::new(), LIMITS);
        let done: Vec<&str> = r.done.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(done, ["done 14"]);
    }

    #[test]
    fn unassigned_needs_an_assignee_field_and_done_tasks_are_capped() {
        let c = container("work", "ds");
        let mut tasks = vec![at("nobody", "2026-11-09T12:00:00Z", |t| {
            t.assignees.clear()
        })];
        let r = review_of(
            &tasks,
            date(),
            Tz::UTC,
            std::slice::from_ref(&c),
            &HashMap::new(),
            LIMITS,
        );
        assert!(r.flagged.is_empty());
        assert_eq!(r.counts.unassigned, 0);
        let r = review_of(&tasks, date(), Tz::UTC, &[], &HashMap::new(), LIMITS);
        assert_eq!(r.counts.unassigned, 1);

        tasks.extend((0..51).map(|i| {
            at(&format!("d{i}"), "2026-11-09T12:00:00Z", |t| {
                t.status = Some(TaskStatus::Done)
            })
        }));
        let r = review_of(&tasks, date(), Tz::UTC, &[], &HashMap::new(), LIMITS);
        assert_eq!((r.done.len(), r.done_truncated), (50, true));
    }
}

#[tokio::test]
async fn create_task_writes_through_the_outbox_as_the_principal() {
    let s = setup().await;
    let t = s.token("claude-mac", &["tasks:write:personal"]);
    let mut events = s.api.events.subscribe();
    let req = json!({
        "title": "  Clean the gutter  ",
        "project": "home",
        "status": "todo",
        "due": "2026-11-20",
        "assignees": ["anton"],
        "source_link": "https://example.com/issue/1",
        "idempotency_key": "k1",
    });
    let (status, body) = s.call("POST", "/v1/tasks", &t, Some(req.clone())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "sent");
    let task_ref = body["task"]["ref"].as_str().unwrap().to_owned();
    assert_eq!(
        task_ref,
        format!("{}:{NEW_PAGE}", database_ref(&s.personal))
    );
    assert_eq!(s.audited_actor(), "claude-mac");
    assert_eq!(
        s.api.hub.outbox().counts().unwrap(),
        vec![(Status::Done, 1)]
    );
    let entry = s
        .api
        .hub
        .outbox()
        .get(body["outbox_id"].as_i64().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(entry.idempotency_key, "agent:claude-mac:k1");
    assert_eq!(entry.payload["draft"]["title"], "Clean the gutter");

    // The same key again: the same write, nothing new created.
    let (status, again) = s.call("POST", "/v1/tasks", &t, Some(req)).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["outbox_id"], body["outbox_id"]);
    assert_eq!(again["status"], "sent");
    assert_eq!(again["task"]["ref"], task_ref.as_str());
    assert_eq!(s.requests("POST", "/v1/pages").await, 1);

    let mut seen = Vec::new();
    while let Ok(Some(e)) = tokio::time::timeout(Duration::from_millis(100), events.next()).await {
        seen.push(e);
    }
    assert!(seen.contains(&HubEvent::WriteFinished {
        outbox_id: body["outbox_id"].as_i64().unwrap(),
        account: "personal".into(),
        status: WriteStatus::Sent,
        task: Some(task_ref.clone()),
    }));
    assert!(
        seen.iter()
            .any(|e| matches!(e, HubEvent::TaskChanged { task: Some(r), .. } if *r == task_ref))
    );
}

#[tokio::test]
async fn create_task_is_refused_for_read_only_accounts_and_without_scope() {
    let s = setup().await;
    let work_db = database_ref(&s.work);
    let writer = s.token("work-writer", &["tasks:write:work"]);
    for (token, body) in [
        (
            writer.as_str(),
            json!({ "title": "x", "database": work_db }),
        ),
        (TOKEN, json!({ "title": "x", "database": work_db })),
        (TOKEN, json!({ "title": "x", "project": "harbor" })),
    ] {
        let (status, res) = s.call("POST", "/v1/tasks", token, Some(body)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{res}");
        assert!(
            res["error"].as_str().unwrap().contains("read-only"),
            "{res}"
        );
    }
    // Write access elsewhere does not cover this account.
    let reader = s.token("reader", &["tasks:read", "tasks:write:work"]);
    let (status, res) = s
        .call(
            "POST",
            "/v1/tasks",
            &reader,
            Some(json!({ "title": "x", "project": "home" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        res["error"],
        "token \"reader\" lacks the scope tasks:write:personal"
    );
    for bad in [
        json!({ "title": "x" }),
        json!({ "title": "  ", "project": "home" }),
        json!({ "title": "x", "database": "nope" }),
        json!({ "title": "x", "project": "home", "assignees": ["sam"] }),
        json!({ "title": "x", "project": "home", "due": "next friday" }),
    ] {
        let (status, res) = s.call("POST", "/v1/tasks", TOKEN, Some(bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{res}");
    }
    assert!(s.api.hub.outbox().counts().unwrap().is_empty());
    assert_eq!(s.requests("POST", "/v1/pages").await, 0);
}

#[tokio::test]
async fn writes_without_any_write_scope_are_refused_before_validation() {
    let s = setup().await;
    let reader = s.token("reader", &["tasks:read", "suggestions:write"]);
    for (method, uri, body) in [
        ("POST", "/v1/tasks", json!({ "title": "x", "project": "p" })),
        (
            "POST",
            "/v1/tasks",
            json!({ "title": "x", "database": "nope" }),
        ),
        ("POST", "/v1/tasks", json!({ "title": "x" })),
        ("PATCH", "/v1/tasks/not-a-ref", json!({ "title": "x" })),
        ("PATCH", "/v1/tasks/not-a-ref", json!({})),
    ] {
        let (status, res) = s.call(method, uri, &reader, Some(body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {res}");
        assert_eq!(
            res["error"], "token \"reader\" lacks the scope tasks:write",
            "{method} {uri}"
        );
    }
    // With some write scope, validation and the per-account check follow.
    let writer = s.token("writer", &["tasks:write:personal"]);
    let (status, res) = s
        .call(
            "POST",
            "/v1/tasks",
            &writer,
            Some(json!({ "title": "x", "project": "p" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{res}");
    assert_eq!(res["error"], "unknown project \"p\"");
}

#[tokio::test]
async fn update_task_replaces_the_assignees() {
    let s = setup().await;
    let t = s.token("atrium-app", &["tasks:write:personal"]);
    let uri = format!("/v1/tasks/{}", s.old_ref());
    let (status, body) = s
        .call("PATCH", &uri, &t, Some(json!({ "assignees": ["nobody"] })))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "unknown person \"nobody\"");

    Mock::given(method("PATCH"))
        .and(path(format!("/v1/pages/{OLD_PAGE}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(fixture_page(OLD_PAGE)))
        .mount(&s.server)
        .await;
    let (status, body) = s
        .call("PATCH", &uri, &t, Some(json!({ "assignees": ["anton"] })))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "sent", "{body}");
    let reqs = s.server.received_requests().await.unwrap();
    let patch = reqs
        .iter()
        .rfind(|r| r.method.as_str() == "PATCH" && r.url.path() == format!("/v1/pages/{OLD_PAGE}"))
        .expect("a page update");
    let sent: Value = serde_json::from_slice(&patch.body).unwrap();
    let people = sent["properties"]
        .as_object()
        .unwrap()
        .values()
        .find_map(|v| v.get("people"))
        .expect("an assignee property");
    assert_eq!(people.as_array().unwrap().len(), 1, "{sent}");
}

#[tokio::test]
async fn update_task_can_clear_the_due_date() {
    let s = setup().await;
    let t = s.token("hermes", &["tasks:write:personal"]);
    let uri = format!("/v1/tasks/{}", s.old_ref());
    let (status, body) = s
        .call("PATCH", &uri, &t, Some(json!({ "clear_due": true })))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "sent", "{body}");
    assert_eq!(body["task"]["ref"], s.old_ref());
    assert!(body["task"].get("due").is_none(), "{body}");
    assert_eq!(s.audited_actor(), "hermes");
    let cached = s
        .api
        .tasks
        .get(&atrium_core::api::parse_task_ref(&s.old_ref()).unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(cached.due, None);
    assert_eq!(
        s.requests("PATCH", &format!("/v1/pages/{OLD_PAGE}")).await,
        1
    );

    for (body, want) in [
        (json!({}), StatusCode::BAD_REQUEST),
        (
            json!({ "due": "2026-12-01", "clear_due": true }),
            StatusCode::BAD_REQUEST,
        ),
        (json!({ "title": " " }), StatusCode::BAD_REQUEST),
    ] {
        let (status, res) = s.call("PATCH", &uri, &t, Some(body)).await;
        assert_eq!(status, want, "{res}");
    }
    let missing = format!(
        "/v1/tasks/{}:c0000000-0000-4000-8000-00000000dead",
        database_ref(&s.personal)
    );
    let (status, _) = s
        .call("PATCH", &missing, &t, Some(json!({ "title": "x" })))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = s
        .call(
            "PATCH",
            &format!("/v1/tasks/{}", s.work_ref()),
            TOKEN,
            Some(json!({ "status": "done" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = s
        .call(
            "PATCH",
            &format!("/v1/tasks/{}", s.work_ref()),
            &t,
            Some(json!({ "status": "done" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn agent_suggestions_wait_for_review_and_are_idempotent() {
    let s = setup().await;
    let rules = s.token(
        "rules",
        &["suggestions:write", "events", "tasks:read:personal"],
    );
    let res = open_events(&s, &rules).await;
    s.api.events.emit(HubEvent::SuggestionCreated {
        id: uuid::Uuid::new_v4(),
        account: Some("work".into()),
    });
    let req = json!({
        "title": "Follow up on the gutter quote",
        "project": "home",
        "status": "todo",
        "body": "Noticed in the email thread.",
        "idempotency_key": "quote-1",
    });
    let (status, first) = s
        .call("POST", "/v1/suggestions", &rules, Some(req.clone()))
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["status"], "pending");
    assert_eq!(first["origin"]["kind"], "agent");
    assert_eq!(first["origin"]["client"], "rules");
    assert_eq!(
        first["action"]["target"]["container_id"],
        s.personal.container_id.as_str()
    );
    let (_, second) = s.call("POST", "/v1/suggestions", &rules, Some(req)).await;
    assert_eq!(second["id"], first["id"]);

    let (_, list) = s.call("GET", "/v1/suggestions", TOKEN, None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["id"], first["id"]);

    // Only the personal suggestion's event arrives, once.
    let got = sse_events(res.into_body(), 1).await;
    assert_eq!(got[0].0, "suggestion.created");
    assert_eq!(got[0].1["id"], first["id"]);

    let (status, _) = s
        .call(
            "POST",
            "/v1/suggestions",
            &s.token("reader", &["tasks:read"]),
            Some(json!({ "title": "x" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = s
        .call(
            "POST",
            "/v1/suggestions",
            &rules,
            Some(json!({ "title": "x", "database": database_ref(&s.work) })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    // A project without a writable database leaves the target open.
    let (status, body) = s
        .call(
            "POST",
            "/v1/suggestions",
            &rules,
            Some(json!({ "title": "Check the berth invoice", "project": "harbor" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["action"]["target"].is_null());
}

#[tokio::test]
async fn a_repeated_accept_does_not_reveal_a_task_written_to_another_account() {
    let s = setup().await;
    // A work suggestion (by its project), accepted by the owner into personal.
    let (status, body) = s
        .call(
            "POST",
            "/v1/suggestions",
            TOKEN,
            Some(json!({ "title": "Work", "project": "harbor" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["id"].as_str().unwrap().to_owned();
    let accept = |target: &ContainerRef| json!({ "draft": { "title": "Work", "target": target, "status": "todo" }});
    let (status, body) = s
        .call(
            "POST",
            &format!("/v1/suggestions/{id}/accept"),
            TOKEN,
            Some(accept(&s.personal)),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // A reviewer who can see the work suggestion but not personal tasks gets
    // nothing about the personal write.
    let reviewer = s.token(
        "work-reviewer",
        &["suggestions:review", "tasks:read:work", "tasks:write:work"],
    );
    let (status, body) = s
        .call(
            "POST",
            &format!("/v1/suggestions/{id}/accept"),
            &reviewer,
            Some(accept(&s.work)),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.to_string().contains("notion.so"), "{body}");
}

#[tokio::test]
async fn an_agent_suggestion_with_a_long_body_can_be_accepted_unchanged() {
    let s = setup().await;
    // Over the capture form's notes limit, within an agent body's.
    let body = "x".repeat(25_000);
    let (status, created) = s
        .call(
            "POST",
            "/v1/suggestions",
            TOKEN,
            Some(json!({ "title": "Long", "database": database_ref(&s.personal), "status": "todo", "body": body })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_str().unwrap();
    let draft = json!({ "draft": { "title": "Long", "target": s.personal, "status": "todo", "body": body } });
    let (status, res) = s
        .call(
            "POST",
            &format!("/v1/suggestions/{id}/accept"),
            TOKEN,
            Some(draft),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
}

#[tokio::test]
async fn suggestions_are_only_reviewable_by_tokens_that_may_read_their_account() {
    let s = setup().await;
    let work_events = s.token("work-events", &["events", "tasks:read:work"]);
    let res = open_events(&s, &work_events).await;
    let mut ids = Vec::new();
    for req in [
        json!({ "title": "Personal", "project": "home", "status": "todo", "body": "gutter" }),
        // No writable database: the account comes from the project.
        json!({ "title": "Work", "project": "harbor", "body": "berth contract" }),
        // Neither: could be about any account.
        json!({ "title": "Unplaced", "body": "something" }),
    ] {
        let (status, body) = s.call("POST", "/v1/suggestions", TOKEN, Some(req)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        ids.push(body["id"].as_str().unwrap().to_owned());
    }
    let (personal, work, unplaced) = (&ids[0], &ids[1], &ids[2]);
    // The project's account is on the work suggestion's event.
    let got = sse_events(res.into_body(), 1).await;
    assert_eq!(got[0].0, "suggestion.created");
    assert_eq!(got[0].1["id"], work.as_str());
    assert_eq!(got[0].1["account"], "work");

    let reviewer = s.token(
        "reviewer",
        &[
            "suggestions:review",
            "tasks:read:personal",
            "tasks:write:personal",
            "events",
        ],
    );
    let (status, list) = s.call("GET", "/v1/suggestions", &reviewer, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let listed: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(listed, [personal.as_str()]);
    // `limit` counts visible suggestions only.
    let (_, list) = s
        .call("GET", "/v1/suggestions?limit=1", &reviewer, None)
        .await;
    assert_eq!(list[0]["id"], personal.as_str());

    for id in [work, unplaced] {
        let (status, body) = s
            .call("GET", &format!("/v1/suggestions/{id}"), &reviewer, None)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(body.to_string().contains("no suggestion"), "{body}");
        let (status, _) = s
            .call(
                "POST",
                &format!("/v1/suggestions/{id}/dismiss"),
                &reviewer,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let accept = json!({ "draft": {
            "title": "Moved to personal",
            "target": s.personal,
        }});
        let (status, _) = s
            .call(
                "POST",
                &format!("/v1/suggestions/{id}/accept"),
                &reviewer,
                Some(accept),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    assert!(s.api.hub.outbox().counts().unwrap().is_empty());
    let (status, body) = s
        .call(
            "GET",
            &format!("/v1/suggestions/{personal}"),
            &reviewer,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["action"]["body"], "gutter");

    // Reading every account shows all three, still pending.
    let all = s.token("all", &["suggestions:review", "tasks:read"]);
    let (_, list) = s.call("GET", "/v1/suggestions", &all, None).await;
    assert_eq!(list.as_array().unwrap().len(), 3);
    for id in [work, unplaced] {
        let (status, body) = s
            .call("GET", &format!("/v1/suggestions/{id}"), &all, None)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "pending");
    }

    // Suggestion events follow the same rule.
    let res = open_events(&s, &reviewer).await;
    for account in [None, Some("work"), Some("personal")] {
        s.api.events.emit(HubEvent::SuggestionUpdated {
            id: uuid::Uuid::new_v4(),
            status: atrium_core::suggestion::SuggestionStatus::Dismissed,
            account: account.map(Into::into),
        });
    }
    let got = sse_events(res.into_body(), 1).await;
    assert_eq!(got[0].0, "suggestion.updated");
    assert_eq!(got[0].1["account"], "personal");
}

#[tokio::test]
async fn mcp_refuses_browser_origins_outside_the_allow_list() {
    let s = setup().await;
    let agent = s.token("browser", &["tasks:read:personal"]);
    let call = json!({ "name": "today", "arguments": {} });
    for origin in [
        "https://evil.example",
        "http://dashboard.example",
        "https://dashboard.example:8443",
        "null",
    ] {
        let (status, body) = s
            .mcp_from(Some(origin), &agent, 1, "tools/call", call.clone())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{origin}: {body}");
    }
    for origin in [Some("https://dashboard.example"), None] {
        let (status, body) = s
            .mcp_from(origin, &agent, 1, "tools/call", call.clone())
            .await;
        assert_eq!(status, StatusCode::OK, "{origin:?}: {body}");
        assert_eq!(body["isError"], false, "{body}");
    }
}

#[tokio::test]
async fn mcp_tools_run_as_the_calling_token() {
    let s = setup().await;
    let agent = s.token(
        "claude-mac",
        &[
            "tasks:read:personal",
            "tasks:write:personal",
            "suggestions:write",
            "search",
        ],
    );

    let (status, init) = s
        .mcp(
            &agent,
            1,
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "0" }
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{init}");
    assert_eq!(init["serverInfo"]["name"], "atrium");
    assert!(init["instructions"].as_str().unwrap().contains("read-only"));

    let (_, list) = s.mcp(&agent, 2, "tools/list", json!({})).await;
    let names: Vec<&str> = list["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "today",
            "list_tasks",
            "review_tasks",
            "get_task",
            "get_task_body",
            "get_database",
            "list_projects",
            "list_people",
            "update_project",
            "create_task",
            "update_task",
            "delete_task",
            "create_suggestion",
            "inbox_list",
            "inbox_get",
            "inbox_add",
            "inbox_complete",
            "inbox_return",
            "list_meetings",
            "get_meeting_body",
            "list_calendars",
            "create_meeting",
            "update_meeting",
            "delete_meeting",
            "search_context"
        ]
    );
    let create = list["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "create_task")
        .unwrap();
    assert!(create["inputSchema"]["properties"]["due"].is_object());
    assert_eq!(create["inputSchema"]["required"], json!(["title"]));

    let text = |r: &Value| -> Value {
        serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let (_, today) = s
        .mcp(
            &agent,
            3,
            "tools/call",
            json!({ "name": "today", "arguments": {} }),
        )
        .await;
    assert_eq!(today["isError"], false, "{today}");
    let today = text(&today);
    assert_eq!(titles(&today["tasks"]), ["Fix the gutter", "Pay the rent"]);
    assert_eq!(today["date"], s.today.to_string());

    let (_, created) = s
        .mcp(
            &agent,
            4,
            "tools/call",
            json!({ "name": "create_task", "arguments": {
                "title": "Order gutter guards", "project": "home", "status": "todo", "due": "2026-11-20"
            }}),
        )
        .await;
    assert_eq!(created["isError"], false, "{created}");
    let created = text(&created);
    assert_eq!(created["status"], "sent");
    assert!(
        created["task"]["ref"]
            .as_str()
            .unwrap()
            .starts_with("notion:personal:")
    );
    assert_eq!(s.audited_actor(), "claude-mac");

    // Refusals are tool errors with a message, not protocol errors.
    let (status, refused) = s
        .mcp(
            &agent,
            5,
            "tools/call",
            json!({ "name": "create_task", "arguments": {
                "title": "x", "database": database_ref(&s.work)
            }}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(
        refused["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("lacks the scope tasks:write:work")
    );
    let reader = s.token("reader", &["tasks:read:personal"]);
    let (_, refused) = s
        .mcp(
            &reader,
            6,
            "tools/call",
            json!({ "name": "search_context", "arguments": { "query": "launch" } }),
        )
        .await;
    assert_eq!(refused["isError"], true);
    assert_eq!(
        refused["content"][0]["text"],
        "token \"reader\" lacks the scope search"
    );
    let (_, bad) = s
        .mcp(
            &agent,
            7,
            "tools/call",
            json!({ "name": "list_tasks", "arguments": { "due_before": "2026-11-20" } }),
        )
        .await;
    assert_eq!(bad["isError"], true);
    assert!(
        bad["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("due_before")
    );

    // The work task stays invisible through MCP as well.
    let (_, got) = s
        .mcp(
            &agent,
            8,
            "tools/call",
            json!({ "name": "get_task", "arguments": { "ref": s.work_ref() } }),
        )
        .await;
    assert_eq!(got["isError"], true);

    // Without a token: 401 before MCP sees the request.
    let req = Request::post("/mcp")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let res = s.app().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

/// Stores the personal database's fields as a sync pass would.
async fn sync_fields(s: &Setup) {
    let m = s.api.hub.connector().mapper(&s.personal).await.unwrap();
    let fields = crate::tasks::Fields {
        statuses: m.statuses(),
        properties: m.properties_info(),
    };
    s.api.tasks.set_fields(&s.personal, &fields).unwrap();
}

#[tokio::test]
async fn databases_list_their_statuses_and_properties() {
    let s = setup().await;
    let t = s.token("agent", &["tasks:read"]);
    let (_, before) = s.call("GET", "/v1/projects", &t, None).await;
    assert!(before["databases"][0].get("statuses").is_none(), "{before}");
    sync_fields(&s).await;

    let (status, projects) = s.call("GET", "/v1/projects", &t, None).await;
    assert_eq!(status, StatusCode::OK);
    let db = projects["databases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["ref"] == database_ref(&s.personal))
        .unwrap();
    assert_eq!(
        db["statuses"][1],
        json!({ "name": "Doing", "status": "in_progress", "group": "In progress", "color": "blue" })
    );
    // Lists stay short: no properties there.
    assert!(db.get("properties").is_none());

    let uri = format!("/v1/databases/{}", database_ref(&s.personal));
    let (status, db) = s.call("GET", &uri, &t, None).await;
    assert_eq!(status, StatusCode::OK, "{db}");
    let props = db["properties"].as_array().unwrap();
    let sprint = props.iter().find(|p| p["name"] == "Sprint").unwrap();
    assert_eq!(sprint["type"], "select");
    assert_eq!(sprint["writable"], true);
    let stage = props.iter().find(|p| p["name"] == "Stage").unwrap();
    assert_eq!(stage["field"], "status");
    assert!(props.iter().all(|p| p["name"] != "atrium_id"));

    let (status, _) = s
        .call("GET", "/v1/databases/notion:personal:nope", &t, None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = s.call("GET", "/v1/databases/junk", &t, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn updates_take_status_options_and_properties_by_name() {
    let s = setup().await;
    sync_fields(&s).await;
    let t = s.token("agent", &["tasks:write:personal"]);
    let uri = format!("/v1/tasks/{}", s.old_ref());
    for (body, want) in [
        (
            json!({ "status_option": "Shipped" }),
            "not a status of this database",
        ),
        (
            json!({ "status": "done", "status_option": "Archived" }),
            "not both",
        ),
        (
            json!({ "properties": { "Nope": 1 } }),
            "no property \"Nope\"",
        ),
        (
            json!({ "properties": { "Stage": "Doing" } }),
            "set status instead",
        ),
        (
            json!({ "properties": { "Late": true } }),
            "cannot be written",
        ),
        (
            json!({ "body_version": "abc" }),
            "body_version goes with body",
        ),
        (json!({ "body": "x", "append_body": "y" }), "not both"),
    ] {
        let (status, res) = s.call("PATCH", &uri, &t, Some(body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {res}");
        assert!(
            res["error"].as_str().unwrap().contains(want),
            "{body}: {res}"
        );
    }

    let mut written = fixture_page(OLD_PAGE);
    written["properties"]["Stage"]["status"]["name"] = "Archived".into();
    Mock::given(method("PATCH"))
        .and(path(format!("/v1/pages/{OLD_PAGE}")))
        .and(body_partial_json(json!({ "properties": {
            "Stage": { "status": { "name": "Archived" } },
            "Sprint": { "select": { "name": "Sprint 7" } },
        } })))
        .respond_with(ResponseTemplate::new(200).set_body_json(written))
        .expect(1)
        .mount(&s.server)
        .await;
    let (status, res) = s
        .call(
            "PATCH",
            &uri,
            &t,
            Some(json!({ "status_option": "archived", "properties": { "Sprint": "Sprint 7" } })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["status"], "sent", "{res}");
    assert_eq!(res["task"]["status_option"], "Archived");
    assert_eq!(res["task"]["status"], "done");
    assert_eq!(res["task"]["properties"]["Sprint"], "Sprint 7");

    // tasks.get carries the properties, lists do not.
    let r = s.token("reader", &["tasks:read"]);
    let (_, task) = s.call("GET", &uri, &r, None).await;
    assert_eq!(task["properties"]["Estimate"], 3.0, "{task}");
    let (_, list) = s.call("GET", "/v1/tasks?include_done=true", &r, None).await;
    assert!(
        list["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t.get("properties").is_none())
    );
}

#[tokio::test]
async fn task_bodies_are_read_and_appended_to() {
    let s = setup().await;
    let children = format!("/v1/blocks/{OLD_PAGE}/children");
    Mock::given(method("GET"))
        .and(path(&children))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "next_cursor": null, "has_more": false, "results": [
                { "object": "block", "id": "b1", "type": "to_do", "has_children": false,
                  "to_do": { "checked": true, "rich_text": [{ "type": "text", "plain_text": "Buy a ladder" }] } }
            ]
        })))
        .mount(&s.server)
        .await;
    let r = s.token("reader", &["tasks:read"]);
    let (status, body) = s
        .call("GET", &format!("/v1/tasks/{}/body", s.old_ref()), &r, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["markdown"], "- [x] Buy a ladder\n");
    assert_eq!(body["editable"], true);
    assert_eq!(body["ref"], s.old_ref());

    // A read-only account's body reads as not editable.
    Mock::given(method("GET"))
        .and(path(
            "/v1/blocks/c0000000-0000-4000-8000-0000000000c1/children",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "next_cursor": null, "has_more": false, "results": []
        })))
        .mount(&s.server)
        .await;
    let (_, body) = s
        .call("GET", &format!("/v1/tasks/{}/body", s.work_ref()), &r, None)
        .await;
    assert_eq!(body["editable"], false, "{body}");
    assert_eq!(body["reason"], "the account is read-only");

    Mock::given(method("PATCH"))
        .and(path(&children))
        .and(body_partial_json(
            json!({ "children": [{ "type": "paragraph" }] }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "next_cursor": null, "has_more": false, "results": []
        })))
        .expect(1)
        .mount(&s.server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/pages/{OLD_PAGE}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(fixture_page(OLD_PAGE)))
        .mount(&s.server)
        .await;
    let w = s.token("agent", &["tasks:write:personal"]);
    let (status, res) = s
        .call(
            "PATCH",
            &format!("/v1/tasks/{}", s.old_ref()),
            &w,
            Some(json!({ "append_body": "Called the landlord." })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["status"], "sent", "{res}");
}

#[tokio::test]
async fn a_hand_off_asked_of_another_machine_is_claimed_once_and_recorded() {
    let s = setup().await;
    number_tasks(&s);
    let pc = s.token("pc", &["tasks:read:personal", "tasks:write:personal"]);
    let phone = s.token("phone", &["tasks:read:personal", "tasks:write:personal"]);
    let reader = s.token("pixel", &["tasks:read:personal"]);
    let report = json!({
        "label": "DESKTOP-1", "os": "windows",
        "models": [{ "label": "Opus" }],
        "places": [{ "repo": "github.com/me/garden", "path": "D:\\Projects\\garden" }],
        "active_at": Utc::now(),
    });
    let (status, m) = s
        .call("POST", "/v1/handoff/machines/pc-1", &pc, Some(report))
        .await;
    assert_eq!(status, StatusCode::OK, "{m}");
    assert_eq!(m["online"], true);
    let (_, ms) = s.call("GET", "/v1/handoff/machines", &reader, None).await;
    assert_eq!(ms["machines"][0]["label"], "DESKTOP-1");

    // A project names its repository.
    let (status, p) = s
        .call(
            "PATCH",
            "/v1/projects/home",
            &phone,
            Some(json!({ "repo": "GitHub.com/me/garden" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{p}");
    assert_eq!(p["repo"]["repo"], "github.com/me/garden");
    assert_eq!(p["repo"]["base"], "main");
    let (_, list) = s.call("GET", "/v1/projects", &reader, None).await;
    let home = list["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == "home")
        .unwrap()
        .clone();
    assert_eq!(home["repo"]["repo"], "github.com/me/garden");

    // Refused: an unknown model or repository, or a reader.
    for (body, who, want) in [
        (
            json!({ "machine": "pc-1", "model": "Sol" }),
            &phone,
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "machine": "pc-1", "model": "Opus", "repo": "github.com/me/other" }),
            &phone,
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "machine": "nope", "model": "Opus" }),
            &phone,
            StatusCode::NOT_FOUND,
        ),
        (
            json!({ "machine": "pc-1", "model": "Opus" }),
            &reader,
            StatusCode::FORBIDDEN,
        ),
    ] {
        let (status, b) = s
            .call("POST", "/v1/tasks/TAS-1/handoff/request", who, Some(body))
            .await;
        assert_eq!(status, want, "{b}");
    }

    let req = json!({ "machine": "pc-1", "model": "Opus", "mode": "do", "repo": "github.com/me/garden", "note": "Be brief" });
    let (status, job) = s
        .call("POST", "/v1/tasks/TAS-1/handoff/request", &phone, Some(req))
        .await;
    assert_eq!(status, StatusCode::OK, "{job}");
    assert_eq!(job["state"], "pending");
    assert_eq!(job["machine_label"], "DESKTOP-1");
    let id = job["id"].as_i64().unwrap();

    let (_, pending) = s
        .call("GET", "/v1/handoff/machines/pc-1/jobs", &pc, None)
        .await;
    assert_eq!(pending["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(pending["jobs"][0]["mode"], "do");
    let claim = format!("/v1/handoff/jobs/{id}/claim");
    let (status, _) = s.call("POST", &claim, &pc, None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = s.call("POST", &claim, &pc, None).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let link = "https://app.t3.codes/threads/env/mcp%3Apc";
    let finish = json!({ "thread": { "thread_id": "mcp:pc", "link": link, "model": "Opus", "machine": "DESKTOP-1" } });
    let (status, done) = s
        .call(
            "POST",
            &format!("/v1/handoff/jobs/{id}/finish"),
            &pc,
            Some(finish),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["state"], "started");
    let (_, job) = s
        .call("GET", &format!("/v1/handoff/jobs/{id}"), &reader, None)
        .await;
    assert_eq!(job["thread"]["link"], link);
    let (_, task) = s.call("GET", "/v1/tasks/TAS-1", &reader, None).await;
    assert_eq!(task["thread"]["machine"], "DESKTOP-1");
    assert_eq!(task["thread"]["started_by"], "pc");
}

#[tokio::test]
async fn inbox_items_wait_for_a_decision_one_action_each() {
    let s = setup().await;
    let agent = s.token("rules", &["inbox:add", "tasks:read"]);
    let me = s.token(
        "atrium-app",
        &["inbox:review", "tasks:read", "tasks:write:personal"],
    );
    let email = json!({
        "kind": "email", "message_id": "m1", "account": "personal",
        "from": "Mara", "subject": "Lease renewal",
    });
    // One email that asks for three things makes three items.
    let new_task = json!({
        "action": { "action": "create_task", "title": "Send the signed lease back",
                    "project": "home", "status": "todo" },
        "source": email, "idempotency_key": "lease-1",
    });
    let (status, a) = s
        .call("POST", "/v1/inbox", &agent, Some(new_task.clone()))
        .await;
    assert_eq!(status, StatusCode::OK, "{a}");
    assert_eq!(a["kind"], "suggestion");
    assert_eq!(a["state"], "ready");
    assert_eq!(a["source_key"], "email:personal:m1");
    assert_eq!(a["account"], "personal");
    assert_eq!(a["added_by"], "rules");
    assert_eq!(
        a["action"]["target"]["container_id"],
        s.personal.container_id.as_str()
    );
    let (_, again) = s.call("POST", "/v1/inbox", &agent, Some(new_task)).await;
    assert_eq!(again["id"], a["id"]);

    let (status, b) = s
        .call(
            "POST",
            "/v1/inbox",
            &agent,
            Some(json!({
                "action": { "action": "update_task", "task": s.old_ref(),
                            "change": { "priority": "high" } },
                "source": email,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{b}");
    assert_eq!(b["title"], "Fix the gutter");
    assert_eq!(b["action"]["task"], s.old_ref());
    let (status, c) = s
        .call(
            "POST",
            "/v1/inbox",
            &agent,
            Some(json!({
                "action": { "action": "create_event", "title": "Flat inspection",
                            "calendar": "notion:personal:cal1",
                            "start": "2026-11-20T10:00:00+00:00" },
                "source": email,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{c}");
    assert_eq!(c["account"], "personal");

    // An item is one action or one note, never both or neither.
    for bad in [
        json!({ "title": "Nothing to do" }),
        json!({ "action": { "action": "create_task", "title": "x" },
                "note": { "note_id": "n1", "title": "y" } }),
    ] {
        let (status, body) = s.call("POST", "/v1/inbox", &agent, Some(bad)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }

    let (status, list) = s.call("GET", "/v1/inbox", &me, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list.as_array().unwrap().len(), 3);
    assert!(
        list.as_array()
            .unwrap()
            .iter()
            .all(|i| i["source_key"] == "email:personal:m1")
    );

    // Agents propose; only the user accepts.
    Mock::given(method("PATCH"))
        .and(path(format!("/v1/pages/{OLD_PAGE}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(fixture_page(OLD_PAGE)))
        .mount(&s.server)
        .await;
    let b_id = b["id"].as_str().unwrap();
    let (status, _) = s
        .call(
            "POST",
            &format!("/v1/inbox/{b_id}/accept"),
            &agent,
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, done) = s
        .call(
            "POST",
            &format!("/v1/inbox/{b_id}/accept"),
            &me,
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["item"]["state"], "done");
    assert_eq!(done["item"]["decided_by"], "atrium-app");
    assert_eq!(done["write"]["status"], "sent", "{done}");
    let (_, repeat) = s
        .call(
            "POST",
            &format!("/v1/inbox/{b_id}/accept"),
            &me,
            Some(json!({})),
        )
        .await;
    assert_eq!(repeat["outbox_id"], done["outbox_id"]);
    assert_eq!(
        s.requests("PATCH", &format!("/v1/pages/{OLD_PAGE}")).await,
        1
    );

    // The edited action keeps the item's kind.
    let a_id = a["id"].as_str().unwrap();
    let (status, body) = s
        .call(
            "POST",
            &format!("/v1/inbox/{a_id}/accept"),
            &me,
            Some(json!({ "action": { "action": "create_event", "title": "x",
                                     "calendar": "notion:personal:cal1" } })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, done) = s
        .call(
            "POST",
            &format!("/v1/inbox/{a_id}/accept"),
            &me,
            Some(
                json!({ "action": { "action": "create_task", "title": "Send the lease back",
                                     "target": s.personal, "status": "todo", "due": "2026-11-21" } }),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["write"]["status"], "sent", "{done}");
    assert_eq!(s.audited_actor(), "atrium-app");

    let c_id = c["id"].as_str().unwrap();
    let (status, body) = s
        .call("POST", &format!("/v1/inbox/{c_id}/dismiss"), &me, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "dismissed");
    let (status, _) = s
        .call(
            "POST",
            &format!("/v1/inbox/{c_id}/accept"),
            &me,
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, list) = s.call("GET", "/v1/inbox", &me, None).await;
    assert!(list.as_array().unwrap().is_empty(), "{list}");
    let (_, list) = s
        .call("GET", "/v1/inbox?state=done,dismissed", &me, None)
        .await;
    assert_eq!(list.as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn the_user_says_why_an_item_is_wrong() {
    let s = setup().await;
    let agent = s.token("claude-mac", &["inbox:add", "tasks:read"]);
    let me = s.token("atrium-app", &["inbox:review", "tasks:read"]);
    let (_, item) = s
        .call(
            "POST",
            "/v1/inbox",
            &agent,
            Some(
                json!({ "action": { "action": "create_task", "title": "Reply to Lena",
                                     "project": "home", "status": "todo" } }),
            ),
        )
        .await;
    let id = item["id"].as_str().unwrap();
    let url = format!("/v1/inbox/{id}/feedback");
    let (status, _) = s
        .call(
            "POST",
            &url,
            &agent,
            Some(json!({ "reason": "not_for_me" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "only the user");
    let (status, _) = s
        .call("POST", &format!("/v1/inbox/{id}/dismiss"), &me, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let long = "x".repeat(400);
    let (status, body) = s
        .call(
            "POST",
            &url,
            &me,
            Some(json!({ "reason": "already_done", "comment": format!("  {long}  ") })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "dismissed");
    assert_eq!(body["feedback"]["reason"], "already_done");
    assert_eq!(body["feedback"]["comment"].as_str().unwrap().len(), 300);
    let (_, got) = s.call("GET", &format!("/v1/inbox/{id}"), &me, None).await;
    assert_eq!(got["feedback"]["reason"], "already_done");
    let (status, body) = s
        .call("POST", &url, &me, Some(json!({ "comment": "  " })))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.get("feedback").is_none(), "cleared: {body}");
    let (status, _) = s
        .call("POST", &url, &me, Some(json!({ "reason": "because" })))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "an unknown reason");
}

#[tokio::test]
async fn handed_off_items_leave_the_inbox_until_the_agent_completes_them() {
    let s = setup().await;
    let agent = s.token(
        "claude-mac",
        &["inbox:add", "tasks:read", "tasks:write:personal"],
    );
    let me = s.token("atrium-app", &["inbox:review", "tasks:read", "events"]);
    let add = |title: &str| json!({ "action": { "action": "create_task", "title": title, "project": "home", "status": "todo" } });
    let (_, item) = s
        .call("POST", "/v1/inbox", &agent, Some(add("Reply to Lena")))
        .await;
    let id = item["id"].as_str().unwrap().to_owned();
    let uri = |verb: &str| format!("/v1/inbox/{id}/{verb}");

    // Completing needs a hand-off first.
    let (status, _) = s
        .call("POST", &uri("complete"), &agent, Some(json!({})))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let res = open_events(&s, &me).await;
    let (status, body) = s
        .call(
            "POST",
            &uri("handoff"),
            &me,
            Some(
                json!({ "comment": "Due Monday", "link": "https://app.t3.codes/threads/x",
                         "machine": "mac" }),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "processing");
    assert_eq!(body["handoff"]["comment"], "Due Monday");
    assert_eq!(body["handoff"]["by"], "atrium-app");
    let got = sse_events(res.into_body(), 2).await;
    assert_eq!(got[1].0, "inbox.changed");
    assert_eq!(got[1].1["state"], "processing");

    let (_, list) = s.call("GET", "/v1/inbox", &me, None).await;
    assert!(list.as_array().unwrap().is_empty(), "{list}");
    let (_, list) = s.call("GET", "/v1/inbox?state=processing", &me, None).await;
    assert_eq!(list[0]["id"], id.as_str());

    // The agent can give it back, saying why.
    let (status, _) = s
        .call(
            "POST",
            &uri("return"),
            &agent,
            Some(json!({ "reason": " " })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = s
        .call(
            "POST",
            &uri("return"),
            &agent,
            Some(json!({ "reason": "Lena's address is not in the email" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "ready");
    assert_eq!(body["returned"], "Lena's address is not in the email");

    // Handed off again, the agent applies it with the change asked for.
    s.call(
        "POST",
        &uri("handoff"),
        &me,
        Some(json!({ "comment": "Due Monday" })),
    )
    .await;
    let (status, done) = s
        .call(
            "POST",
            &uri("complete"),
            &agent,
            Some(
                json!({ "action": { "action": "create_task", "title": "Reply to Lena",
                                     "target": s.personal, "status": "todo", "due": "2026-11-16" } }),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["item"]["state"], "done");
    assert_eq!(done["write"]["status"], "sent");
    assert_eq!(s.audited_actor(), "claude-mac");

    // Snoozed items stay listed, with their time, unless left out.
    let (_, other) = s
        .call("POST", "/v1/inbox", &agent, Some(add("Renew the domain")))
        .await;
    let other = other["id"].as_str().unwrap();
    let until = (Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
    let (status, body) = s
        .call(
            "POST",
            &format!("/v1/inbox/{other}/snooze"),
            &me,
            Some(json!({ "until": until })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["snoozed_until"].is_string(), "{body}");
    let (_, list) = s.call("GET", "/v1/inbox", &me, None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let (_, list) = s
        .call("GET", "/v1/inbox?hide_snoozed=true", &me, None)
        .await;
    assert!(list.as_array().unwrap().is_empty(), "{list}");
    let (_, body) = s
        .call(
            "POST",
            &format!("/v1/inbox/{other}/snooze"),
            &me,
            Some(json!({})),
        )
        .await;
    assert!(body.get("snoozed_until").is_none(), "{body}");
}

#[tokio::test]
async fn meeting_notes_and_skipped_email_come_into_the_inbox() {
    let s = setup().await;
    let watcher = s.token("watcher", &["inbox:add"]);
    let me = s.token("atrium-app", &["inbox:review", "tasks:read"]);
    let (status, note) = s
        .call(
            "POST",
            "/v1/inbox",
            &watcher,
            Some(
                json!({ "note": { "note_id": "n1", "title": "Atrium planning",
                                   "summary": "Ship the inbox before email." } }),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{note}");
    assert_eq!(note["kind"], "meeting_note");
    assert_eq!(note["source_key"], "note:n1");
    assert_eq!(note["steps"]["made"], 0);
    let id = note["id"].as_str().unwrap();
    // No calendar entry matches it, and this token reads no calendars.
    let (status, _) = s
        .call(
            "POST",
            &format!("/v1/inbox/{id}/push"),
            &me,
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = s
        .call(
            "POST",
            &format!("/v1/inbox/{id}/accept"),
            &me,
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // Handing a note off is processing it: it stays in the Inbox.
    let (status, body) = s
        .call(
            "POST",
            &format!("/v1/inbox/{id}/handoff"),
            &me,
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "ready");
    assert!(body["steps"]["processing_since"].is_string(), "{body}");
    let agent = s.token("claude", &["inbox:add", "tasks:read"]);
    let (status, body) = s
        .call(
            "POST",
            &format!("/v1/inbox/{id}/return"),
            &agent,
            Some(json!({ "reason": "cannot read the note" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["steps"]["processing_since"].is_null(), "{body}");
    assert_eq!(body["returned"], "cannot read the note");

    let skip = json!({ "account": "personal", "message_id": "m9", "from": "Bank",
                       "subject": "Your statement is ready", "reason": "notification" });
    let (status, skipped) = s
        .call("POST", "/v1/inbox/skipped", &watcher, Some(skip))
        .await;
    assert_eq!(status, StatusCode::OK, "{skipped}");
    let (_, log) = s.call("GET", "/v1/inbox/skipped", &me, None).await;
    assert_eq!(log[0]["subject"], "Your statement is ready");
    let sid = skipped["id"].as_i64().unwrap();
    let (status, item) = s
        .call(
            "POST",
            &format!("/v1/inbox/skipped/{sid}/promote"),
            &me,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{item}");
    assert_eq!(item["title"], "Follow up: Your statement is ready");
    assert_eq!(item["source_key"], "email:personal:m9");
    let (_, again) = s
        .call(
            "POST",
            &format!("/v1/inbox/skipped/{sid}/promote"),
            &me,
            None,
        )
        .await;
    assert_eq!(again["id"], item["id"]);
    let (_, log) = s.call("GET", "/v1/inbox/skipped", &me, None).await;
    assert_eq!(log[0]["promoted"], item["id"]);
}

#[tokio::test]
async fn agents_propose_and_complete_inbox_items_over_mcp() {
    let s = setup().await;
    let agent = s.token(
        "claude-mac",
        &["tasks:read", "tasks:write:personal", "inbox:add"],
    );
    let me = s.token("atrium-app", &["inbox:review", "tasks:read"]);
    let text = |r: &Value| -> Value {
        serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let (_, added) = s
        .mcp(
            &agent,
            1,
            "tools/call",
            json!({ "name": "inbox_add", "arguments": {
                "action": { "action": "update_task", "task": s.old_ref(),
                            "change": { "priority": "high" } },
                "source_key": "conversation:7",
            }}),
        )
        .await;
    assert_eq!(added["isError"], false, "{added}");
    let item = text(&added);
    assert_eq!(item["source_key"], "conversation:7");
    let id = item["id"].as_str().unwrap();

    // Not handed off yet: refused.
    let call = |n: u64, name: &str, args: Value| (n, json!({ "name": name, "arguments": args }));
    let (n, req) = call(2, "inbox_complete", json!({ "id": id }));
    let (_, res) = s.mcp(&agent, n, "tools/call", req).await;
    assert_eq!(res["isError"], true, "{res}");

    s.call(
        "POST",
        &format!("/v1/inbox/{id}/handoff"),
        &me,
        Some(json!({ "comment": "Make it urgent" })),
    )
    .await;
    let (n, req) = call(3, "inbox_get", json!({ "id": id }));
    let (_, got) = s.mcp(&agent, n, "tools/call", req).await;
    assert_eq!(text(&got)["handoff"]["comment"], "Make it urgent");

    Mock::given(method("PATCH"))
        .and(path(format!("/v1/pages/{OLD_PAGE}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(fixture_page(OLD_PAGE)))
        .mount(&s.server)
        .await;
    let (n, req) = call(
        4,
        "inbox_complete",
        json!({ "id": id, "action": { "action": "update_task", "task": s.old_ref(),
                                      "change": { "priority": "urgent" } } }),
    );
    let (_, done) = s.mcp(&agent, n, "tools/call", req).await;
    assert_eq!(done["isError"], false, "{done}");
    let done = text(&done);
    assert_eq!(done["item"]["state"], "done");
    assert_eq!(done["write"]["status"], "sent");
    assert_eq!(done["item"]["decided_by"], "claude-mac");
}

#[tokio::test]
async fn an_inbox_item_handed_off_to_another_machine_leaves_the_inbox_once_started() {
    let s = setup().await;
    let pc = s.token(
        "pc",
        &["tasks:read", "tasks:write:personal", "suggestions:review"],
    );
    let phone = s.token("phone", &["inbox:review", "tasks:read"]);
    let agent = s.token("rules", &["inbox:add", "tasks:read"]);
    let report = json!({ "label": "DESKTOP-1", "os": "windows", "models": [{ "label": "Opus" }],
                         "places": [], "active_at": Utc::now() });
    s.call("POST", "/v1/handoff/machines/pc-1", &pc, Some(report))
        .await;
    let (_, item) = s
        .call(
            "POST",
            "/v1/inbox",
            &agent,
            Some(
                json!({ "action": { "action": "create_task", "title": "Reply to Lena",
                                     "project": "home", "status": "todo" } }),
            ),
        )
        .await;
    let id = item["id"].as_str().unwrap();
    let uri = format!("/v1/inbox/{id}/handoff/request");
    let (status, _) = s
        .call(
            "POST",
            &uri,
            &agent,
            Some(json!({ "machine": "pc-1", "model": "Opus" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, job) = s
        .call(
            "POST",
            &uri,
            &phone,
            Some(json!({ "machine": "pc-1", "model": "Opus", "note": "Due Monday" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{job}");
    assert_eq!(job["item"], id);
    assert_eq!(job["task"], format!("inbox:{id}"));
    let job_id = job["id"].as_i64().unwrap();

    // Still in the Inbox until the thread has started.
    let (_, list) = s.call("GET", "/v1/inbox", &phone, None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);

    let (_, pending) = s
        .call("GET", "/v1/handoff/machines/pc-1/jobs", &pc, None)
        .await;
    assert_eq!(pending["jobs"][0]["item"], id, "{pending}");
    assert_eq!(pending["jobs"][0]["note"], "Due Monday");
    let (status, _) = s
        .call(
            "POST",
            &format!("/v1/handoff/jobs/{job_id}/claim"),
            &pc,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let link = "https://app.t3.codes/threads/env/mcp%3Apc";
    let finish = json!({ "thread": { "thread_id": "mcp:pc", "link": link, "model": "Opus",
                                     "machine": "DESKTOP-1" } });
    let (status, done) = s
        .call(
            "POST",
            &format!("/v1/handoff/jobs/{job_id}/finish"),
            &pc,
            Some(finish),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["state"], "started");
    assert!(done.get("warning").is_none(), "{done}");

    let (_, got) = s
        .call("GET", &format!("/v1/inbox/{id}"), &phone, None)
        .await;
    assert_eq!(got["state"], "processing");
    assert_eq!(got["handoff"]["comment"], "Due Monday");
    assert_eq!(got["handoff"]["link"], link);
    assert_eq!(got["handoff"]["by"], "phone");
    let (_, list) = s.call("GET", "/v1/inbox", &phone, None).await;
    assert!(list.as_array().unwrap().is_empty(), "{list}");
}

/// Gmail through the classifier (ADR 0033), against a fake Ollama on the
/// test server.
mod email_classify {
    use super::*;
    use crate::classify::GmailJobs;
    use crate::gmail::CLASSIFY;
    use atrium_google::gmail;
    use std::collections::BTreeMap;
    use wiremock::matchers::body_string_contains;

    fn message(id: &str, subject: &str, body: &str, headers: &[(&str, &str)]) -> gmail::Message {
        gmail::Message {
            id: id.into(),
            thread_id: format!("t-{id}"),
            history_id: Some(1),
            labels: vec!["INBOX".into()],
            received_at: Utc::now(),
            from: Some(gmail::Address {
                name: Some("Priya Nair".into()),
                email: "priya@harbor.example".into(),
            }),
            to: vec![],
            cc: vec![],
            subject: subject.into(),
            snippet: body.chars().take(40).collect(),
            body: body.into(),
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect::<BTreeMap<_, _>>(),
            attachments: vec![],
        }
    }

    async fn mac_is_back(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/api/embed"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"embeddings": [vec![0.03_f32; 1024]]})),
            )
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/ps"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"models": []})))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/tags"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"models": [
                {"name": "qwen3.5:4b-mxfp8"}, {"name": "qwen3.8:27b-dflash2-nvfp4"},
                {"name": "qwen3-embedding:0.6b"}
            ]})))
            .mount(server)
            .await;
        let chat = |answer: Value| {
            ResponseTemplate::new(200)
                .set_body_json(json!({"message": {"content": answer.to_string()}}))
        };
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .and(body_string_contains("You sort one email"))
            .respond_with(chat(
                json!({"label": "ask", "reason": "Priya asks for two things"}),
            ))
            .mount(server)
            .await;
        let item = |kind: &str, title: &str, project: Value| {
            json!({"kind": kind, "title": title, "project": project, "assignee": "anton",
                   "priority": "medium", "due": null, "task": null, "status": null,
                   "start": null, "minutes": null, "quote": "Could you…", "reason": "Priya needs it"})
        };
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .and(body_string_contains("You read one email"))
            .respond_with(chat(json!({"items": [
                item("task", "Send Priya the October invoice", json!("harbor")),
                item("reply", "Reply to Priya about the release notes", Value::Null),
            ]})))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn two_asks_become_two_items_and_a_newsletter_is_skipped_once_the_mac_is_back() {
        let s = setup().await;
        let api = &s.api;
        api.local_jobs
            .add_handler(CLASSIFY, Arc::new(GmailJobs::new(api)));
        let mail = |m: gmail::Message| {
            api.messages.insert("personal", &m).unwrap();
            api.local_jobs
                .enqueue(
                    CLASSIFY,
                    &format!("{CLASSIFY}:personal:{}", m.id),
                    Some("personal"),
                    &json!({"account": "personal", "message": m.id}),
                )
                .unwrap();
        };
        mail(message(
            "m1",
            "Invoice and release notes",
            "Could you send the October invoice? And can you tell me what you think of the notes?",
            &[],
        ));
        mail(message(
            "news",
            "Marina monthly",
            "News from the marina.",
            &[("list-unsubscribe-post", "List-Unsubscribe=One-Click")],
        ));

        // The Mac is away: the newsletter is decided by a rule, the email
        // that asks something waits.
        api.local_jobs.pass().await;
        let status = api.local_jobs.status().unwrap();
        assert_eq!(status.pending, 1, "{status:?}");
        assert!(status.waiting_since.is_some());
        let skipped = api
            .inbox
            .skipped(Utc::now() - chrono::Duration::days(1), 10)
            .unwrap();
        assert_eq!(skipped.len(), 1);
        assert!(
            skipped[0].reason.starts_with("newsletter"),
            "{}",
            skipped[0].reason
        );
        assert_eq!(skipped[0].subject.as_deref(), Some("Marina monthly"));

        mac_is_back(&s.server).await;
        api.local_jobs.pass().await;
        assert_eq!(api.local_jobs.status().unwrap().pending, 0);
        let p = crate::tokens::Principal::legacy();
        let items =
            crate::service::inbox::list(api, &p, atrium_core::inbox::InboxListQuery::default())
                .unwrap();
        let from_mail: Vec<_> = items
            .iter()
            .filter(|i| i.source_key == "email:personal:m1")
            .collect();
        assert_eq!(from_mail.len(), 2, "one item per ask");
        let mut titles: Vec<&str> = from_mail.iter().map(|i| i.title.as_str()).collect();
        titles.sort();
        assert_eq!(
            titles,
            [
                "Reply to Priya about the release notes",
                "Send Priya the October invoice"
            ]
        );
        // Decisions are kept for the scorer to learn from; the newsletter,
        // decided while the Mac was away, without an embedding.
        let rows: Vec<(String, String, bool)> =
            s.db.conn()
                .unwrap()
                .prepare("SELECT key, leaf, embedding IS NOT NULL FROM email_labels ORDER BY key")
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
        assert_eq!(
            rows,
            [
                ("email:personal:m1".into(), "ask".into(), true),
                ("email:personal:news".into(), "newsletter".into(), false),
            ]
        );
    }

    /// The extractor's prompt for one `email.classify` call with `token`.
    async fn extract_prompt(s: &Setup, token: &str) -> String {
        let email = json!({
            "mailbox": "personal", "message_id": "x", "subject": "Rent and berth",
            "body": "Please pay the rent and review the berth contract.",
            "from": {"email": "priya@harbor.example"}
        });
        let (status, body) = s
            .call("POST", "/v1/email/classify", token, Some(email))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let requests = s.server.received_requests().await.unwrap();
        let last = requests
            .iter()
            .rev()
            .find(|r| String::from_utf8_lossy(&r.body).contains("You read one email"))
            .expect("the extractor was asked");
        let chat: Value = serde_json::from_slice(&last.body).unwrap();
        chat["messages"][1]["content"].as_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn the_endpoint_shows_the_model_only_what_the_token_may_read() {
        let s = setup().await;
        // Nothing asked: the answer fits any context's schema.
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .and(body_string_contains("You read one email"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"message": {"content": r#"{"items": []}"#}})),
            )
            .with_priority(1)
            .mount(&s.server)
            .await;
        mac_is_back(&s.server).await;

        let add_only = s.token("classifier", &["inbox:add"]);
        let prompt = extract_prompt(&s, &add_only).await;
        assert!(!prompt.contains("Pay the rent"), "{prompt}");
        assert!(!prompt.contains("Review the berth contract"), "{prompt}");
        assert!(prompt.contains("People (id: name):\n-\n"), "{prompt}");

        let personal = s.token("personal", &["inbox:add", "tasks:read:personal"]);
        let prompt = extract_prompt(&s, &personal).await;
        assert!(prompt.contains("Pay the rent"), "{prompt}");
        assert!(!prompt.contains("Review the berth contract"), "{prompt}");

        let prompt = extract_prompt(&s, TOKEN).await;
        assert!(prompt.contains("Review the berth contract"), "{prompt}");
    }
}
