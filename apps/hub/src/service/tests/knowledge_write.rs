//! Knowledge writes end to end through the router, against an invented
//! Notion workspace ([`FakeNotion`]): a writable `personal` account with a
//! Wiki source (Wiki > Infra > Hosting, and a Decisions database on Wiki)
//! and a read-only `work` account with a Harbor source. Invented data only.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use atrium_core::config::Config;
use atrium_core::model::{ContainerRef, Identity, Person};
use atrium_notion::client::ClientOptions;
use atrium_notion::{NotionClient, NotionConnector, NotionOptions};
use atrium_store::Db;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use chrono::Utc;
use chrono_tz::Tz;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::api::{Api, routes};
use crate::knowledge::fake::{FakeNotion, Kind, uid};
use crate::knowledge::{DocumentQuery, Knowledge, ReadScope, document_id};
use crate::registry::{Registry, Target};
use crate::tokens::Scope;

const TOKEN: &str = "test-token-0123456789";

const WIKI: u64 = 0x100;
const INFRA: u64 = 0x101;
const HOSTING: u64 = 0x102;
const DECISIONS_DB: u64 = 0x200;
const DECISIONS_DS: u64 = 0x201;
const VPS: u64 = 0x210;
const TASKS_DS: u64 = 0x401;
const HARBOR: u64 = 0x600;
const HARBOR_NOTES: u64 = 0x601;

fn id(n: u64) -> String {
    uid(n)
}

fn doc(n: u64) -> String {
    document_id("personal", &uid(n))
}

fn workspace() -> Arc<FakeNotion> {
    let n = FakeNotion::new(&["personal", "work"]).read_only("work");
    n.page(
        "personal",
        &id(WIKI),
        "Wiki",
        "# Wiki\n\nThe home of our notes.",
    )
    .sub_page(
        "personal",
        &id(WIKI),
        &id(INFRA),
        "Infra",
        "Servers and the network.",
    )
    .sub_page(
        "personal",
        &id(INFRA),
        &id(HOSTING),
        "Hosting",
        "## Providers\n\nWe compare small providers.",
    )
    .database(
        "personal",
        Some(&id(WIKI)),
        &id(DECISIONS_DB),
        &id(DECISIONS_DS),
        "Decisions",
    )
    .row(
        "personal",
        &id(DECISIONS_DB),
        &id(VPS),
        "Rent a VPS",
        &[
            ("Status", "select", &["Accepted"]),
            ("Tags", "multi_select", &["hosting"]),
        ],
        "We rent a small machine.",
    )
    .schema(
        &id(DECISIONS_DS),
        "Decisions",
        &[
            ("Name", Kind::Title, &[]),
            (
                "Status",
                Kind::Select,
                &["Proposed", "Accepted", "Rejected"],
            ),
            ("Tags", Kind::MultiSelect, &["hosting", "cost"]),
            ("Owner", Kind::People, &[]),
            ("Score", Kind::Formula, &[]),
            ("Notes", Kind::Text, &[]),
            ("Stage", Kind::Status, &["Draft", "Final"]),
            ("Related", Kind::Relation, &[]),
            ("Reviewed", Kind::Checkbox, &[]),
        ],
    )
    .page("work", &id(HARBOR), "Harbor wiki", "Berth pricing notes.")
    .sub_page(
        "work",
        &id(HARBOR),
        &id(HARBOR_NOTES),
        "Pricing",
        "Prices go up in March.",
    );
    Arc::new(n)
}

struct Setup {
    db: Db,
    api: Arc<Api>,
    notion: Arc<FakeNotion>,
    kb: Arc<Knowledge>,
}

impl Setup {
    fn token(&self, name: &str, scopes: &[&str]) -> String {
        let scopes: Vec<Scope> = scopes.iter().map(|s| s.parse().unwrap()).collect();
        self.api.tokens.create(name, &scopes, None).unwrap().token
    }

