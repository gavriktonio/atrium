//! Time tracking: the plan on its own, then one run end to end against
//! mocked Toggl and Notion. Invented data only.

use std::collections::HashMap;
use std::time::Duration;

use atrium_notion::api::Page;
use atrium_notion::client::ClientOptions;
use atrium_notion::{NotionClient, NotionConnector, NotionOptions};
use atrium_toggl::{Client, Project, TimeEntry, Workspace};
use chrono::{NaiveDate, TimeZone};
use serde_json::{Value, json};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::plan::*;
use super::*;

const ENTRIES: &str = "d1000000-0000-4000-8000-000000000001";
const PROJECTS: &str = "d2000000-0000-4000-8000-000000000002";
const SUMMARIES: &str = "d3000000-0000-4000-8000-000000000003";
const ALPHA: &str = "a0000000-0000-4000-8000-0000000000a1";
const ROW: &str = "e0000000-0000-4000-8000-0000000000e1";

fn tz() -> Tz {
    "Europe/Amsterdam".parse().unwrap()
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 11, 12, 0, 0).unwrap()
}

fn toggl_entry(id: i64, start: &str, seconds: i64) -> TimeEntry {
    let start: DateTime<Utc> = start.parse().unwrap();
    TimeEntry {
        id,
        workspace_id: Some(7),
        project_id: Some(11),
        task_id: None,
        user_id: Some(3),
        description: Some("Write the report".into()),
        start,
        stop: Some(start + TimeDelta::seconds(seconds)),
        duration: seconds,
        billable: true,
        tags: vec![],
        at: start + TimeDelta::seconds(seconds),
        server_deleted_at: None,
        project_name: Some("Alpha".into()),
        client_name: None,
        task_name: None,
    }
}

fn names() -> TogglNames {
    TogglNames {
        workspace: Workspace {
            id: 7,
            name: "Example workspace".into(),
        },
        projects: HashMap::from([(
            11,
            Project {
                id: 11,
                name: "Alpha".into(),
                client_id: Some(5),
            },
        )]),
        clients: HashMap::from([(
            5,
            Client {
                id: 5,
                name: "Example client".into(),
            },
        )]),
    }
}

/// A page as Notion reads it back, from properties as Atrium writes them.
fn page(id: &str, source: &str, written: &Value) -> Value {
    let mut props = serde_json::Map::new();
    for (name, v) in written.as_object().unwrap() {
        let (kind, body) = v.as_object().unwrap().iter().next().unwrap();
        let body = match kind.as_str() {
            "title" | "rich_text" => Value::Array(
                body.as_array()
                    .unwrap()
                    .iter()
                    .map(|t| {
                        let s = t["text"]["content"].clone();
                        json!({ "type": "text", "text": { "content": s }, "plain_text": s })
                    })
                    .collect(),
            ),
            _ => body.clone(),
        };
        props.insert(
            name.clone(),
            json!({ "id": name, "type": kind, kind: body }),
        );
    }
    json!({
        "object": "page", "id": id,
        "created_time": "2026-11-01T10:00:00.000Z", "last_edited_time": "2026-11-02T10:00:00.000Z",
        "in_trash": false, "parent": { "type": "data_source_id", "data_source_id": source },
        "properties": props,
    })
}

fn parse(v: &Value) -> Page {
    serde_json::from_value(v.clone()).unwrap()
}

fn alpha_page() -> Value {
    page(
        ALPHA,
        PROJECTS,
        &json!({
            "Project": { "title": [{ "text": { "content": "Alpha" } }] },
            "Toggl Project ID": { "number": 11 },
        }),
    )
}

fn rows(entries: Vec<Value>, summaries: Vec<Value>, projects: Vec<Value>) -> NotionRows {
    NotionRows {
        entries: entries.iter().map(parse).collect(),
        projects: projects.iter().map(parse).collect(),
        summaries: summaries.iter().map(parse).collect(),
        entries_source: ENTRIES.into(),
        summaries_source: SUMMARIES.into(),
    }
}

