//! The knowledge operations (ADR 0040) end to end through the router and
//! MCP: filters, paging, sections, sources, refresh, account scoping and
//! archived projects. Invented content: a `personal` wiki with a
//! Decisions database, and a `work` handbook.

use atrium_core::config::KbSource;
use axum::http::StatusCode;
use serde_json::{Value, json};

use super::{HARBOR_PAGE, TOKEN, setup};
use crate::knowledge::fake::{FakeNotion, uid};

const WIKI: u64 = 0x1000;
const INFRA: u64 = 0x1001;
const HOSTING: u64 = 0x1002;
const DECISIONS_DB: u64 = 0x1010;
const DECISIONS_DS: u64 = 0x1011;
const VPS: u64 = 0x1020;
const COLO: u64 = 0x1021;
const HANDBOOK: u64 = 0x2000;

fn doc(account: &str, n: u64) -> String {
    format!("notion:{account}:{}", uid(n))
}

/// Percent-encodes one path segment, as clients do.
fn segment(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~:@".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn url(n: u64) -> String {
    format!("https://www.notion.so/{}", uid(n).replace('-', ""))
}

/// Adds the knowledge sources' pages to the test workspace.
pub(super) fn workspace(n: &FakeNotion) {
    n.page("personal", &uid(WIKI), "Wiki", "# Wiki\n\nThe home of our notes.")
        .sub_page(
            "personal",
            &uid(WIKI),
            &uid(INFRA),
            "Infra",
            "Servers and the network.",
        )
        .sub_page(
            "personal",
            &uid(INFRA),
            &uid(HOSTING),
            "Hosting",
            "## Providers\n\nWe compare small hosting providers.\n\n## Costs\n\nAbout twelve euros a month.",
        )
        .database(
            "personal",
            Some(&uid(WIKI)),
            &uid(DECISIONS_DB),
            &uid(DECISIONS_DS),
            "Decisions",
        )
        .row(
            "personal",
            &uid(DECISIONS_DB),
            &uid(VPS),
            "Rent a VPS",
            &[
                ("Status", "status", &["Accepted"]),
                ("Tags", "multi_select", &["hosting", "cost"]),
            ],
            "We rent a small machine for hosting.",
        )
        .row(
            "personal",
            &uid(DECISIONS_DB),
            &uid(COLO),
            "Colocation",
            &[
                ("Status", "status", &["Rejected"]),
                ("Tags", "multi_select", &["hosting"]),
            ],
            "Put our own box in a rack for hosting.",
        )
        .page(
            "work",
            &uid(HANDBOOK),
            "Handbook",
            "# Handbook\n\nBerth hosting rules for the marina.",
        );
}

pub(super) fn sources() -> Vec<KbSource> {
    vec![
        KbSource {
            account: Some("personal".into()),
            link: Some(url(WIKI)),
            purpose: Some("Decisions and runbooks; new decisions go in Decisions".into()),
            ..KbSource::default()
        },
        KbSource {
            account: Some("work".into()),
            link: Some(uid(HANDBOOK)),
            name: Some("Marina handbook".into()),
            purpose: Some("How the marina runs".into()),
            ..KbSource::default()
        },
    ]
}