    /// The usual agent token: read everything, write knowledge in personal.
    fn agent(&self) -> String {
        self.token(
            "hermes",
            &["tasks:read", "search", "knowledge:write:personal"],
        )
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
        let res = routes(self.api.clone()).oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn create(&self, token: &str, body: Value) -> (StatusCode, Value) {
        self.call("POST", "/v1/knowledge/documents", token, Some(body))
            .await
    }

    fn last_audit(&self) -> atrium_store::audit::AuditEntry {
        self.db.recent_audit(1).unwrap().remove(0)
    }

    fn queued(&self) -> i64 {
        self.db
            .conn()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM outbox WHERE connector LIKE 'knowledge-write:%'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    async fn titles(&self, q: &str) -> Vec<String> {
        self.kb
            .search_documents(q, 10, &ReadScope::default(), &DocumentQuery::default())
            .await
            .unwrap()
            .into_iter()
            .map(|h| h.title)
            .collect()
    }

    async fn stored(&self, d: &str) -> Option<atrium_kb::StoredDocument> {
        self.kb
            .find_document(d, &["personal".into(), "work".into()])
            .await
            .ok()
    }
}

fn person() -> Person {
    Person {
        id: "anton".into(),
        name: "Anton".into(),
        aliases: vec![],
        emails: vec![],
        identities: vec![Identity {
            connector: "notion".into(),
            account: "personal".into(),
            external_id: "b0000000-0000-4000-8000-000000000001".into(),
        }],
    }
}

async fn setup() -> Setup {
    let config = Config::from_yaml(&format!(
        "hub: {{ bind: '127.0.0.1:7410', data_dir: /nonexistent }}\n\
         notion: [{{ id: personal, token_env: PATH, writable: true }},\n\
                  {{ id: work, token_env: PATH, writable: false }}]\n\
         kb:\n  sources:\n\
         \x20   - {{ account: personal, link: '{}', name: Wiki, purpose: 'Team notes; decisions go in Decisions' }}\n\
         \x20   - {{ account: work, link: '{}', name: Harbor }}\n",
        id(WIKI),
        id(HARBOR)
    ))
    .unwrap();
    let client = || {
        NotionClient::with_options(
            "t",
            ClientOptions {
                base_url: "http://127.0.0.1:9".into(),
                min_interval: Duration::ZERO,
                ..ClientOptions::default()
            },
        )
    };
    let mut connector = NotionConnector::new(NotionOptions::default());
    connector.add_account("personal", client(), vec![]);
    connector.add_account_with("work", client(), vec![], false);
    let db = Db::open_in_memory().unwrap();
    crate::migrate(&db).unwrap();
    let hub = Arc::new(
        crate::notion::Hub::with_connector(config.clone(), connector, db.clone()).unwrap(),
    );
    let tasks_db = ContainerRef {
        connector: "notion".into(),
        account: "personal".into(),
        container_id: id(TASKS_DS),
    };
    let reg = Registry {
        people: vec![person()],
        targets: vec![Target {
            container: tasks_db,
            name: "Tasks".into(),
            project: None,
            people: vec![],
            project_id: None,
            key_prefix: None,
            project_field: false,
            size_field: false,
            subtask_field: false,
            dependency_field: false,
            status_field: false,
        }],
        discovered: vec!["personal".into(), "work".into()],
        refreshed_at: Some(Utc::now()),
        ..Registry::default()
    };
    hub.connector().set_directory(reg.directory());
    let notion = workspace();
    let kb = Arc::new(Knowledge::open(db.clone(), &config).unwrap());
    kb.crawl(&reg, notion.as_ref()).await.unwrap();
    let registry = Arc::new(RwLock::new(reg));
    kb.attach(notion.clone(), registry.clone());
    kb.attach_writer(notion.clone());
    let events = crate::events::Bus::default();
    let calendars = Arc::new(crate::calendar::Calendars::for_tests(
        hub.clone(),
        vec![],
        crate::meetings::Cache::new(db.clone()),
        atrium_store::outbox::Outbox::new(db.clone()),
        registry.clone(),
        Tz::UTC,
    ));
    let api = Arc::new(Api {
        calendars,
        hub,
        inbox: crate::inbox::Store::new(db.clone()),
        local_jobs: crate::local_jobs::Queue::new(db.clone()),
        messages: crate::messages::Store::new(db.clone()),
        classifier: None,
        archive: crate::projects::Archive::new(db.clone()),
        handoffs: crate::handoffs::Handoffs::new(db.clone()),
        registry,
        ai: None,
        knowledge: Some(kb.clone()),
        token: Some(TOKEN.into()),
        tokens: crate::tokens::Store::new(db.clone()),
        me: Some("anton".into()),
        timezone: Tz::UTC,
        guess_timeout: Duration::from_secs(5),
        send_timeout: Duration::from_secs(10),
        tasks: crate::tasks::Cache::new(db.clone()),
        events,
        mcp_allowed_origins: vec![],
    });
    Setup {
        db,
        api,
        notion,
        kb,
    }
}

fn wiki_source() -> String {
    format!("config:personal:{}", id(WIKI))
}

#[tokio::test]
async fn pages_and_rows_are_created_through_the_outbox_and_found_at_once() {
    let s = setup().await;
    let t = s.agent();
    // A child page of a document, with a body.
    let (status, res) = s
        .create(
            &t,
            json!({
                "under": doc(INFRA),
                "title": "Backups",
                "body": "## Schedule\n\nNightly snapshots of the quokka volume.",
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["status"], "sent", "{res}");
    let d = &res["document"];
    assert_eq!(d["indexed"], true, "{res}");
    assert_eq!(d["path"], json!(["Wiki", "Infra", "Backups"]));
    assert_eq!(
        s.titles("quokka snapshots").await,
        ["Backups"],
        "searchable at once"
    );
    let audit = s.last_audit();
    assert_eq!(audit.action, "knowledge.create");
    assert_eq!(audit.connector, "knowledge-write:personal");
    let detail = audit.detail.unwrap();
    assert_eq!(detail["actor"], "hermes");
    assert_eq!(detail["title"], "Backups");
    assert_eq!(detail["document"], doc(INFRA));

    // A page at the top of a source, by the source's id.
    let (_, res) = s
        .create(&t, json!({ "under": wiki_source(), "title": "Glossary" }))
        .await;
    assert_eq!(res["status"], "sent", "{res}");
    assert_eq!(res["document"]["path"], json!(["Wiki", "Glossary"]));

    // A row of the Decisions database, with properties by name (any case).
    let (status, res) = s
        .create(
            &t,
            json!({
                "under": format!("https://www.notion.so/Decisions-{}", id(DECISIONS_DB).replace('-', "")),
                "title": "Move to a bigger box",
                "properties": {
                    "status": "proposed", "Tags": ["hosting", "cost"], "Owner": ["anton"],
                    "Notes": "From the review", "Stage": "Draft", "Related": [id(VPS)], "Reviewed": true
                },
                "body": "The wombat service needs more memory.",
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["status"], "sent", "{res}");
    let row = s
        .stored(res["document"]["id"].as_str().unwrap())
        .await
        .unwrap();
    assert_eq!(row.meta.kind.as_deref(), Some("row"));
    assert_eq!(row.meta.properties["Status"], ["Proposed"]);
    assert_eq!(row.meta.properties["Tags"], ["hosting", "cost"]);
    assert_eq!(row.meta.properties["Stage"], ["Draft"]);
    assert_eq!(row.meta.properties["Reviewed"], ["Yes"]);
    assert_eq!(row.meta.database_name.as_deref(), Some("Decisions"));
    assert_eq!(s.titles("wombat memory").await, ["Move to a bigger box"]);
}

#[tokio::test]
async fn a_retried_create_never_makes_a_second_page() {
    let s = setup().await;
    let t = s.agent();
    let req = json!({ "under": doc(INFRA), "title": "Runbook", "idempotency_key": "rb-1" });
    let (_, first) = s.create(&t, req.clone()).await;
    let (_, again) = s.create(&t, req).await;
    assert_eq!(first["status"], "sent", "{first}");
    assert_eq!(first["outbox_id"], again["outbox_id"]);
    assert_eq!(again["status"], "sent");
    assert_eq!(first["document"]["id"], again["document"]["id"]);
    let creates = s
        .notion
        .kb_log()
        .iter()
        .filter(|l| l.starts_with("create"))
        .count();
    assert_eq!(creates, 1);
    // The same key for another kind of write is refused.
    let (status, _) = s
        .call(
            "POST",
            &format!("/v1/knowledge/documents/{}/append", doc(HOSTING)),
            &t,
            Some(json!({ "markdown": "More.", "idempotency_key": "rb-1" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn an_unclear_create_is_looked_for_instead_of_repeated() {
    let s = setup().await;
    let t = s.agent();
    *s.notion.kb.lose_next_answer.lock().unwrap() = true;
    let (_, res) = s
        .create(&t, json!({ "under": doc(INFRA), "title": "Lost answer" }))
        .await;
    assert_eq!(res["status"], "queued", "{res}");
    assert!(res["error"].as_str().unwrap().contains("504"), "{res}");
    // The outbox tries again (made due now): the page is found, not made again.
    s.db.conn()
        .unwrap()
        .execute("UPDATE outbox SET next_attempt_at = 0", [])
        .unwrap();
    let reports = s.kb.send_writes("personal").await;
    assert_eq!(reports.len(), 1);
    assert_eq!(
        reports[0].status,
        atrium_core::api::WriteStatus::Sent,
        "{reports:?}"
    );
    let creates = s
        .notion
        .kb_log()
        .iter()
        .filter(|l| l.starts_with("create"))
        .count();
    assert_eq!(creates, 1, "never created twice");
    assert_eq!(s.titles("Lost answer").await, ["Lost answer"]);
}

#[tokio::test]
async fn a_write_notion_refuses_for_now_answers_queued() {
    let s = setup().await;
    let t = s.agent();
    s.notion
        .kb
        .fail
        .lock()
        .unwrap()
        .push_back((409, "conflict_error"));
    let (status, res) = s
        .call(
            "POST",
            &format!("/v1/knowledge/documents/{}/append", doc(HOSTING)),
            &t,
            Some(json!({ "markdown": "A later note." })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["status"], "queued", "{res}");
    assert_eq!(s.queued(), 1);
    // Retried later, it lands.
    s.db.conn()
        .unwrap()
        .execute("UPDATE outbox SET next_attempt_at = 0", [])
        .unwrap();
    let reports = s.kb.send_writes("personal").await;
    assert_eq!(reports[0].status, atrium_core::api::WriteStatus::Sent);
    assert!(
        s.notion
            .body_of("personal", &id(HOSTING))
            .ends_with("A later note.")
    );
}

#[tokio::test]
async fn row_properties_are_checked_against_the_schema_before_anything_is_queued() {
    let s = setup().await;
    let t = s.agent();
    let row = |props: Value| json!({ "under": id(DECISIONS_DB), "title": "A decision", "properties": props });
    for (props, says) in [
        (json!({ "Colour": "red" }), "no property \"Colour\""),
        (
            json!({ "Status": "Maybe" }),
            "not an option; options: Proposed, Accepted, Rejected",
        ),
        (
            json!({ "Tags": ["hosting", "speed"] }),
            "\"speed\" is not an option",
        ),
        (json!({ "Score": 3 }), "cannot be written"),
        (json!({ "Name": "Other" }), "is the title"),
        (json!({ "Owner": ["nobody"] }), "no Notion identity"),
    ] {
        let (status, res) = s.create(&t, row(props.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{props}: {res}");
        assert!(
            res["error"].as_str().unwrap().contains(says),
            "{props}: {res}"
        );
    }
    let (status, res) = s
        .create(
            &t,
            json!({ "under": doc(INFRA), "title": "Page", "properties": { "Status": "Accepted" } }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{res}");
    assert!(
        res["error"]
            .as_str()
            .unwrap()
            .contains("rows of a database")
    );
    assert_eq!(s.queued(), 0);
    assert!(s.notion.kb_log().is_empty(), "nothing reached Notion");
}

#[tokio::test]
async fn writes_stay_inside_the_knowledge_base_and_the_token_s_accounts() {
    let s = setup().await;
    let t = s.agent();
    // Not in the knowledge base.
    let (status, res) = s
        .create(&t, json!({ "under": uid(0x999), "title": "Stray" }))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{res}");
    // A task database has its own operations.
    let (status, res) = s
        .create(&t, json!({ "under": id(TASKS_DS), "title": "A task" }))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{res}");
    assert!(
        res["error"].as_str().unwrap().contains("task database"),
        "{res}"
    );
    // A read-only account, even with every scope.
    let harbor = format!("config:work:{}", id(HARBOR));
    let (status, res) = s
        .create(TOKEN, json!({ "under": harbor, "title": "Note" }))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{res}");
    assert!(
        res["error"].as_str().unwrap().contains("read-only"),
        "{res}"
    );
    let work_doc = document_id("work", &id(HARBOR_NOTES));
    let (status, _) = s
        .call(
            "DELETE",
            &format!("/v1/knowledge/documents/{work_doc}?expect_title=pricing"),
            TOKEN,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    // Task scopes never allow knowledge writes; neither does another account's.
    let old = s.token("old", &["tasks:read", "tasks:write", "search"]);
    let (status, res) = s
        .create(&old, json!({ "under": doc(INFRA), "title": "Note" }))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{res}");
    assert!(res["error"].as_str().unwrap().contains("knowledge:write"));
    let other = s.token("other", &["tasks:read", "knowledge:write:work"]);
    let (status, _) = s
        .create(&other, json!({ "under": doc(INFRA), "title": "Note" }))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(s.queued(), 0);
    assert!(s.notion.kb_log().is_empty());
}

#[tokio::test]
async fn bodies_are_read_for_editing_and_replaced_only_at_the_version_read() {
    let s = setup().await;
    let t = s.agent();
    let hosting = format!("/v1/knowledge/documents/{}", doc(HOSTING));
    let (status, body) = s.call("GET", &format!("{hosting}/body"), &t, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["editable"], true);
    assert!(
        body["markdown"]
            .as_str()
            .unwrap()
            .contains("small providers")
    );
    let version = body["version"].as_str().unwrap().to_owned();
    // Infra has a sub-page: readable, not replaceable.
    let (_, infra) = s
        .call(
            "GET",
            &format!("/v1/knowledge/documents/{}/body", doc(INFRA)),
            &t,
            None,
        )
        .await;
    assert_eq!(infra["editable"], false);
    assert!(infra["reason"].as_str().unwrap().contains("sub-pages"));
    // A read-only account's body is never editable.
    let work_doc = document_id("work", &id(HARBOR_NOTES));
    let (_, work) = s
        .call(
            "GET",
            &format!("/v1/knowledge/documents/{work_doc}/body"),
            &t,
            None,
        )
        .await;
    assert_eq!(work["editable"], false, "{work}");

    // Without the version, or the title, nothing happens.
    let new = "## Providers\n\nWe picked one.";
    let (status, _) = s
        .call(
            "PATCH",
            &hosting,
            &t,
            Some(json!({ "expect_title": "hosting", "body": new })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = s
        .call(
            "PATCH",
            &hosting,
            &t,
            Some(json!({ "body": new, "body_version": version })),
        )
        .await;
    assert!(status.is_client_error(), "expect_title is required");
    let (status, res) = s
        .call(
            "PATCH",
            &hosting,
            &t,
            Some(json!({ "expect_title": "rent", "body": new, "body_version": version })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{res}");
    // Someone edits it in Notion: the old version is refused.
    s.notion.edit(
        "personal",
        &id(HOSTING),
        None,
        "## Providers\n\nSomeone else wrote this.",
        "2026-11-02T10:00:00Z",
    );
    let (status, res) = s
        .call(
            "PATCH",
            &hosting,
            &t,
            Some(json!({ "expect_title": "hosting", "body": new, "body_version": version })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{res}");
    assert!(
        res["error"]
            .as_str()
            .unwrap()
            .contains("changed since it was read")
    );
    assert!(s.notion.kb_log().is_empty());
    // Read again, then replace.
    let (_, body) = s.call("GET", &format!("{hosting}/body"), &t, None).await;
    let (status, res) = s
        .call(
            "PATCH",
            &hosting,
            &t,
            Some(
                json!({ "expect_title": "HOSTING", "body": new, "body_version": body["version"] }),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["status"], "sent", "{res}");
    assert_eq!(s.notion.body_of("personal", &id(HOSTING)), new);
    assert_eq!(s.titles("picked").await, ["Hosting"], "re-indexed");
    let audit = s.last_audit();
    assert_eq!(audit.action, "knowledge.update");
    assert_eq!(audit.detail.unwrap()["changed"], json!(["body"]));
    // Replacing Infra's body is refused before anything is queued.
    let (_, ib) = s
        .call(
            "GET",
            &format!("/v1/knowledge/documents/{}/body", doc(INFRA)),
            &t,
            None,
        )
        .await;
    let (status, res) = s
        .call(
            "PATCH",
            &format!("/v1/knowledge/documents/{}", doc(INFRA)),
            &t,
            Some(json!({ "expect_title": "infra", "body": "Gone", "body_version": ib["version"] })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{res}");
    assert!(
        res["error"]
            .as_str()
            .unwrap()
            .contains("cannot be replaced")
    );
}

#[tokio::test]
async fn appends_titles_and_properties_change_through_the_outbox() {
    let s = setup().await;
    let t = s.agent();
    let (_, res) = s
        .call(
            "POST",
            &format!("/v1/knowledge/documents/{}/append", doc(INFRA)),
            &t,
            Some(json!({ "markdown": "- The router lives in the hallway." })),
        )
        .await;
    assert_eq!(res["status"], "sent", "{res}");
    let body = s.notion.body_of("personal", &id(INFRA));
    assert!(body.starts_with("Servers and the network."), "{body}");
    assert!(body.ends_with("- The router lives in the hallway."));
    assert_eq!(s.last_audit().action, "knowledge.append");

    let vps = format!("/v1/knowledge/documents/{}", doc(VPS));
    let (status, res) = s
        .call(
            "PATCH",
            &vps,
            &t,
            Some(json!({ "expect_title": "vps", "title": "Rent a bigger VPS", "properties": { "Status": "Rejected", "Tags": null } })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["status"], "sent", "{res}");
    let d = s.stored(&doc(VPS)).await.unwrap();
    assert_eq!(d.title, "Rent a bigger VPS");
    assert_eq!(d.meta.properties["Status"], ["Rejected"]);
    assert!(
        !d.meta.properties.contains_key("Tags"),
        "{:?}",
        d.meta.properties
    );
    let detail = s.last_audit().detail.unwrap();
    assert_eq!(detail["actor"], "hermes");
    assert_eq!(detail["changed"], json!(["title", "Status", "Tags"]));
    // Properties are for rows only.
    let (status, _) = s
        .call(
            "PATCH",
            &format!("/v1/knowledge/documents/{}", doc(INFRA)),
            &t,
            Some(json!({ "expect_title": "infra", "properties": { "Status": "Accepted" } })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn pages_move_within_the_knowledge_base() {
    let s = setup().await;
    let t = s.agent();
    let mv = |d: u64| format!("/v1/knowledge/documents/{}/move", doc(d));
    // Under itself, or a row, or a source's root: refused.
    let (status, res) = s
        .call(
            "POST",
            &mv(INFRA),
            &t,
            Some(json!({ "under": doc(HOSTING), "expect_title": "infra" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{res}");
    let (status, _) = s
        .call(
            "POST",
            &mv(VPS),
            &t,
            Some(json!({ "under": doc(INFRA), "expect_title": "vps" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = s
        .call(
            "POST",
            &mv(WIKI),
            &t,
            Some(json!({ "under": doc(INFRA), "expect_title": "wiki" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = s
        .call(
            "POST",
            &mv(HOSTING),
            &t,
            Some(json!({ "under": doc(WIKI), "expect_title": "infra" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "wrong expect_title");
    assert!(s.notion.kb_log().is_empty());

    let (status, res) = s
        .call(
            "POST",
            &mv(HOSTING),
            &t,
            Some(json!({ "under": wiki_source(), "expect_title": "hosting" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["status"], "sent", "{res}");
    assert_eq!(res["document"]["path"], json!(["Wiki", "Hosting"]));
    let d = s.stored(&doc(HOSTING)).await.unwrap();
    assert_eq!(d.meta.parent_id, Some(doc(WIKI)));
    assert_eq!(s.last_audit().action, "knowledge.move");
}

#[tokio::test]
async fn deletes_trash_one_document_and_never_a_root_or_sub_pages_unasked() {
    let s = setup().await;
    let t = s.agent();
    let del = |d: u64, q: &str| format!("/v1/knowledge/documents/{}?{q}", doc(d));
    let (status, res) = s
        .call("DELETE", &del(INFRA, "expect_title=infra"), &t, None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{res}");
    assert!(
        res["error"].as_str().unwrap().contains("\"Hosting\""),
        "{res}"
    );
    let (status, _) = s
        .call(
            "DELETE",
            &del(WIKI, "expect_title=wiki&with_children=true"),
            &t,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "a source's root");
    let (status, _) = s
        .call("DELETE", &del(HOSTING, "expect_title=infra"), &t, None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "wrong expect_title");
    let (status, _) = s.call("DELETE", &del(HOSTING, ""), &t, None).await;
    assert!(status.is_client_error(), "expect_title is required");
    assert!(s.notion.kb_log().is_empty());

    let (status, res) = s
        .call("DELETE", &del(HOSTING, "expect_title=hosting"), &t, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["status"], "sent", "{res}");
    assert!(s.notion.page_node("personal", &id(HOSTING)).trashed);
    assert!(
        s.stored(&doc(HOSTING)).await.is_none(),
        "dropped from the index"
    );
    let audit = s.last_audit();
    assert_eq!(audit.action, "knowledge.delete");
    assert_eq!(audit.target.as_deref(), Some(id(HOSTING).as_str()));
    assert_eq!(audit.detail.unwrap()["actor"], "hermes");

    // With its sub-pages, when asked for.
    s.notion
        .sub_page("personal", &id(INFRA), &uid(0x150), "Racks", "Two racks.");
    s.kb.reindex_page("personal", &uid(0x150)).await.unwrap();
    let (status, _) = s
        .call("DELETE", &del(INFRA, "expect_title=infra"), &t, None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, res) = s
        .call(
            "DELETE",
            &del(INFRA, "expect_title=infra&with_children=true"),
            &t,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["status"], "sent", "{res}");
    assert!(s.notion.page_node("personal", &uid(0x150)).trashed);
}

#[tokio::test]
async fn a_sub_page_added_in_notion_meanwhile_stops_a_delete() {
    let s = setup().await;
    let t = s.agent();
    // The index knows no children; Notion has one now.
    s.notion
        .sub_page("personal", &id(HOSTING), &uid(0x160), "New", "Fresh.");
    let (_, res) = s
        .call(
            "DELETE",
            &format!(
                "/v1/knowledge/documents/{}?expect_title=hosting",
                doc(HOSTING)
            ),
            &t,
            None,
        )
        .await;
    assert_eq!(res["status"], "failed", "{res}");
    assert!(
        res["error"].as_str().unwrap().contains("sub-pages"),
        "{res}"
    );
    assert!(!s.notion.page_node("personal", &id(HOSTING)).trashed);
}

impl Setup {
    async fn mcp(&self, token: &str, method: &str, params: Value) -> Value {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let req = Request::post("/mcp")
            .header(header::HOST, "hermes-live:7410")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-06-18")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = routes(self.api.clone()).oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        v["result"].clone()
    }
}

#[tokio::test]
async fn mcp_tools_carry_their_tiers_and_write_as_the_token() {
    let s = setup().await;
    let listed = s.mcp(TOKEN, "tools/list", json!({})).await;
    let tools = listed["tools"].as_array().unwrap();
    let tool = |n: &str| tools.iter().find(|t| t["name"] == n).unwrap().clone();
    let delete = tool("delete_knowledge_page");
    assert_eq!(delete["annotations"]["destructiveHint"], true);
    assert!(
        delete["description"]
            .as_str()
            .unwrap()
            .contains("always ask")
    );
    assert_eq!(delete["_meta"]["atrium/operation"], "knowledge.delete");
    let update = tool("update_knowledge_page");
    assert_eq!(update["annotations"]["destructiveHint"], true);
    assert!(
        update["description"]
            .as_str()
            .unwrap()
            .contains("ask first")
    );
    assert!(
        tool("move_knowledge_page")["description"]
            .as_str()
            .unwrap()
            .contains("ask first")
    );
    let create = tool("create_knowledge_page");
    assert_eq!(create["annotations"]["destructiveHint"], false);
    assert_eq!(create["annotations"]["readOnlyHint"], false);
    assert_eq!(
        tool("get_knowledge_body")["annotations"]["readOnlyHint"],
        true
    );

    let t = s.agent();
    let called = s
        .mcp(
            &t,
            "tools/call",
            json!({ "name": "create_knowledge_page", "arguments": { "under": doc(INFRA), "title": "Printers" } }),
        )
        .await;
    assert_eq!(called["isError"], false, "{called}");
    let text: Value = serde_json::from_str(called["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text["status"], "sent", "{text}");
    assert_eq!(s.last_audit().detail.unwrap()["actor"], "hermes");
    let refused = s
        .mcp(
            &t,
            "tools/call",
            json!({ "name": "delete_knowledge_page", "arguments": { "document": doc(INFRA), "expect_title": "infra" } }),
        )
        .await;
    assert_eq!(refused["isError"], true, "{refused}");
}