/// Plans, then plans again with every write applied as Notion would.
fn settle(toggl: &[TimeEntry]) -> (Plan, NotionRows) {
    let first = plan(
        toggl,
        &names(),
        &rows(vec![], vec![], vec![alpha_page()]),
        tz(),
        now(),
    );
    let mut entries = Vec::new();
    let mut summaries = Vec::new();
    let mut project = alpha_page();
    for (i, w) in first.writes.iter().enumerate() {
        match (&w.kind, &w.op) {
            (Kind::Entry, Op::Create { .. }) => entries.push(page(
                &format!("e0000000-0000-4000-8000-{i:012}"),
                ENTRIES,
                &w.properties,
            )),
            (Kind::Summary, Op::Create { .. }) => summaries.push(page(
                &format!("50000000-0000-4000-8000-{i:012}"),
                SUMMARIES,
                &w.properties,
            )),
            (Kind::Project, Op::Update { .. }) => {
                let mut props = alpha_page()["properties"].clone();
                let written = page(ALPHA, PROJECTS, &w.properties);
                for (k, v) in written["properties"].as_object().unwrap() {
                    props[k] = v.clone();
                }
                project["properties"] = props;
            }
            other => panic!("unexpected write {other:?}"),
        }
    }
    (first, rows(entries, summaries, vec![project]))
}

#[test]
fn a_new_entry_creates_its_row_summaries_and_project_metadata() {
    // 23:30 UTC on 10 November is 00:30 on the 11th in Amsterdam.
    let e = toggl_entry(1001, "2026-11-10T23:30:00Z", 5400);
    let (plan, _) = settle(std::slice::from_ref(&e));
    let c = &plan.counts;
    assert_eq!(
        (c.entries.created, c.summaries.created, c.projects.updated),
        (1, 3, 1)
    );

    let create = &plan.writes[0];
    assert_eq!(create.action(), "time_entry.create");
    let p = &create.properties;
    assert_eq!(
        p["Name"]["title"][0]["text"]["content"],
        "2026-11-11 — Alpha — Write the report"
    );
    assert_eq!(p["Date"]["date"]["start"], "2026-11-11");
    assert_eq!(p["Time"]["date"]["start"], "2026-11-10T23:30:00Z");
    assert_eq!(p["Time"]["date"]["end"], "2026-11-11T01:00:00Z");
    assert_eq!(p["Duration Hours"]["number"], 1.5);
    assert_eq!(p["Project"]["relation"][0]["id"], ALPHA);
    assert_eq!(p["Client"]["select"]["name"], "Example client");
    assert_eq!(
        p["Toggl Entry ID"]["rich_text"][0]["text"]["content"],
        "1001"
    );
    assert_eq!(p["Source"]["select"]["name"], "Toggl Track");

    let summary: Vec<_> = plan
        .writes
        .iter()
        .filter(|w| w.kind == Kind::Summary)
        .map(|w| w.label.clone())
        .collect();
    assert_eq!(
        summary,
        [
            "Alpha — Day — 2026-11-11",
            "Alpha — Week — 2026-11-09",
            "Alpha — Month — 2026-11-01"
        ]
    );
    let project = plan
        .writes
        .iter()
        .find(|w| w.kind == Kind::Project)
        .unwrap();
    assert_eq!(project.properties["Entries Count"]["number"], 1.0);
    assert_eq!(
        project.properties["First Entry"]["date"]["start"],
        "2026-11-11"
    );
    assert_eq!(project.properties["Billable Default"]["checkbox"], true);

    assert_eq!(plan.entries.len(), 1);
    assert_eq!(plan.entries[0].date, NaiveDate::from_ymd_opt(2026, 11, 11));
}

#[test]
fn a_settled_run_writes_nothing() {
    let toggl = [
        toggl_entry(1001, "2026-11-10T09:00:00Z", 3600),
        toggl_entry(1002, "2026-11-11T09:00:00Z", 1800),
    ];
    let (_, settled) = settle(&toggl);
    let again = plan(
        &toggl,
        &names(),
        &settled,
        tz(),
        now() + TimeDelta::hours(1),
    );
    assert!(again.writes.is_empty(), "{:#?}", again.writes);
    assert_eq!(again.counts.entries.unchanged, 2);
    assert_eq!(again.counts.summaries.unchanged, 4);
}