fn titles(v: &Value, key: &str) -> Vec<String> {
    v[key]
        .as_array()
        .unwrap_or_else(|| panic!("no {key} in {v}"))
        .iter()
        .map(|h| h["title"].as_str().unwrap().to_owned())
        .collect()
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

#[tokio::test]
async fn search_takes_filters_and_keeps_its_old_answer() {
    let s = setup().await;
    let personal = s.token("personal", &["tasks:read:personal", "search"]);

    // The old call answers the old fields, plus the document's.
    let (status, body) = s.call("GET", "/v1/search?q=launch", TOKEN, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let home = body["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["title"] == "Home")
        .unwrap();
    for field in ["url", "project", "account", "heading", "snippet", "text"] {
        assert!(home.get(field).is_some(), "{field} in {home}");
    }
    assert_eq!(home["project"], "home");
    assert_eq!(home["document_id"], doc("personal", 0xa));
    assert_eq!(home["source_id"], "project:home");

    let (_, body) = s.call("GET", "/v1/search?q=hosting", TOKEN, None).await;
    assert_eq!(
        sorted(titles(&body, "hits")),
        ["Colocation", "Handbook", "Hosting", "Rent a VPS"]
    );
    // A token for one account finds nothing of the other.
    let (_, body) = s.call("GET", "/v1/search?q=hosting", &personal, None).await;
    assert_eq!(
        sorted(titles(&body, "hits")),
        ["Colocation", "Hosting", "Rent a VPS"]
    );

    let uri = "/v1/search?q=hosting&where=Status%3Daccepted&source=wiki";
    let (status, body) = s.call("GET", uri, &personal, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(titles(&body, "hits"), ["Rent a VPS"]);
    let hit = &body["hits"][0];
    assert_eq!(hit["path"], json!(["Wiki", "Decisions", "Rent a VPS"]));
    assert_eq!(hit["source_name"], "Wiki");
    assert_eq!(hit["kind"], "row");
    assert_eq!(hit["properties"]["Tags"], json!(["hosting", "cost"]));
    // Two property filters must both hold.
    let uri = "/v1/search?q=hosting&where=Tags%3Dhosting&where=Tags%3Dcost";
    let (_, body) = s.call("GET", uri, TOKEN, None).await;
    assert_eq!(titles(&body, "hits"), ["Rent a VPS"]);
    for (uri, want) in [
        (
            "/v1/search?q=hosting&kind=row",
            vec!["Colocation", "Rent a VPS"],
        ),
        (
            "/v1/search?q=hosting&under=Wiki%20%3E%20Infra",
            vec!["Hosting"],
        ),
        (
            "/v1/search?q=hosting&source=Marina%20handbook",
            vec!["Handbook"],
        ),
    ] {
        let (_, body) = s.call("GET", uri, TOKEN, None).await;
        assert_eq!(sorted(titles(&body, "hits")), want, "{uri}");
    }
    let under = format!("/v1/search?q=hosting&under={}", url(INFRA));
    let (_, body) = s.call("GET", &under, TOKEN, None).await;
    assert_eq!(titles(&body, "hits"), ["Hosting"], "under a document");

    for uri in [
        "/v1/search?q=hosting&where=Status",
        "/v1/search?q=hosting&source=nope",
        "/v1/search?q=hosting&kind=table",
        "/v1/search?q=hosting&limit=many",
        "/v1/search?project=home",
        // The other account's source is unknown to this token.
        "/v1/search?q=hosting&source=Marina%20handbook",
    ] {
        let (status, body) = s.call("GET", uri, &personal, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
    }
    let (status, _) = s
        .call(
            "GET",
            &format!("/v1/search?q=x&under={}", url(HANDBOOK)),
            &personal,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn documents_are_listed_in_path_order_and_paged() {
    let s = setup().await;
    let (status, body) = s
        .call("GET", "/v1/knowledge/documents?source=Wiki", TOKEN, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let paths: Vec<String> = body["documents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            d["path"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p.as_str().unwrap())
                .collect::<Vec<_>>()
                .join(" > ")
        })
        .collect();
    assert_eq!(
        paths,
        [
            "Wiki",
            "Wiki > Decisions > Colocation",
            "Wiki > Decisions > Rent a VPS",
            "Wiki > Infra",
            "Wiki > Infra > Hosting",
        ]
    );
    assert_eq!(
        (&body["total"], &body["next_offset"], &body["truncated"]),
        (&json!(5), &Value::Null, &json!(false))
    );

    // Paging: the same order, `next_offset` until the last page.
    let (_, page) = s
        .call(
            "GET",
            "/v1/knowledge/documents?source=Wiki&limit=2",
            TOKEN,
            None,
        )
        .await;
    assert_eq!(titles(&page, "documents"), ["Wiki", "Colocation"]);
    assert_eq!(
        (&page["next_offset"], &page["truncated"]),
        (&json!(2), &json!(true))
    );
    let (_, page) = s
        .call(
            "GET",
            "/v1/knowledge/documents?source=Wiki&limit=2&offset=4",
            TOKEN,
            None,
        )
        .await;
    assert_eq!(titles(&page, "documents"), ["Hosting"]);
    assert_eq!(page["next_offset"], Value::Null);

    // Under a document, its children, a database's rows by property.
    let under = format!("/v1/knowledge/documents?under={}", doc("personal", INFRA));
    let (_, body) = s.call("GET", &under, TOKEN, None).await;
    assert_eq!(titles(&body, "documents"), ["Infra", "Hosting"]);
    let children = format!("/v1/knowledge/documents?parent={}", url(WIKI));
    let (_, body) = s.call("GET", &children, TOKEN, None).await;
    assert_eq!(
        titles(&body, "documents"),
        ["Colocation", "Rent a VPS", "Infra"]
    );
    let rows = format!(
        "/v1/knowledge/documents?database={}&where=Status%3DRejected",
        uid(DECISIONS_DB)
    );
    let (_, body) = s.call("GET", &rows, TOKEN, None).await;
    assert_eq!(titles(&body, "documents"), ["Colocation"]);
    assert_eq!(body["documents"][0]["database"]["name"], "Decisions");
    let (_, body) = s
        .call(
            "GET",
            "/v1/knowledge/documents?top_level=true&kind=page",
            TOKEN,
            None,
        )
        .await;
    assert!(
        titles(&body, "documents").contains(&"Handbook".to_owned()),
        "{body}"
    );
    assert!(!titles(&body, "documents").contains(&"Infra".to_owned()));

    // Each token sees its own accounts only.
    let work = s.token("work", &["tasks:read:work", "search"]);
    let (_, body) = s.call("GET", "/v1/knowledge/documents", &work, None).await;
    assert_eq!(titles(&body, "documents"), ["Harbor", "Handbook"]);
    let (status, _) = s
        .call(
            "GET",
            "/v1/knowledge/documents?parent=notion:personal:nope",
            &work,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn get_reads_a_document_whole_or_one_section() {
    let s = setup().await;
    let id = doc("personal", HOSTING);
    for r in [id.clone(), url(HOSTING), uid(HOSTING)] {
        let path = format!("/v1/knowledge/documents/{}", segment(&r));
        let (status, body) = s.call("GET", &path, TOKEN, None).await;
        assert_eq!(status, StatusCode::OK, "{r}: {body}");
        assert_eq!(body["id"], id, "{r}");
    }
    let (_, d) = s
        .call("GET", &format!("/v1/knowledge/documents/{id}"), TOKEN, None)
        .await;
    assert_eq!(d["path"], json!(["Wiki", "Infra", "Hosting"]));
    assert_eq!(d["headings"], json!(["Providers", "Costs"]));
    assert_eq!(d["parent"]["title"], "Infra");
    assert_eq!(d["parent"]["id"], doc("personal", INFRA));
    assert_eq!(d["source_name"], "Wiki");
    assert_eq!(d["section"], Value::Null);
    assert!(d["markdown"].as_str().unwrap().contains("twelve euros"));
    assert_eq!(d["url"], url(HOSTING));

    let (_, wiki) = s
        .call(
            "GET",
            &format!("/v1/knowledge/documents/{}", uid(WIKI)),
            TOKEN,
            None,
        )
        .await;
    assert_eq!(
        titles(&wiki, "children"),
        ["Colocation", "Rent a VPS", "Infra"]
    );
    let (_, vps) = s
        .call(
            "GET",
            &format!("/v1/knowledge/documents/{}", uid(VPS)),
            TOKEN,
            None,
        )
        .await;
    assert_eq!(vps["properties"]["Status"], json!(["Accepted"]));
    assert_eq!(vps["kind"], "row");

    let (status, body) = s
        .call(
            "GET",
            &format!("/v1/knowledge/documents/{id}?section=costs"),
            TOKEN,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["section"], "costs");
    let md = body["markdown"].as_str().unwrap();
    assert!(
        md.contains("twelve euros") && !md.contains("providers"),
        "{md}"
    );
    let (status, body) = s
        .call(
            "GET",
            &format!("/v1/knowledge/documents/{id}?section=Risks"),
            TOKEN,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"].as_str().unwrap().contains("Providers, Costs"),
        "{body}"
    );

    // Unknown, or another account's: 404 either way.
    let personal = s.token("personal", &["tasks:read:personal", "search"]);
    for r in [
        "notion:personal:a0000000-0000-4000-8000-00000000dead".to_owned(),
        doc("work", HANDBOOK),
        uid(HANDBOOK),
    ] {
        let path = format!("/v1/knowledge/documents/{}", segment(&r));
        let (status, body) = s.call("GET", &path, &personal, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{r}: {body}");
    }
    // The search scope is needed.
    let tasks = s.token("tasks", &["tasks:read"]);
    let (status, _) = s
        .call(
            "GET",
            &format!("/v1/knowledge/documents/{id}"),
            &tasks,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn sources_list_purpose_and_state_and_refresh_reads_notion_again() {
    let s = setup().await;
    let (status, body) = s.call("GET", "/v1/knowledge/sources", TOKEN, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let names: Vec<&str> = body["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["HARBOR", "HOME", "Marina handbook", "Wiki"]);
    let wiki = &body["sources"][3];
    assert_eq!(wiki["origin"], "config");
    assert_eq!(wiki["state"], "ok");
    assert_eq!(wiki["documents"], 5);
    assert_eq!(
        wiki["purpose"],
        "Decisions and runbooks; new decisions go in Decisions"
    );
    assert!(wiki["last_crawl"].is_string());
    let personal = s.token("personal", &["tasks:read:personal", "search"]);
    let (_, body) = s
        .call("GET", "/v1/knowledge/sources", &personal, None)
        .await;
    let names: Vec<&str> = body["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["HOME", "Wiki"]);

    // An edit shows up once the document is refreshed.
    s.notion.edit(
        "personal",
        &uid(HOSTING),
        None,
        "## Costs\n\nNow fifteen euros a month.",
        "2026-11-02T10:00:00Z",
    );
    let (_, body) = s.call("GET", "/v1/search?q=fifteen", TOKEN, None).await;
    assert!(body["hits"].as_array().unwrap().is_empty());
    let refresh = |body: Value| {
        let s = &s;
        let personal = personal.clone();
        async move {
            s.call("POST", "/v1/knowledge/refresh", &personal, Some(body))
                .await
        }
    };
    let (status, r) = refresh(json!({ "document": url(HOSTING) })).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(
        (&r["scope"], &r["done"], &r["documents"]),
        (&json!("document"), &json!(true), &json!(1))
    );
    assert_eq!(r["document_id"], doc("personal", HOSTING));
    let (_, body) = s.call("GET", "/v1/search?q=fifteen", TOKEN, None).await;
    assert_eq!(titles(&body, "hits"), ["Hosting"]);

    let (status, r) = refresh(json!({ "source": "wiki" })).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(
        (&r["scope"], &r["documents"]),
        (&json!("source"), &json!(5))
    );
    // Everything this token may read: its accounts' sources, not a full crawl.
    let (_, r) = refresh(json!({})).await;
    assert_eq!((&r["scope"], &r["done"]), (&json!("sources"), &json!(true)));
    let (_, r) = s
        .call("POST", "/v1/knowledge/refresh", TOKEN, Some(json!({})))
        .await;
    assert_eq!(r["scope"], "all", "{r}");

    for (body, want) in [
        (
            json!({ "source": "wiki", "document": uid(HOSTING) }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "source": "Marina handbook" }),
            StatusCode::BAD_REQUEST,
        ),
        (json!({ "document": uid(HANDBOOK) }), StatusCode::NOT_FOUND),
        (json!({ "page": uid(HOSTING) }), StatusCode::BAD_REQUEST),
    ] {
        let (status, r) = refresh(body.clone()).await;
        assert_eq!(status, want, "{body}: {r}");
    }
    let tasks = s.token("tasks", &["tasks:read"]);
    for (m, uri) in [
        ("GET", "/v1/knowledge/sources"),
        ("POST", "/v1/knowledge/refresh"),
    ] {
        let (status, _) = s.call(m, uri, &tasks, Some(json!({}))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
    }
}

#[tokio::test]
async fn archived_projects_stay_out_of_knowledge_unless_asked_for() {
    let s = setup().await;
    s.api.archive.set("harbor", true, "test").unwrap();
    let harbor = format!("notion:work:{HARBOR_PAGE}");
    let (_, body) = s.call("GET", "/v1/knowledge/documents", TOKEN, None).await;
    assert!(!titles(&body, "documents").contains(&"Harbor".to_owned()));
    for uri in [
        "/v1/knowledge/documents?include_archived=true",
        "/v1/knowledge/documents?project=harbor",
    ] {
        let (_, body) = s.call("GET", uri, TOKEN, None).await;
        assert!(
            titles(&body, "documents").contains(&"Harbor".to_owned()),
            "{uri}"
        );
    }
    let (_, body) = s.call("GET", "/v1/search?q=berth", TOKEN, None).await;
    assert_eq!(titles(&body, "hits"), ["Handbook"]);
    // Named, it is read anyway; its source is listed with its project.
    let (status, _) = s
        .call(
            "GET",
            &format!("/v1/knowledge/documents/{harbor}"),
            TOKEN,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, body) = s.call("GET", "/v1/knowledge/sources", TOKEN, None).await;
    assert_eq!(body["sources"][0]["project"], "harbor");
}

#[tokio::test]
async fn mcp_tools_read_the_knowledge_base() {
    let s = setup().await;
    let personal = s.token("personal", &["tasks:read:personal", "search"]);
    let text = |r: &Value| -> Value {
        let t = r["content"][0]["text"].as_str().unwrap_or_default();
        serde_json::from_str(t).unwrap_or_else(|_| Value::String(t.to_owned()))
    };
    let call = |id: u64, name: &str, arguments: Value| {
        let (s, personal) = (&s, personal.clone());
        let params = json!({ "name": name, "arguments": arguments });
        async move { s.mcp(&personal, id, "tools/call", params).await.1 }
    };

    let (_, list) = s.mcp(&personal, 1, "tools/list", json!({})).await;
    let tools: Vec<&str> = list["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for t in [
        "search_context",
        "get_document",
        "list_documents",
        "list_knowledge_sources",
        "refresh_knowledge",
    ] {
        assert!(tools.contains(&t), "{t}");
    }

    let r = call(2, "list_knowledge_sources", json!({})).await;
    assert_eq!(text(&r)["sources"][1]["name"], "Wiki", "{r}");
    let r = call(
        3,
        "search_context",
        json!({ "query": "hosting", "properties": ["Status=Accepted"], "sources": ["Wiki"] }),
    )
    .await;
    assert_eq!(titles(&text(&r), "hits"), ["Rent a VPS"], "{r}");
    let r = call(
        4,
        "get_document",
        json!({ "document": doc("personal", HOSTING), "section": "Costs" }),
    )
    .await;
    assert!(
        text(&r)["markdown"].as_str().unwrap().contains("twelve"),
        "{r}"
    );
    let r = call(
        5,
        "list_documents",
        json!({ "under": "Wiki > Decisions", "limit": 1 }),
    )
    .await;
    let l = text(&r);
    assert_eq!(titles(&l, "documents"), ["Colocation"], "{r}");
    assert_eq!(l["next_offset"], 1);
    let r = call(6, "refresh_knowledge", json!({ "source": "Wiki" })).await;
    assert_eq!(text(&r)["done"], true, "{r}");
    // Refusals are tool errors with a message.
    let r = call(7, "get_document", json!({ "document": uid(HANDBOOK) })).await;
    assert_eq!(r["isError"], true, "{r}");
    let r = call(
        8,
        "search_context",
        json!({ "query": "x", "source": "Wiki" }),
    )
    .await;
    assert_eq!(r["isError"], true, "unknown arguments are refused: {r}");
}