#[test]
fn equal_instants_in_other_offsets_are_not_rewritten() {
    let toggl = [toggl_entry(1001, "2026-11-10T09:00:00Z", 3600)];
    let (_, mut settled) = settle(&toggl);
    // Notion answers with milliseconds and the time zone it shows.
    let mut v = page(ROW, ENTRIES, &json!({}));
    v["properties"] = serde_json::to_value(&settled.entries[0].raw_properties).unwrap();
    v["properties"]["Time"]["date"] =
        json!({ "start": "2026-11-10T10:00:00.000+01:00", "end": "2026-11-10T11:00:00.000+01:00" });
    settled.entries[0] = parse(&v);
    let again = plan(&toggl, &names(), &settled, tz(), now());
    assert!(again.writes.is_empty(), "{:#?}", again.writes);
}

#[test]
fn a_changed_entry_updates_only_its_row_and_counts() {
    let mut toggl = vec![toggl_entry(1001, "2026-11-10T09:00:00Z", 3600)];
    let (_, settled) = settle(&toggl);
    toggl[0].description = Some("Review the report".into());
    toggl[0].at += TimeDelta::hours(1);
    let again = plan(&toggl, &names(), &settled, tz(), now());
    assert_eq!(again.writes.len(), 1, "{:#?}", again.writes);
    let w = &again.writes[0];
    assert_eq!(w.action(), "time_entry.update");
    assert_eq!(w.changed, ["Description", "Name"]);
    // An update carries every property, Last Synced At included.
    assert!(w.properties.get("Last Synced At").is_some());
}

#[test]
fn a_deleted_entry_archives_its_row_and_lowers_the_counts() {
    let mut toggl = vec![
        toggl_entry(1001, "2026-11-10T09:00:00Z", 3600),
        toggl_entry(1002, "2026-11-10T11:00:00Z", 1800),
    ];
    let (_, settled) = settle(&toggl);
    toggl[1].server_deleted_at = Some(now());
    let again = plan(&toggl, &names(), &settled, tz(), now());
    let actions: Vec<_> = again.writes.iter().map(Write::action).collect();
    assert_eq!(
        actions,
        [
            "time_entry.archive",
            "time_project.update",
            "time_summary.update",
            "time_summary.update",
            "time_summary.update"
        ]
    );
    assert!(
        again.writes[2..]
            .iter()
            .all(|w| w.properties["Entries Count"]["number"] == 1.0)
    );
    assert_eq!(again.entries.len(), 1);
}

#[test]
fn running_timers_and_unknown_deletions_are_left_alone() {
    let mut running = toggl_entry(1001, "2026-11-11T09:00:00Z", 0);
    running.stop = None;
    running.duration = -1_782_468_000;
    let mut gone = toggl_entry(1002, "2026-11-10T09:00:00Z", 60);
    gone.server_deleted_at = Some(now());
    let p = plan(
        &[running, gone],
        &names(),
        &rows(vec![], vec![], vec![alpha_page()]),
        tz(),
        now(),
    );
    assert!(p.writes.is_empty());
    assert_eq!((p.counts.running, p.counts.deleted_unknown), (1, 1));
}

#[test]
fn entries_of_a_project_without_a_page_are_reported() {
    let mut e = toggl_entry(1001, "2026-11-10T09:00:00Z", 60);
    e.project_id = Some(12);
    e.project_name = Some("Beta".into());
    let p = plan(
        &[e],
        &names(),
        &rows(vec![], vec![], vec![alpha_page()]),
        tz(),
        now(),
    );
    assert_eq!(
        p.counts.projects_without_page.iter().collect::<Vec<_>>(),
        ["Beta"]
    );
    assert_eq!(p.writes.len(), 1);
    assert_eq!(p.writes[0].properties["Project"]["relation"], json!([]));
}

#[test]
fn the_latest_change_of_an_entry_wins() {
    let old = toggl_entry(1001, "2026-11-10T09:00:00Z", 60);
    let mut new = old.clone();
    new.at += TimeDelta::minutes(5);
    new.description = Some("newer".into());
    let merged = merge([vec![new.clone()], vec![old]]);
    assert_eq!(merged, [new]);
}

#[test]
fn weeks_are_iso_weeks_and_months_end_on_their_last_day() {
    // Thursday 31 December 2026 is in ISO week 53 of 2026.
    let e = toggl_entry(1001, "2026-12-31T09:00:00Z", 60);
    let (p, _) = settle(&[e]);
    let get = |label: &str| {
        p.writes
            .iter()
            .find(|w| w.label == label)
            .unwrap_or_else(|| panic!("no {label}"))
            .properties
            .clone()
    };
    let week = get("Alpha — Week — 2026-12-28");
    assert_eq!(week["Period End"]["date"]["start"], "2027-01-03");
    assert_eq!(week["ISO Week"]["number"], 53.0);
    assert_eq!(week["Year"]["number"], 2026.0);
    let month = get("Alpha — Month — 2026-12-01");
    assert_eq!(month["Period End"]["date"]["start"], "2026-12-31");
    assert_eq!(month["ISO Week"]["number"], Value::Null);
}

// ---- One run end to end ----

fn list(results: Vec<Value>) -> Value {
    json!({ "object": "list", "results": results, "next_cursor": null, "has_more": false })
}

/// A data source whose property ids are `p<n>`, plus a rollup no run reads.
fn data_source(id: &str, props: &[&str]) -> Value {
    let mut schema = serde_json::Map::new();
    for (i, name) in props.iter().chain(&["Project entries"]).enumerate() {
        schema.insert(
            (*name).to_owned(),
            json!({ "id": format!("p{i}"), "name": name, "type": "rich_text", "rich_text": {} }),
        );
    }
    json!({ "object": "data_source", "id": id, "title": [],
            "parent": { "type": "database_id", "database_id": "db" }, "properties": schema })
}

#[test]
fn a_run_reads_every_property_it_compares() {
    let (p, _) = settle(&[toggl_entry(1001, "2026-11-10T09:00:00Z", 60)]);
    for w in &p.writes {
        let read = match w.kind {
            Kind::Entry => ENTRY_PROPS,
            Kind::Project => PROJECT_PROPS,
            Kind::Summary => SUMMARY_PROPS,
        };
        for name in w.properties.as_object().unwrap().keys() {
            assert!(
                name == "Last Synced At" || read.contains(&name.as_str()),
                "{:?} writes {name} but does not read it",
                w.kind
            );
        }
    }
}

fn database(id: &str, source: &str) -> Value {
    json!({ "object": "database", "id": id, "title": [], "parent": { "type": "workspace", "workspace": true },
            "data_sources": [{ "id": source, "name": "x" }] })
}

#[tokio::test]
async fn a_run_sends_its_writes_through_the_outbox_and_keeps_the_mirror() {
    let toggl = MockServer::start().await;
    let notion = MockServer::start().await;
    let start = (Utc::now() - TimeDelta::days(1))
        .with_time(chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap())
        .unwrap();
    let stop = start + TimeDelta::hours(1);
    let entry = json!({
        "id": 1001, "workspace_id": 7, "project_id": 11, "user_id": 3,
        "description": "Write the report", "start": stamp(start),
        "stop": stamp(stop), "duration": 3600, "billable": true, "tags": [],
        "at": stamp(stop), "server_deleted_at": null, "project_name": "Alpha"
    });
    for (p, body) in [
        (
            "/api/v9/workspaces/7",
            json!({ "id": 7, "name": "Example workspace" }),
        ),
        (
            "/api/v9/workspaces/7/projects",
            json!([{ "id": 11, "name": "Alpha", "client_id": null }]),
        ),
        ("/api/v9/workspaces/7/clients", json!([])),
        ("/api/v9/me/time_entries", json!([entry])),
    ] {
        Mock::given(method("GET"))
            .and(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&toggl)
            .await;
    }
    for (db, ds, props) in [
        ("db1", ENTRIES, ENTRY_PROPS),
        ("db2", PROJECTS, PROJECT_PROPS),
        ("db3", SUMMARIES, SUMMARY_PROPS),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("/v1/databases/{db}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(database(db, ds)))
            .mount(&notion)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/data_sources/{ds}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(data_source(ds, props)))
            .mount(&notion)
            .await;
    }
    for (ds, rows) in [
        (ENTRIES, vec![]),
        (PROJECTS, vec![alpha_page()]),
        (SUMMARIES, vec![]),
    ] {
        // Only the properties a run reads: never the rollup.
        Mock::given(method("POST"))
            .and(path(format!("/v1/data_sources/{ds}/query")))
            .and(wiremock::matchers::query_param("filter_properties", "p0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(list(rows)))
            .mount(&notion)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/v1/pages"))
        .and(body_partial_json(
            json!({ "parent": { "data_source_id": ENTRIES } }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(ROW, ENTRIES, &json!({}))))
        .expect(1)
        .mount(&notion)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/pages"))
        .and(body_partial_json(
            json!({ "parent": { "data_source_id": SUMMARIES } }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(
            "50000000-0000-4000-8000-000000000001",
            SUMMARIES,
            &json!({}),
        )))
        .expect(3)
        .mount(&notion)
        .await;
    Mock::given(method("PATCH"))
        .and(path(format!("/v1/pages/{ALPHA}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(alpha_page()))
        .expect(1)
        .mount(&notion)
        .await;

    let client = NotionClient::with_options(
        "t",
        ClientOptions {
            base_url: notion.uri(),
            min_interval: Duration::ZERO,
            ..ClientOptions::default()
        },
    );
    let mut connector = NotionConnector::new(NotionOptions::default());
    connector.add_account("personal", client, vec![]);
    let config = Config::from_yaml(
        "hub: { bind: '127.0.0.1:7410', data_dir: /nonexistent, timezone: Europe/Amsterdam }\n\
         notion: [{ id: personal, token_env: PATH, writable: true }]\n\
         time_tracking: { toggl_token_env: PATH, workspace: 7, notion_account: personal, entries: db1, projects: db2, summaries: db3 }\n",
    )
    .unwrap();
    let db = Db::open_in_memory().unwrap();
    crate::migrate(&db).unwrap();
    let hub = Arc::new(
        crate::notion::Hub::with_connector(config.clone(), connector, db.clone()).unwrap(),
    );
    let tt = TimeTracking::with_client(
        config.time_tracking.clone().unwrap(),
        TogglClient::with_base("t", &toggl.uri()),
        hub,
        db.clone(),
        tz(),
    );

    let dry = tt.sync(true, None).await;
    assert_eq!(dry.error, None);
    assert_eq!(dry.writes.len(), 5);
    assert_eq!(tt.last_report().unwrap().map(|r| r.dry_run), None);

    let r = tt.sync(false, None).await;
    assert_eq!(r.error, None);
    assert_eq!((r.sent, r.failed, r.days), (5, 0, 30));
    let audit = db.recent_audit(10).unwrap();
    assert_eq!(audit.len(), 5);
    assert!(audit.iter().all(|a| a.connector == "notion-time:personal"));
    assert!(
        audit
            .iter()
            .any(|a| a.action == "time_entry.create" && a.target.as_deref() == Some(ROW))
    );

    let store = tt.store();
    assert_eq!(store.instant("cursor").unwrap(), Some(stop - OVERLAP));
    assert!(store.instant("last_wide").unwrap().is_some());
    let mirrored: (i64, String, i64) = db
        .conn()
        .unwrap()
        .query_row(
            "SELECT toggl_id, project, seconds FROM time_entries",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(mirrored, (1001, "Alpha".into(), 3600));
    assert_eq!(tt.last_report().unwrap().unwrap().sent, 5);

    // Within the week, the next run reads the short window.
    let next = tt.sync(true, None).await;
    assert_eq!(next.days, 14);
}
