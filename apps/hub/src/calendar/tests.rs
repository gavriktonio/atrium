//! Calendars end to end through the router: a Notion calendar in a writable
//! `work` account and a shown Google calendar in `personal`, both mocked,
//! with the projection into a Google calendar. Invented data only.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use atrium_core::api::{HubEvent, database_ref, meeting_ref};
use atrium_core::config::Config;
use atrium_core::model::{ContainerRef, Identity, Person, Project, SourceRef};
use atrium_google::{CalendarClient, ServiceAccountKey};
use atrium_notion::client::ClientOptions;
use atrium_notion::{NotionClient, NotionConnector, NotionOptions};
use atrium_store::Db;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine;
use chrono::{TimeDelta, Utc};
use chrono_tz::Tz;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use wiremock::matchers::{body_partial_json, method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::api::{Api, routes};
use crate::registry::Registry;
use crate::tokens::Scope;

mod scheduled;

const CAL: &str = "e0000000-0000-4000-8000-000000000001";
const STANDUP: &str = "a0000000-0000-4000-8000-0000000000a1";
const HOLIDAY: &str = "a0000000-0000-4000-8000-0000000000a2";
const NEW: &str = "a0000000-0000-4000-8000-0000000000a3";
const SHOWN: &str = "you@example.org";
const SERIES: &str = "e0000000-0000-4000-8000-000000000003";
const SERIES_ROW: &str = "f0000000-0000-4000-8000-0000000000f1";
const CONN: &str = "e0000000-0000-4000-8000-000000000004";
const ROW_GOOGLE: &str = "f0000000-0000-4000-8000-0000000000f2";
const ROW_LINK: &str = "f0000000-0000-4000-8000-0000000000f3";
const ZAK: &str = "zak@example.org";
const ANTON_USER: &str = "b0000000-0000-4000-8000-000000000001";
const TARGET: &str = "atrium@group.calendar.google.com";

fn key_pem() -> String {
    use aws_lc_rs::encoding::AsDer;
    let pair =
        aws_lc_rs::signature::RsaKeyPair::generate(aws_lc_rs::rsa::KeySize::Rsa2048).unwrap();
    let der = pair.as_der().unwrap();
    let body = base64::engine::general_purpose::STANDARD.encode(der.as_ref());
    format!("-----BEGIN PRIVATE KEY-----\n{body}\n-----END PRIVATE KEY-----\n")
}

fn data_source() -> Value {
    json!({
        "object": "data_source", "id": CAL, "title": [{ "plain_text": "TRL Calendar" }],
        "parent": { "type": "database_id", "database_id": "db000000-0000-4000-8000-000000000002" },
        "properties": {
            "Name": { "id": "title", "name": "Name", "type": "title", "title": {} },
            "Date": { "id": "d", "name": "Date", "type": "date", "date": {} },
            "Type": { "id": "t", "name": "Type", "type": "select", "select": { "options": [
                { "name": "Meeting" }, { "name": "Holiday" } ] } },
            "Where": { "id": "w", "name": "Where", "type": "rich_text", "rich_text": {} },
            "Series": { "id": "s", "name": "Series", "type": "relation", "relation": { "data_source_id": SERIES } },
            "atrium_id": { "id": "k", "name": "atrium_id", "type": "rich_text", "rich_text": {} }
        }
    })
}

fn page(id: &str, title: &str, date: Value, kind: &str) -> Value {
    json!({
        "object": "page", "id": id,
        "created_time": "2026-11-01T10:00:00.000Z", "last_edited_time": "2026-11-02T10:00:00.000Z",
        "in_trash": false, "url": format!("https://www.notion.so/{}", id.replace('-', "")),
        "parent": { "type": "data_source_id", "data_source_id": CAL },
        "properties": {
            "Name": { "id": "title", "type": "title", "title": [{ "plain_text": title, "text": { "content": title } }] },
            "Date": { "id": "d", "type": "date", "date": date },
            "Type": { "id": "t", "type": "select", "select": { "name": kind } },
            "Where": { "id": "w", "type": "rich_text", "rich_text": [] }
        }
    })
}

fn day(offset: i64) -> String {
    (Utc::now() + TimeDelta::days(offset))
        .date_naive()
        .to_string()
}

/// `hh:mm` on day `offset` in Amsterdam, as an instant.
fn amsterdam(offset: i64, hh: u32, mm: u32) -> chrono::DateTime<Utc> {
    use chrono::TimeZone;
    let d = (Utc::now() + TimeDelta::days(offset)).date_naive();
    Tz::Europe__Amsterdam
        .from_local_datetime(&d.and_hms_opt(hh, mm, 0).unwrap())
        .earliest()
        .unwrap()
        .with_timezone(&Utc)
}

fn utc_text(t: chrono::DateTime<Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

struct Setup {
    notion: MockServer,
    google: MockServer,
    db: Db,
    api: Arc<Api>,
    cal: ContainerRef,
    shown: ContainerRef,
}

impl Setup {
    fn token(&self, name: &str, scopes: &[&str]) -> String {
        let scopes: Vec<Scope> = scopes.iter().map(|s| s.parse().unwrap()).collect();
        self.api.tokens.create(name, &scopes, None).unwrap().token
    }

    async fn call(
        &self,
        verb: &str,
        uri: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(verb)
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

    async fn sync(&self) {
        let r = self.api.calendars.sync_notion(Utc::now()).await;
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        let r = self.api.calendars.sync_google(Utc::now()).await;
        assert!(r.errors.is_empty(), "{:?}", r.errors);
    }

    async fn google_calls(&self, verb: &str, p: &str) -> Vec<Value> {
        self.google
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.method.as_str() == verb && r.url.path().starts_with(p))
            .map(|r| serde_json::from_slice(&r.body).unwrap_or(Value::Null))
            .collect()
    }

    fn audited(&self) -> Value {
        self.db.recent_audit(1).unwrap()[0].detail.clone().unwrap()
    }
}

async fn setup() -> Setup {
    setup_with("").await
}

/// [`setup`] with more hub config (a `calendars:` section).
async fn setup_with(extra: &str) -> Setup {
    let notion = MockServer::start().await;
    let google = MockServer::start().await;
    let tomorrow = day(1);
    let standup = page(
        STANDUP,
        "Standup",
        json!({ "start": format!("{tomorrow}T10:00:00.000"), "end": format!("{tomorrow}T10:15:00.000"), "time_zone": "Europe/Amsterdam" }),
        "Meeting",
    );
    let holiday = page(
        HOLIDAY,
        "Holiday",
        json!({ "start": day(3), "end": day(4) }),
        "Holiday",
    );
    Mock::given(method("GET"))
        .and(path(format!("/v1/data_sources/{CAL}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(data_source()))
        .mount(&notion)
        .await;
    // Looking for an idempotency key: nothing yet.
    Mock::given(method("POST"))
        .and(path(format!("/v1/data_sources/{CAL}/query")))
        .and(body_partial_json(
            json!({ "filter": { "property": "atrium_id" } }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "results": [], "next_cursor": null, "has_more": false
        })))
        .mount(&notion)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/v1/data_sources/{CAL}/query")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "results": [standup, holiday], "next_cursor": null, "has_more": false
        })))
        .mount(&notion)
        .await;
    let created = page(
        NEW,
        "Design review",
        json!({ "start": format!("{tomorrow}T14:00:00.000"), "end": format!("{tomorrow}T15:00:00.000"), "time_zone": "Europe/Amsterdam" }),
        "Meeting",
    );
    Mock::given(method("POST"))
        .and(path("/v1/pages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(created.clone()))
        .mount(&notion)
        .await;
    let mut trashed = created.clone();
    trashed["in_trash"] = true.into();
    let mut renamed = created.clone();
    renamed["properties"]["Name"]["title"][0]["plain_text"] = "Design review II".into();
    Mock::given(method("PATCH"))
        .and(path(format!("/v1/pages/{NEW}")))
        .and(body_partial_json(json!({ "in_trash": true })))
        .respond_with(ResponseTemplate::new(200).set_body_json(trashed))
        .mount(&notion)
        .await;
    Mock::given(method("PATCH"))
        .and(path(format!("/v1/pages/{NEW}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(renamed))
        .mount(&notion)
        .await;

    // Google: tokens, the shown calendar (one own event, one invitation).
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "access_token": "tok", "expires_in": 3600 })),
        )
        .mount(&google)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/calendar/v3/calendars/{SHOWN}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": SHOWN, "summary": "you@example.org", "timeZone": "Europe/Amsterdam"
        })))
        .mount(&google)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/calendar/v3/calendars/{SHOWN}/events")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "accessRole": "writer", "items": [
            { "id": "climb_1", "summary": "Climbing", "organizer": { "email": SHOWN }, "recurringEventId": "climb",
              "start": { "dateTime": format!("{}T17:00:00Z", day(10)) }, "end": { "dateTime": format!("{}T19:00:00Z", day(10)) } },
            { "id": "dentist", "summary": "Dentist", "organizer": { "email": SHOWN },
              "start": { "dateTime": format!("{tomorrow}T08:00:00Z") }, "end": { "dateTime": format!("{tomorrow}T08:30:00Z") } },
            { "id": "invite", "summary": "Board", "organizer": { "email": "boss@example.org" },
              "start": { "dateTime": format!("{tomorrow}T16:00:00Z") }, "end": { "dateTime": format!("{tomorrow}T17:00:00Z") } }
        ] })))
        .mount(&google)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/calendar/v3/calendars/{TARGET}/events")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "items": [] })))
        .mount(&google)
        .await;
    // Writes: updates of unknown ids are 404, inserts and patches echo.
    Mock::given(method("PUT"))
        .and(path_regex(r"^/calendar/v3/calendars/[^/]+/events/[^/]+$"))
        .respond_with(
            ResponseTemplate::new(404)
                .set_body_json(json!({ "error": { "message": "Not Found" } })),
        )
        .mount(&google)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"^/calendar/v3/calendars/[^/]+/events$"))
        .respond_with(|req: &wiremock::Request| {
            let mut body: Value = serde_json::from_slice(&req.body).unwrap();
            body["organizer"] = json!({ "email": SHOWN });
            ResponseTemplate::new(200).set_body_json(body)
        })
        .mount(&google)
        .await;
    Mock::given(method("PATCH"))
        .and(path(format!("/calendar/v3/calendars/{SHOWN}/events/dentist")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "dentist", "summary": "Dentist (moved)", "organizer": { "email": SHOWN },
            "start": { "dateTime": format!("{tomorrow}T09:00:00Z") }, "end": { "dateTime": format!("{tomorrow}T09:30:00Z") }
        })))
        .mount(&google)
        .await;
    Mock::given(method("DELETE"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&google)
        .await;

    let client = NotionClient::with_options(
        "t",
        ClientOptions {
            base_url: notion.uri(),
            min_interval: Duration::ZERO,
            ..ClientOptions::default()
        },
    );
    let mut connector = NotionConnector::new(NotionOptions {
        timezone: Some("Europe/Amsterdam".into()),
        ..NotionOptions::default()
    });
    connector.add_account("work", client, vec![]);
    connector
        .add_mapping(
            atrium_core::mapping::Mapping::from_yaml(&format!(
                "source: notion:work/{CAL}\nentity: events\nfields:\n  when: {{ property: Date }}\n  kind: {{ property: Type }}\n  location: {{ property: Where }}\n"
            ))
            .unwrap(),
        )
        .unwrap();
    let cal = connector.container("work", CAL);
    let config = Config::from_yaml(&format!(
        "hub: {{ bind: '127.0.0.1:7410', data_dir: /nonexistent, timezone: Europe/Amsterdam }}\n\
         notion: [{{ id: work, token_env: PATH, writable: true }}]\n\
         google:\n  - id: personal\n    credentials_env: PATH\n    writable: true\n    show: [{{ calendar: {SHOWN}, name: Personal, writable: true }}]\n    projection: {{ calendar: {TARGET} }}\n{extra}"
    ))
    .unwrap();
    let db = Db::open_in_memory().unwrap();
    crate::migrate(&db).unwrap();
    let events = crate::events::Bus::default();
    let hub = Arc::new(
        crate::notion::Hub::with_connector(config.clone(), connector, db.clone())
            .unwrap()
            .with_events(events.clone()),
    );
    let reg = Registry {
        projects: vec![Project {
            id: "vopus".into(),
            name: "VOPUS".into(),
            aliases: vec![],
            keywords: vec![],
            page: None,
            task_containers: vec![],
            calendar_containers: vec![cal.clone()],
            people: vec![],
        }],
        people: vec![Person {
            id: "anton".into(),
            name: "Anton".into(),
            aliases: vec![],
            emails: vec![SHOWN.into()],
            identities: vec![Identity {
                connector: "notion".into(),
                account: "work".into(),
                external_id: "b0000000-0000-4000-8000-000000000001".into(),
            }],
        }],
        targets: vec![],
        read_only: vec![],
        discovered: vec![],
        refreshed_at: Some(Utc::now()),
    };
    hub.connector().set_directory(reg.directory());
    let registry = Arc::new(RwLock::new(reg));
    let key = ServiceAccountKey::new(
        "atrium@p.iam.gserviceaccount.com",
        &key_pem(),
        &format!("{}/token", google.uri()),
    );
    let gclient =
        CalendarClient::for_key(key, true).with_base(&format!("{}/calendar/v3", google.uri()));
    let calendars = Arc::new(
        Calendars::for_tests(
            hub.clone(),
            vec![(config.google[0].clone(), gclient)],
            Cache::new(db.clone()),
            Outbox::new(db.clone()),
            registry.clone(),
            Tz::Europe__Amsterdam,
        )
        .with_config(config.calendars.clone())
        .with_events(events.clone()),
    );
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
        knowledge: None,
        token: None,
        tokens: crate::tokens::Store::new(db.clone()),
        me: Some("anton".into()),
        timezone: Tz::Europe__Amsterdam,
        guess_timeout: Duration::from_secs(5),
        send_timeout: Duration::from_secs(10),
        tasks: crate::tasks::Cache::new(db.clone()),
        events,
        mcp_allowed_origins: Vec::new(),
    });
    Setup {
        notion,
        google,
        db,
        api,
        cal,
        shown: ContainerRef {
            connector: "google".into(),
            account: "personal".into(),
            container_id: SHOWN.into(),
        },
    }
}

fn titles(list: &Value) -> Vec<String> {
    list["meetings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["title"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn both_calendars_sync_and_reads_follow_the_token() {
    let s = setup().await;
    s.sync().await;
    let all = s.token("all", &["meetings:read"]);
    let work = s.token("work", &["meetings:read:work"]);
    let tasks = s.token("tasks", &["tasks:read"]);
    let uri = format!("/v1/meetings?to={}", day(7));

    let (status, list) = s.call("GET", &uri, &all, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(titles(&list), ["Dentist", "Standup", "Board", "Holiday"]);
    let ms = list["meetings"].as_array().unwrap();
    let standup = ms.iter().find(|m| m["title"] == "Standup").unwrap();
    assert_eq!(
        standup["start"].as_str().unwrap(),
        utc_text(amsterdam(1, 10, 0)),
        "Amsterdam time, stored as UTC"
    );
    assert_eq!(standup["calendar_name"], "TRL Calendar");
    assert_eq!(standup["project"], "vopus");
    let holiday = ms.iter().find(|m| m["title"] == "Holiday").unwrap();
    assert_eq!(
        (
            holiday["all_day"].clone(),
            holiday["start_date"].clone(),
            holiday["end_date"].clone()
        ),
        (json!(true), json!(day(3)), json!(day(4)))
    );
    assert_eq!(holiday["kind"], "time_off");
    let board = ms.iter().find(|m| m["title"] == "Board").unwrap();
    assert_eq!(board["writable"], false, "someone else's invitation");
    assert_eq!(
        ms.iter().find(|m| m["title"] == "Dentist").unwrap()["attendees"],
        Value::Null
    );

    let (_, list) = s.call("GET", &uri, &work, None).await;
    assert_eq!(titles(&list), ["Standup", "Holiday"]);
    let (status, _) = s.call("GET", &uri, &tasks, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // A window of one day: the all-day entry is only in its own days.
    let (_, list) = s
        .call(
            "GET",
            &format!("/v1/meetings?from={}&to={}", day(2), day(2)),
            &all,
            None,
        )
        .await;
    assert!(titles(&list).is_empty(), "{list}");

    let (status, cs) = s.call("GET", "/v1/calendar-status", &work, None).await;
    assert_eq!(status, StatusCode::OK, "{cs}");
    let cals = cs["calendars"].as_array().unwrap();
    assert_eq!(cals.len(), 1);
    assert_eq!(cals[0]["writable"], false, "no write scope");
    assert_eq!(cals[0]["meetings"], 2);
    assert!(cs["projection"].is_null(), "needs every projected account");
    let (_, cs) = s.call("GET", "/v1/calendar-status", &all, None).await;
    assert_eq!(cs["calendars"].as_array().unwrap().len(), 2);
    assert_eq!(
        cs["projection"]["target"],
        format!("google:personal:{TARGET}")
    );
}

#[tokio::test]
async fn notion_entries_are_created_changed_and_deleted_through_the_outbox() {
    let s = setup().await;
    s.sync().await;
    let agent = s.token("claude", &["meetings:read", "meetings:write:work"]);
    let mut events = s.api.events.subscribe();
    let body = json!({
        "title": "Design review",
        "calendar": database_ref(&s.cal),
        "start": amsterdam(1, 14, 0).with_timezone(&Tz::Europe__Amsterdam).to_rfc3339(),
        "kind": "meeting",
        "location": "Room 2",
    });
    let (status, r) = s.call("POST", "/v1/meetings", &agent, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["status"], "sent", "{r}");
    assert_eq!(r["meeting"]["title"], "Design review");
    assert_eq!(r["meeting"]["writable"], true);
    assert_eq!(s.audited()["actor"], "claude");
    let sent: Vec<Value> = s
        .notion
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == "POST" && r.url.path() == "/v1/pages")
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    assert_eq!(
        sent[0]["properties"]["Date"]["date"]["time_zone"],
        "Europe/Amsterdam"
    );
    assert_eq!(
        sent[0]["properties"]["Date"]["date"]["start"],
        format!("{}T14:00:00", day(1))
    );
    assert_eq!(
        sent[0]["properties"]["Type"],
        json!({ "select": { "name": "Meeting" } })
    );
    let new_ref = r["meeting"]["ref"].as_str().unwrap().to_owned();
    // Announced to the app, and the cache has it at once.
    let mut seen = Vec::new();
    while let Ok(Some(e)) = tokio::time::timeout(Duration::from_millis(50), events.next()).await {
        seen.push(e);
    }
    assert!(
        seen.iter().any(
            |e| matches!(e, HubEvent::MeetingsChanged { meeting: Some(m), .. } if *m == new_ref)
        ),
        "{seen:?}"
    );
    let (status, got) = s
        .call("GET", &format!("/v1/meetings/{new_ref}"), &agent, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{got}");

    // Fields the calendar does not have are refused before anything is queued.
    let (status, r) = s
        .call(
            "PATCH",
            &format!("/v1/meetings/{new_ref}"),
            &agent,
            Some(json!({ "attendees": ["anton"] })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{r}");
    let (status, r) = s
        .call(
            "PATCH",
            &format!("/v1/meetings/{new_ref}"),
            &agent,
            Some(json!({ "title": "Design review II" })),
        )
        .await;
    assert_eq!(
        (status, r["status"].clone()),
        (StatusCode::OK, json!("sent")),
        "{r}"
    );
    assert_eq!(r["meeting"]["title"], "Design review II");

    let (status, r) = s
        .call("DELETE", &format!("/v1/meetings/{new_ref}"), &agent, None)
        .await;
    assert_eq!(
        (status, r["status"].clone()),
        (StatusCode::OK, json!("sent")),
        "{r}"
    );
    let (status, _) = s
        .call("GET", &format!("/v1/meetings/{new_ref}"), &agent, None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Another account's calendar needs its own scope.
    let (status, _) = s
        .call(
            "POST",
            "/v1/meetings",
            &agent,
            Some(json!({ "title": "x", "calendar": database_ref(&s.shown), "date": day(1) })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn google_entries_are_written_but_invitations_are_not() {
    let s = setup().await;
    s.sync().await;
    let app = s.token("pixel", &["meetings:read", "meetings:write:personal"]);
    let body = json!({
        "title": "Lunch",
        "calendar": database_ref(&s.shown),
        "start": utc_text(amsterdam(2, 12, 0)),
        "timezone": "Europe/Lisbon",
    });
    let (status, r) = s
        .call("POST", "/v1/meetings", &app, Some(body.clone()))
        .await;
    assert_eq!(
        (status, r["status"].clone()),
        (StatusCode::OK, json!("sent")),
        "{r}"
    );
    let inserts = s
        .google_calls("POST", &format!("/calendar/v3/calendars/{SHOWN}/events"))
        .await;
    assert_eq!(inserts.len(), 1);
    assert_eq!(inserts[0]["start"]["timeZone"], "Europe/Lisbon");
    assert!(inserts[0]["id"].as_str().unwrap().starts_with("atrium"));
    assert!(inserts[0].get("attendees").is_none());
    // Attendees cannot be given for a Google calendar (nobody is invited).
    let mut with_people = body.clone();
    with_people["attendees"] = json!(["anton"]);
    let (status, _) = s
        .call("POST", "/v1/meetings", &app, Some(with_people))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let dentist = meeting_ref(&SourceRef {
        container: s.shown.clone(),
        external_id: "dentist".into(),
    });
    let (status, r) = s
        .call(
            "PATCH",
            &format!("/v1/meetings/{dentist}"),
            &app,
            Some(json!({ "start": utc_text(amsterdam(1, 10, 0)) })),
        )
        .await;
    assert_eq!(
        (status, r["meeting"]["title"].clone()),
        (StatusCode::OK, json!("Dentist (moved)")),
        "{r}"
    );
    let patch = &s.google_calls("PATCH", "/calendar/v3/calendars/").await[0];
    let end = (amsterdam(1, 10, 30))
        .with_timezone(&Tz::Europe__Amsterdam)
        .to_rfc3339();
    assert_eq!(patch["end"]["dateTime"], end, "keeps its 30 minutes");

    let invite = meeting_ref(&SourceRef {
        container: s.shown.clone(),
        external_id: "invite".into(),
    });
    let (status, r) = s
        .call("DELETE", &format!("/v1/meetings/{invite}"), &app, None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{r}");
}

#[tokio::test]
async fn an_occurrence_of_a_series_can_be_changed_on_its_own() {
    let s = setup().await;
    s.sync().await;
    let app = s.token("pixel", &["meetings:read", "meetings:write:personal"]);
    let climb = meeting_ref(&SourceRef {
        container: s.shown.clone(),
        external_id: "climb_1".into(),
    });
    let (status, r) = s
        .call("GET", &format!("/v1/meetings/{climb}"), &app, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(
        (r["writable"].clone(), r["repeats"].clone()),
        (json!(true), json!(true)),
        "{r}"
    );
    let (status, r) = s
        .call("DELETE", &format!("/v1/meetings/{climb}"), &app, None)
        .await;
    assert_eq!(
        (status, r["status"].clone()),
        (StatusCode::OK, json!("sent")),
        "{r}"
    );
}

#[tokio::test]
async fn a_calendar_google_shares_read_only_takes_no_writes() {
    let s = setup().await;
    Mock::given(method("GET"))
        .and(path(format!("/calendar/v3/calendars/{SHOWN}/events")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "accessRole": "reader", "items": [
            { "id": "dentist", "summary": "Dentist", "organizer": { "email": SHOWN },
              "start": { "dateTime": format!("{}T08:00:00Z", day(1)) }, "end": { "dateTime": format!("{}T08:30:00Z", day(1)) } }
        ] })))
        .with_priority(1)
        .mount(&s.google)
        .await;
    s.sync().await;
    let app = s.token("pixel", &["meetings:read", "meetings:write:personal"]);
    let (_, cs) = s.call("GET", "/v1/calendar-status", &app, None).await;
    let shown = cs["calendars"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["connector"] == "google")
        .unwrap();
    assert_eq!(shown["writable"], false, "{cs}");
    let dentist = meeting_ref(&SourceRef {
        container: s.shown.clone(),
        external_id: "dentist".into(),
    });
    let (status, r) = s
        .call(
            "PATCH",
            &format!("/v1/meetings/{dentist}"),
            &app,
            Some(json!({ "title": "Dentist" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{r}");
    assert!(
        s.google_calls("PATCH", "/calendar/v3/calendars/")
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn the_projection_queues_only_changes_and_keeps_google_in_step() {
    let s = setup().await;
    s.sync().await;
    let cals = &s.api.calendars;
    let r = cals.project(true, false).await.unwrap();
    assert_eq!(
        (r.desired, r.upserts, r.deletes),
        (1, 1, 0),
        "the holiday is not a meeting"
    );
    cals.flush_all().await;
    let inserts = s
        .google_calls("POST", &format!("/calendar/v3/calendars/{TARGET}/events"))
        .await;
    assert_eq!(inserts.len(), 1);
    assert_eq!(inserts[0]["summary"], "Standup");
    assert_eq!(inserts[0]["start"]["timeZone"], "Europe/Amsterdam");
    assert!(
        inserts[0]["description"]
            .as_str()
            .unwrap()
            .contains("Project: VOPUS")
    );
    let id = inserts[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(s.db.recent_audit(1).unwrap()[0].action, "calendar.upsert");

    // Nothing changed: nothing is queued.
    let r = cals.project(false, false).await.unwrap();
    assert_eq!(r.queued(), 0);

    // The entry moves in Notion: one update.
    let standup = SourceRef {
        container: s.cal.clone(),
        external_id: STANDUP.into(),
    };
    let mut moved = cals.cache().get(&standup).unwrap().unwrap();
    moved.start += TimeDelta::hours(1);
    moved.end += TimeDelta::hours(1);
    moved.updated_at = Utc::now();
    cals.cache().upsert(&moved).unwrap();
    assert_eq!(cals.project(false, false).await.unwrap().upserts, 1);

    // It disappears from Notion: deleted from Google.
    cals.cache().remove(&standup).unwrap();
    let r = cals.project(false, false).await.unwrap();
    assert_eq!(r.deletes, 1);
    cals.flush_all().await;
    let deleted = s
        .google
        .received_requests()
        .await
        .unwrap()
        .iter()
        .any(|r| r.method.as_str() == "DELETE" && r.url.path().ends_with(&id));
    assert!(deleted);
    assert!(cals.cache().items(Some("config")).unwrap().is_empty());
    let status = cals.projection_status().unwrap().unwrap();
    assert_eq!((status.sent, status.queued, status.failed), (0, 0, 0));
}

#[tokio::test]
async fn entries_further_ahead_than_the_window_are_kept_not_deleted() {
    let s = setup().await;
    s.sync().await;
    let cals = &s.api.calendars;
    cals.project(false, false).await.unwrap();
    cals.flush_all().await;
    let standup = SourceRef {
        container: s.cal.clone(),
        external_id: STANDUP.into(),
    };
    // Moved 200 days ahead (past the 120-day window): left where it is.
    let mut far = cals.cache().get(&standup).unwrap().unwrap();
    far.start += TimeDelta::days(200);
    far.end += TimeDelta::days(200);
    far.updated_at = Utc::now();
    cals.cache().upsert(&far).unwrap();
    let r = cals.project(false, false).await.unwrap();
    assert_eq!((r.upserts, r.deletes), (0, 0));
    assert_eq!(cals.cache().items(Some("config")).unwrap().len(), 1);
    // No longer a meeting: it goes, however far ahead.
    far.kind = Some(atrium_core::model::EventKind::TimeOff);
    cals.cache().upsert(&far).unwrap();
    assert_eq!(cals.project(false, false).await.unwrap().deletes, 1);
}

#[tokio::test]
async fn a_pass_that_would_empty_the_calendar_is_refused() {
    let s = setup().await;
    let cache = s.api.calendars.cache();
    cache
        .set_connection_target("config", &format!("google:personal:{TARGET}"))
        .unwrap();
    for n in 0..12 {
        cache
            .put_item(&crate::meetings::ItemRow {
                connection: "config".into(),
                source: format!("notion:work:{CAL}:gone-{n}"),
                target_id: format!("atrium{n}"),
                hash: "h".into(),
                state: crate::meetings::ItemState::Sent,
                sent: None,
                outbox_id: None,
                error: None,
            })
            .unwrap();
    }
    let r = s.api.calendars.project(false, false).await.unwrap();
    assert_eq!(r.deletes, 0);
    assert!(r.refused.unwrap().contains("--allow-deletes"));
    let status = s.api.calendars.projection_status().unwrap().unwrap();
    assert!(status.last_error.unwrap().contains("refused"));
    let r = s.api.calendars.project(false, true).await.unwrap();
    assert_eq!(r.deletes, 12);
}

#[tokio::test]
async fn meeting_notes_find_their_notion_entry_and_push_under_ai_summary() {
    let s = setup().await;
    s.sync().await;
    // The standup's page has a template's "AI Summary" heading.
    Mock::given(method("GET"))
        .and(path(format!("/v1/blocks/{STANDUP}/children")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "has_more": false, "next_cursor": null, "results": [
                { "object": "block", "id": "h0000000-0000-4000-8000-000000000001", "type": "heading_2",
                  "has_children": false, "heading_2": { "rich_text": [{ "plain_text": "AI Summary" }] } },
                { "object": "block", "id": "h0000000-0000-4000-8000-000000000002", "type": "paragraph",
                  "has_children": false, "paragraph": { "rich_text": [{ "plain_text": "Agenda" }] } }
            ]
        })))
        .mount(&s.notion)
        .await;
    Mock::given(method("PATCH"))
        .and(path(format!("/v1/blocks/{STANDUP}/children")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "has_more": false, "next_cursor": null, "results": []
        })))
        .mount(&s.notion)
        .await;
    let tomorrow = day(1);
    Mock::given(method("GET"))
        .and(path(format!("/v1/pages/{STANDUP}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(
            STANDUP,
            "Standup",
            json!({ "start": format!("{tomorrow}T10:00:00.000"), "end": format!("{tomorrow}T10:15:00.000"), "time_zone": "Europe/Amsterdam" }),
            "Meeting",
        )))
        .mount(&s.notion)
        .await;
    let watcher = s.token("watcher", &["inbox:add", "meetings:read"]);
    let me = s.token(
        "atrium-app",
        &[
            "inbox:review",
            "tasks:read",
            "meetings:read",
            "meetings:write:work",
        ],
    );
    let note = |id: &str, title: &str, at: chrono::DateTime<Utc>, summary: &str| {
        json!({ "idempotency_key": format!("openwhispr:{id}"), "note": {
            "note_id": id, "title": title, "started_at": utc_text(at), "minutes": 14,
            "summary": summary } })
    };

    // Recorded a minute into the standup: it finds the Notion entry.
    let (status, item) = s
        .call(
            "POST",
            "/v1/inbox",
            &watcher,
            Some(note("n1", "Daily sync", amsterdam(1, 10, 1), "- Ship it")),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{item}");
    let standup = meeting_ref(&SourceRef {
        container: s.cal.clone(),
        external_id: STANDUP.into(),
    });
    assert_eq!(item["note"]["meeting"], standup.as_str());
    assert_eq!(item["note"]["meeting_title"], "Standup");
    let id = item["id"].as_str().unwrap().to_owned();
    // The summary corrected in OpenWhispr follows until it is pushed.
    let (_, item) = s
        .call(
            "POST",
            "/v1/inbox",
            &watcher,
            Some(note(
                "n1",
                "Daily sync",
                amsterdam(1, 10, 1),
                "- Ship it on Friday",
            )),
        )
        .await;
    assert_eq!(item["id"], id.as_str());
    assert_eq!(item["note"]["summary"], "- Ship it on Friday");

    let (status, pushed) = s
        .call(
            "POST",
            &format!("/v1/inbox/{id}/push"),
            &me,
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{pushed}");
    assert!(pushed["steps"]["pushed_at"].is_string(), "{pushed}");
    assert_eq!(pushed["state"], "ready", "processing is still to do");
    let appended: Vec<Value> = s
        .notion
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| {
            r.method.as_str() == "PATCH" && r.url.path() == format!("/v1/blocks/{STANDUP}/children")
        })
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    assert_eq!(appended.len(), 1);
    assert_eq!(appended[0]["after"], "h0000000-0000-4000-8000-000000000001");
    assert_eq!(appended[0]["children"][0]["type"], "bulleted_list_item");
    assert_eq!(s.audited()["actor"], "atrium-app");
    // Pushed: later edits in OpenWhispr stay there.
    let (_, item) = s
        .call(
            "POST",
            "/v1/inbox",
            &watcher,
            Some(note("n1", "Daily sync", amsterdam(1, 10, 1), "- Changed")),
        )
        .await;
    assert_eq!(item["note"]["summary"], "- Ship it on Friday");

    // Processing: an agent's thread, the items it adds, then complete.
    let (status, p) = s
        .call(
            "POST",
            &format!("/v1/inbox/{id}/process"),
            &me,
            Some(json!({ "comment": "", "thread_id": "t1" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{p}");
    assert!(p["steps"]["processing_since"].is_string(), "{p}");
    assert_eq!(p["state"], "ready");
    let (status, _) = s
        .call(
            "POST",
            &format!("/v1/inbox/{id}/process"),
            &me,
            Some(json!({ "comment": "" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "already being processed");
    let agent = s.token("claude", &["inbox:add", "tasks:read"]);
    let (status, added) = s
        .call(
            "POST",
            "/v1/inbox",
            &agent,
            Some(
                json!({ "source": { "kind": "meeting", "note_id": "n1" }, "source_key": "note:n1",
                         "action": { "action": "create_event", "title": "Retro",
                                     "calendar": database_ref(&s.cal), "date": day(5) } }),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{added}");
    let (status, done) = s
        .call(
            "POST",
            &format!("/v1/inbox/{id}/complete"),
            &agent,
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["item"]["steps"]["made"], 1);
    assert_eq!(done["item"]["state"], "done", "pushed and processed");

    // Processed again, with another model: the done note comes back while
    // it runs, and given back it is done again.
    let again =
        |model: &str| json!({ "comment": "", "thread_id": format!("t-{model}"), "model": model });
    let (status, p) = s
        .call(
            "POST",
            &format!("/v1/inbox/{id}/process"),
            &me,
            Some(again("opus")),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{p}");
    assert_eq!(p["state"], "ready", "{p}");
    assert!(p["steps"]["processing_since"].is_string(), "{p}");
    assert_eq!(p["handoff"]["model"], "opus");
    let (status, back) = s
        .call(
            "POST",
            &format!("/v1/inbox/{id}/return"),
            &agent,
            Some(json!({ "reason": "No new actions" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{back}");
    assert_eq!(back["state"], "done", "{back}");
    assert_eq!(back["returned"], "No new actions");
    assert!(back["steps"]["processing_since"].is_null(), "{back}");
    // Only what the new run adds is counted.
    let (status, _) = s
        .call(
            "POST",
            &format!("/v1/inbox/{id}/process"),
            &me,
            Some(again("sonnet")),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    for title in ["Plan the retro", "Book a room"] {
        let (status, added) = s
            .call(
                "POST",
                "/v1/inbox",
                &agent,
                Some(
                    json!({ "source": { "kind": "meeting", "note_id": "n1" }, "source_key": "note:n1",
                             "action": { "action": "create_event", "title": title,
                                         "calendar": database_ref(&s.cal), "date": day(6) } }),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{added}");
    }
    let (status, done) = s
        .call(
            "POST",
            &format!("/v1/inbox/{id}/complete"),
            &agent,
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["item"]["steps"]["made"], 2);
    assert_eq!(done["item"]["state"], "done");
    assert!(done["item"]["returned"].is_null(), "{done}");

    // A meeting Notion doesn't have: Push asks where, then adds an entry.
    let (_, lone) = s
        .call(
            "POST",
            "/v1/inbox",
            &watcher,
            Some(note(
                "n2",
                "Call with the plumber",
                amsterdam(2, 7, 0),
                "Fix the tap",
            )),
        )
        .await;
    assert!(lone["note"]["meeting"].is_null(), "{lone}");
    let lone = lone["id"].as_str().unwrap().to_owned();
    let (status, r) = s
        .call(
            "POST",
            &format!("/v1/inbox/{lone}/push"),
            &me,
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{r}");
    let (status, r) = s
        .call(
            "POST",
            &format!("/v1/inbox/{lone}/push"),
            &me,
            Some(json!({ "create": { "calendar": database_ref(&s.shown) } })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "only Notion: {r}");
    let (status, r) = s
        .call(
            "POST",
            &format!("/v1/inbox/{lone}/push"),
            &me,
            Some(json!({ "create": { "calendar": database_ref(&s.cal), "kind": "meeting" } })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert!(r["steps"]["pushed_at"].is_string(), "{r}");
    assert_eq!(
        r["note"]["meeting_title"], "Design review",
        "the created entry"
    );
    let created: Vec<Value> = s
        .notion
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == "POST" && r.url.path() == "/v1/pages")
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    let sent = created.last().unwrap();
    assert_eq!(
        sent["properties"]["Name"]["title"][0]["text"]["content"],
        "Call with the plumber"
    );
    assert_eq!(sent["children"][0]["type"], "heading_2");
    assert_eq!(
        sent["properties"]["Date"]["date"]["start"],
        format!("{}T07:00:00", day(2))
    );
}

// ---- Series and connections (ADR 0039) ----

/// A small stateful Notion pages API: pages created, read, changed and
/// trashed, as Notion answers them.
#[derive(Clone, Default)]
struct FakePages {
    pages: Arc<std::sync::Mutex<std::collections::BTreeMap<String, Value>>>,
    next: Arc<std::sync::atomic::AtomicU64>,
}

/// A property value as written, as Notion reads it back.
fn readback(name: &str, v: &Value) -> Value {
    let (kind, body) = v.as_object().unwrap().iter().next().unwrap();
    let body = match kind.as_str() {
        "title" | "rich_text" => Value::Array(
            body.as_array()
                .unwrap()
                .iter()
                .map(|t| {
                    let text = t["text"]["content"].as_str().unwrap_or_default();
                    json!({ "type": "text", "plain_text": text, "text": { "content": text } })
                })
                .collect(),
        ),
        _ => body.clone(),
    };
    json!({ "id": name, "type": kind, kind: body })
}

impl FakePages {
    fn page(&self, id: &str) -> Value {
        self.pages.lock().unwrap()[id].clone()
    }

    fn put(&self, id: &str, page: Value) {
        self.pages.lock().unwrap().insert(id.to_owned(), page);
    }

    fn set(&self, id: &str, name: &str, written: Value) {
        let mut pages = self.pages.lock().unwrap();
        let p = pages.get_mut(id).unwrap();
        p["properties"][name] = readback(name, &written);
        p["last_edited_time"] = json!(utc_text(Utc::now()));
    }
}

impl wiremock::Respond for FakePages {
    fn respond(&self, req: &wiremock::Request) -> ResponseTemplate {
        let path = req.url.path().to_owned();
        let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let mut pages = self.pages.lock().unwrap();
        let now = utc_text(Utc::now());
        if req.method.as_str() == "POST" {
            let n = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let id = format!("c0000000-0000-4000-8000-{n:012}");
            let props: serde_json::Map<String, Value> = body["properties"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), readback(k, v)))
                .collect();
            let page = json!({
                "object": "page", "id": id, "created_time": now, "last_edited_time": now,
                "in_trash": false, "url": format!("https://www.notion.so/{}", id.replace('-', "")),
                "parent": { "type": "data_source_id", "data_source_id": body["parent"]["data_source_id"] },
                "properties": props,
            });
            pages.insert(id, page.clone());
            return ResponseTemplate::new(200).set_body_json(page);
        }
        let id = path.trim_start_matches("/v1/pages/").to_owned();
        let page = pages.entry(id.clone()).or_insert_with(|| {
            json!({
                "object": "page", "id": id, "created_time": now, "last_edited_time": now,
                "in_trash": false, "url": null,
                "parent": { "type": "data_source_id", "data_source_id": CAL }, "properties": {}
            })
        });
        if req.method.as_str() == "PATCH" {
            if let Some(t) = body.get("in_trash") {
                page["in_trash"] = t.clone();
            }
            for (k, v) in body["properties"].as_object().into_iter().flatten() {
                page["properties"][k] = readback(k, v);
            }
            page["last_edited_time"] = json!(now);
        }
        if page["in_trash"] == json!(true) && req.method.as_str() == "GET" {
            return ResponseTemplate::new(404)
                .set_body_json(json!({ "object": "error", "status": 404, "message": "gone" }));
        }
        ResponseTemplate::new(200).set_body_json(page.clone())
    }
}

async fn fake_pages(notion: &MockServer) -> FakePages {
    let fake = FakePages::default();
    Mock::given(path_regex(r"^/v1/pages(/[^/]+)?$"))
        .respond_with(fake.clone())
        .with_priority(1)
        .mount(notion)
        .await;
    fake
}

fn series_source() -> Value {
    json!({
        "object": "data_source", "id": SERIES, "title": [{ "plain_text": "Recurring events" }],
        "parent": { "type": "database_id", "database_id": "db000000-0000-4000-8000-000000000005" },
        "properties": {
            "Name": { "id": "title", "name": "Name", "type": "title", "title": {} },
            "When": { "id": "w", "name": "When", "type": "date", "date": {} },
            "Repeat": { "id": "r", "name": "Repeat", "type": "select", "select": { "options": [{ "name": "Weekly" }] } },
            "Until": { "id": "u", "name": "Until", "type": "date", "date": {} },
            "Type": { "id": "t", "name": "Type", "type": "select", "select": { "options": [{ "name": "Meeting" }] } },
            "Where": { "id": "x", "name": "Where", "type": "rich_text", "rich_text": {} },
            "Atrium": { "id": "a", "name": "Atrium", "type": "rich_text", "rich_text": {} }
        }
    })
}

fn series_row(title: &str) -> Value {
    series_row_at(title, "13:30", "14:30")
}

fn series_row_at(title: &str, start: &str, end: &str) -> Value {
    let text = |s: &str| json!([{ "plain_text": s, "text": { "content": s } }]);
    json!({
        "object": "page", "id": SERIES_ROW,
        "created_time": "2026-11-01T10:00:00.000Z", "last_edited_time": "2026-11-02T10:00:00.000Z",
        "in_trash": false, "url": null,
        "parent": { "type": "data_source_id", "data_source_id": SERIES },
        "properties": {
            "Name": { "id": "title", "type": "title", "title": text(title) },
            "When": { "id": "w", "type": "date", "date": {
                "start": format!("{}T{start}:00.000", day(1)), "end": format!("{}T{end}:00.000", day(1)),
                "time_zone": "Europe/Amsterdam" } },
            "Repeat": { "id": "r", "type": "select", "select": { "name": "Weekly" } },
            "Until": { "id": "u", "type": "date", "date": { "start": day(15) } },
            "Type": { "id": "t", "type": "select", "select": { "name": "Meeting" } },
            "Where": { "id": "x", "type": "rich_text", "rich_text": text("Room 1") },
            "Atrium": { "id": "a", "type": "rich_text", "rich_text": [] }
        }
    })
}

async fn serve_rows(notion: &MockServer, ds: &str, rows: Vec<Value>, priority: u8) {
    Mock::given(method("POST"))
        .and(path(format!("/v1/data_sources/{ds}/query")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "results": rows, "next_cursor": null, "has_more": false
        })))
        .with_priority(priority)
        .mount(notion)
        .await;
}

fn calendars_yaml() -> String {
    format!(
        "calendars:\n  series: [{{ database: notion:work/{SERIES}, calendar: notion:work/{CAL} }}]\n  \
         connections: [{{ database: notion:work/{CONN}, calendars: [notion:work/{CAL}], google: personal }}]\n  \
         feeds: {{ bind: '127.0.0.1:7499', public_url: 'https://hub.example.ts.net' }}\n"
    )
}

/// Every page created in the calendar, oldest first.
async fn created(s: &Setup) -> Vec<Value> {
    s.notion
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == "POST" && r.url.path() == "/v1/pages")
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect()
}

async fn patches(s: &Setup, page: &str) -> Vec<Value> {
    s.notion
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == "PATCH" && r.url.path() == format!("/v1/pages/{page}"))
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect()
}

#[tokio::test]
async fn a_series_makes_its_occurrences_and_keeps_hand_changes() {
    let s = setup_with(&calendars_yaml()).await;
    let fake = fake_pages(&s.notion).await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/data_sources/{SERIES}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(series_source()))
        .mount(&s.notion)
        .await;
    serve_rows(&s.notion, SERIES, vec![series_row("Tech sync")], 9).await;
    s.sync().await;
    let cals = &s.api.calendars;

    // Weekly from tomorrow until two weeks later: three occurrences.
    let r = cals.plan_series(Utc::now()).await;
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!((r.series, r.creates, r.updates, r.drops), (1, 3, 0, 0));
    cals.flush_all().await;
    let made = created(&s).await;
    assert_eq!(made.len(), 3);
    let first = &made[0]["properties"];
    assert_eq!(first["Name"]["title"][0]["text"]["content"], "Tech sync");
    assert_eq!(
        first["Date"]["date"]["start"],
        format!("{}T13:30:00", day(1))
    );
    assert_eq!(first["Date"]["date"]["time_zone"], "Europe/Amsterdam");
    assert_eq!(first["Type"]["select"]["name"], "Meeting");
    assert_eq!(first["Where"]["rich_text"][0]["text"]["content"], "Room 1");
    assert_eq!(first["Series"]["relation"][0]["id"], SERIES_ROW);
    assert_eq!(
        made[2]["properties"]["Date"]["date"]["start"],
        format!("{}T13:30:00", day(15))
    );
    // The entries are cached and know their series.
    let (list, _) = cals
        .cache()
        .query(&MeetingFilter {
            accounts: vec!["work".into()],
            text: Some("tech sync".into()),
            ..MeetingFilter::default()
        })
        .unwrap();
    assert_eq!(list.len(), 3);
    assert_eq!(
        list[0].series.as_deref(),
        Some(format!("notion:work:{SERIES}:{SERIES_ROW}").as_str())
    );
    let status = &patches(&s, SERIES_ROW).await[0]["properties"]["Atrium"]["rich_text"][0]["text"]
        ["content"];
    assert!(
        status
            .as_str()
            .unwrap()
            .starts_with("✓ Repeats every week on"),
        "{status}"
    );

    // Nothing changed: nothing queued.
    let r = cals.plan_series(Utc::now()).await;
    assert_eq!(r.queued(), 0, "{r:?}");

    // Someone moves the second one by hand; the series is renamed.
    let ids: Vec<String> = list.iter().map(|e| e.source.external_id.clone()).collect();
    fake.set(
        &ids[1],
        "Date",
        json!({ "date": { "start": format!("{}T14:00:00", day(8)), "end": format!("{}T15:00:00", day(8)), "time_zone": "Europe/Amsterdam" } }),
    );
    serve_rows(&s.notion, SERIES, vec![series_row("Tech weekly")], 8).await;
    let r = cals.plan_series(Utc::now()).await;
    assert_eq!(r.updates, 3);
    cals.flush_all().await;
    let moved = fake.page(&ids[1]);
    assert_eq!(
        moved["properties"]["Name"]["title"][0]["plain_text"],
        "Tech weekly"
    );
    assert_eq!(
        moved["properties"]["Date"]["date"]["start"],
        format!("{}T14:00:00", day(8)),
        "the hand change stays"
    );
    for p in patches(&s, &ids[1]).await {
        assert!(p["properties"].get("Date").is_none(), "{p}");
    }
    assert_eq!(cals.plan_series(Utc::now()).await.queued(), 0);

    // The series moves to 13:00: the moved one keeps 14:00, and is not
    // planned again on every pass.
    let at = |title: &str| vec![series_row_at(title, "13:00", "14:00")];
    serve_rows(&s.notion, SERIES, at("Tech weekly"), 7).await;
    assert_eq!(cals.plan_series(Utc::now()).await.updates, 3);
    cals.flush_all().await;
    let start = |id: &str| fake.page(id)["properties"]["Date"]["date"]["start"].clone();
    assert_eq!(start(&ids[0]), format!("{}T13:00:00", day(1)));
    assert_eq!(start(&ids[1]), format!("{}T14:00:00", day(8)));
    assert_eq!(cals.plan_series(Utc::now()).await.queued(), 0);
    // A title changed back and forth: every change is written, none waits.
    let title = |id: &str| fake.page(id)["properties"]["Name"]["title"][0]["plain_text"].clone();
    serve_rows(&s.notion, SERIES, at("Tech sync"), 6).await;
    assert_eq!(cals.plan_series(Utc::now()).await.updates, 3);
    cals.flush_all().await;
    assert_eq!(title(&ids[0]), "Tech sync");
    serve_rows(&s.notion, SERIES, at("Tech weekly"), 5).await;
    assert_eq!(cals.plan_series(Utc::now()).await.updates, 3);
    cals.flush_all().await;
    assert_eq!(title(&ids[0]), "Tech weekly");
    assert_eq!(cals.plan_series(Utc::now()).await.queued(), 0);

    // Someone trashes the third: it stays removed.
    let mut gone = fake.page(&ids[2]);
    gone["in_trash"] = true.into();
    fake.put(&ids[2], gone);
    cals.cache()
        .remove(&SourceRef {
            container: s.cal.clone(),
            external_id: ids[2].clone(),
        })
        .unwrap();
    let r = cals.plan_series(Utc::now()).await;
    assert_eq!((r.removed, r.creates), (1, 0));
    assert_eq!(cals.plan_series(Utc::now()).await.queued(), 0);
    let info = &cals.series_infos()[0];
    assert_eq!((info.upcoming, info.removed), (2, 1));
    assert_eq!(
        info.rule.as_deref(),
        Some(format!("FREQ=WEEKLY;UNTIL={}", day(15).replace('-', "")).as_str())
    );

    // The series row is deleted: the untouched occurrence goes to the
    // trash, the one moved by hand stays.
    serve_rows(&s.notion, SERIES, vec![], 1).await;
    let r = cals.plan_series(Utc::now()).await;
    assert_eq!(r.drops, 2);
    cals.flush_all().await;
    assert_eq!(fake.page(&ids[0])["in_trash"], true);
    assert_eq!(fake.page(&ids[1])["in_trash"], false);
    assert_eq!(cals.plan_series(Utc::now()).await.queued(), 0);
}

fn connections_source() -> Value {
    json!({
        "object": "data_source", "id": CONN, "title": [{ "plain_text": "Calendar connections" }],
        "parent": { "type": "database_id", "database_id": "db000000-0000-4000-8000-000000000006" },
        "properties": {
            "Name": { "id": "title", "name": "Name", "type": "title", "title": {} },
            "Person": { "id": "p", "name": "Person", "type": "people", "people": {} },
            "Provider": { "id": "v", "name": "Provider", "type": "select", "select": { "options": [{ "name": "Google" }, { "name": "Link" }] } },
            "Calendar": { "id": "c", "name": "Calendar", "type": "rich_text", "rich_text": {} },
            "Projects": { "id": "j", "name": "Projects", "type": "multi_select", "multi_select": { "options": [{ "name": "VOPUS" }] } },
            "Access": { "id": "x", "name": "Access", "type": "select", "select": { "options": [{ "name": "Read only" }, { "name": "Read and write" }] } },
            "Link": { "id": "l", "name": "Link", "type": "url", "url": {} },
            "Atrium": { "id": "a", "name": "Atrium", "type": "rich_text", "rich_text": {} }
        }
    })
}

fn connection_row(id: &str, name: &str, provider: &str, calendar: &str, access: &str) -> Value {
    let text = |s: &str| json!([{ "plain_text": s, "text": { "content": s } }]);
    json!({
        "object": "page", "id": id,
        "created_time": "2026-11-01T10:00:00.000Z", "last_edited_time": "2026-11-02T10:00:00.000Z",
        "in_trash": false, "url": null,
        "parent": { "type": "data_source_id", "data_source_id": CONN },
        "properties": {
            "Name": { "id": "title", "type": "title", "title": text(name) },
            "Person": { "id": "p", "type": "people", "people": [{ "object": "user", "id": ANTON_USER }] },
            "Provider": { "id": "v", "type": "select", "select": { "name": provider } },
            "Calendar": { "id": "c", "type": "rich_text", "rich_text": text(calendar) },
            "Projects": { "id": "j", "type": "multi_select", "multi_select": [{ "name": "VOPUS" }] },
            "Access": { "id": "x", "type": "select", "select": { "name": access } },
            "Link": { "id": "l", "type": "url", "url": null },
            "Atrium": { "id": "a", "type": "rich_text", "rich_text": [] }
        }
    })
}

#[tokio::test]
async fn connections_from_notion_fill_calendars_feeds_and_take_edits_back() {
    let s = setup_with(&calendars_yaml()).await;
    let fake = fake_pages(&s.notion).await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/data_sources/{CONN}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(connections_source()))
        .mount(&s.notion)
        .await;
    serve_rows(
        &s.notion,
        CONN,
        vec![
            connection_row(ROW_GOOGLE, "Zak's TRL", "Google", ZAK, "Read and write"),
            connection_row(ROW_LINK, "Outlook", "Link", "", "Read only"),
        ],
        3,
    )
    .await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/data_sources/{SERIES}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(series_source()))
        .mount(&s.notion)
        .await;
    serve_rows(&s.notion, SERIES, vec![], 3).await;
    Mock::given(method("GET"))
        .and(path(format!("/calendar/v3/calendars/{ZAK}/events")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "accessRole": "writer", "items": [] })),
        )
        .mount(&s.google)
        .await;
    s.sync().await;
    let cals = &s.api.calendars;
    assert!(cals.refresh_connections().await.is_empty());
    assert_eq!(cals.connections().len(), 3, "config, Google and link");

    // The standup (a VOPUS meeting) goes to the projection and to Zak.
    let r = cals.project(true, false).await.unwrap();
    assert_eq!((r.upserts, r.deletes), (2, 0));
    cals.flush_all().await;
    let sent = s
        .google_calls("POST", &format!("/calendar/v3/calendars/{ZAK}/events"))
        .await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["summary"], "Standup");
    assert_eq!(
        sent[0]["extendedProperties"]["private"]["atrium_connection"],
        ROW_GOOGLE
    );
    assert!(
        sent[0]["description"]
            .as_str()
            .unwrap()
            .contains("reach Notion")
    );
    let zak_id = sent[0]["id"].as_str().unwrap().to_owned();
    assert_ne!(
        zak_id,
        s.google_calls("POST", &format!("/calendar/v3/calendars/{TARGET}/events"))
            .await[0]["id"]
    );

    // Each row says what it does; the link row gets its link.
    let text = |p: &Value, k: &str| {
        p["properties"][k]["rich_text"][0]["text"]["content"]
            .as_str()
            .map(str::to_owned)
    };
    let google_status = text(&patches(&s, ROW_GOOGLE).await[0], "Atrium").unwrap();
    assert!(
        google_status.starts_with("✓ Sends meetings of VOPUS"),
        "{google_status}"
    );
    assert!(google_status.contains("atrium@p.iam.gserviceaccount.com"));
    let link_patch = patches(&s, ROW_LINK).await[0].clone();
    let link = link_patch["properties"]["Link"]["url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        link.starts_with("https://hub.example.ts.net/ics/") && link.ends_with(".ics"),
        "{link}"
    );
    let _ = fake;
    // Only the token's hash is kept.
    let token = link
        .rsplit('/')
        .next()
        .unwrap()
        .trim_end_matches(".ics")
        .to_owned();
    assert!(token.len() >= 32);
    let kept: Vec<String> =
        s.db.conn()
            .unwrap()
            .prepare("SELECT token_hash FROM connection_feeds")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
    assert_eq!(kept, [crate::meetings::secret_hash(&token)]);
    let outbox = s.db.conn().unwrap().query_row(
        "SELECT count(*) FROM outbox WHERE payload LIKE ?1",
        [format!("%{token}%")],
        |r| r.get::<_, i64>(0),
    );
    assert_eq!(outbox.unwrap(), 0, "the token never reaches the outbox");

    // The feed serves the meeting, not the holiday; other tokens are 404.
    let router = feeds::router(s.api.calendars.clone(), 3, true);
    let feed =
        |uri: String| {
            let router = router.clone();
            async move {
                let mut req = Request::builder().uri(uri).body(Body::empty()).unwrap();
                req.extensions_mut().insert(axum::extract::ConnectInfo(
                    std::net::SocketAddr::from(([203, 0, 113, 7], 5555)),
                ));
                let res = router.oneshot(req).await.unwrap();
                assert_eq!(res.headers()["x-content-type-options"], "nosniff");
                assert!(res.headers().contains_key("strict-transport-security"));
                let status = res.status();
                let bytes = res.into_body().collect().await.unwrap().to_bytes();
                (status, String::from_utf8(bytes.to_vec()).unwrap())
            }
        };
    let token_path = link
        .trim_start_matches("https://hub.example.ts.net")
        .to_owned();
    let (status, ics) = feed(token_path).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        ics.contains("SUMMARY:Standup\r\n") && !ics.contains("Holiday"),
        "{ics}"
    );
    assert_eq!(
        feed("/ics/nopenopenopenopenopenope.ics".into()).await.0,
        StatusCode::NOT_FOUND
    );
    // Nothing else is served; the fourth request in a minute from one
    // address is refused.
    assert_eq!(feed("/v1/meetings".into()).await.0, StatusCode::NOT_FOUND);
    assert_eq!(
        feed("/v1/meetings".into()).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );

    // Two-way: the first look marks the start; then Zak moves the standup
    // and makes a new event.
    assert_eq!(cals.inbound(Utc::now()).await.unwrap(), 0);
    let tomorrow = day(1);
    let now = utc_text(Utc::now() + TimeDelta::seconds(5));
    Mock::given(method("GET"))
        .and(path(format!("/calendar/v3/calendars/{ZAK}/events")))
        .and(wiremock::matchers::query_param_contains("updatedMin", "T"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "items": [
            { "id": zak_id, "summary": "Standup (moved)", "updated": now, "created": "2026-01-01T00:00:00Z",
              "start": { "dateTime": utc_text(amsterdam(1, 11, 0)) }, "end": { "dateTime": utc_text(amsterdam(1, 11, 15)) },
              "extendedProperties": { "private": { "atrium": "1", "atrium_connection": ROW_GOOGLE } } },
            { "id": "zaks-own", "summary": "Design chat", "updated": now, "created": now,
              "start": { "dateTime": format!("{tomorrow}T15:00:00Z") }, "end": { "dateTime": format!("{tomorrow}T15:30:00Z") } }
        ] })))
        .with_priority(2)
        .mount(&s.google)
        .await;
    assert_eq!(cals.inbound(Utc::now()).await.unwrap(), 2);
    cals.flush_all().await;
    let edit = patches(&s, STANDUP).await;
    assert_eq!(
        edit[0]["properties"]["Name"]["title"][0]["text"]["content"],
        "Standup (moved)"
    );
    assert_eq!(
        edit[0]["properties"]["Date"]["date"]["start"],
        format!("{tomorrow}T11:00:00")
    );
    let audit = s.db.recent_audit(5).unwrap();
    assert!(audit.iter().any(|a| {
        a.detail
            .as_ref()
            .is_some_and(|d| d["actor"] == format!("connection:{ROW_GOOGLE}"))
    }));
    let new_entry = created(&s)
        .await
        .into_iter()
        .find(|p| p["properties"]["Name"]["title"][0]["text"]["content"] == "Design chat")
        .unwrap();
    assert_eq!(new_entry["parent"]["data_source_id"], CAL);
    // The new entry is sent back to Zak's own event, not as a copy: as a
    // patch, which keeps what Atrium does not send, and without `source`,
    // which only the event's creator may set.
    Mock::given(method("PATCH"))
        .and(path(format!(
            "/calendar/v3/calendars/{ZAK}/events/zaks-own"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "zaks-own" })))
        .mount(&s.google)
        .await;
    cals.project(false, false).await.unwrap();
    cals.flush_all().await;
    let own = s
        .google_calls(
            "PATCH",
            &format!("/calendar/v3/calendars/{ZAK}/events/zaks-own"),
        )
        .await;
    assert_eq!(own.len(), 1);
    assert_eq!(own[0]["summary"], "Design chat");
    assert!(own[0].get("source").is_none(), "{}", own[0]);
    assert!(
        s.google_calls(
            "PUT",
            &format!("/calendar/v3/calendars/{ZAK}/events/zaks-own")
        )
        .await
        .is_empty(),
        "never replaced whole"
    );
    let adopted = cals
        .cache()
        .items(Some(ROW_GOOGLE))
        .unwrap()
        .into_iter()
        .find(|r| r.target_id == "zaks-own")
        .unwrap();
    assert_eq!(adopted.state, crate::meetings::ItemState::Sent);

    // Zak deletes the standup in his calendar: it leaves his calendar only.
    Mock::given(method("GET"))
        .and(path(format!("/calendar/v3/calendars/{ZAK}/events")))
        .and(wiremock::matchers::query_param_contains("updatedMin", "T"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "items": [
            { "id": zak_id, "status": "cancelled", "updated": utc_text(Utc::now() + TimeDelta::seconds(9)) }
        ] })))
        .with_priority(1)
        .mount(&s.google)
        .await;
    // The standup's edit landed (the item was sent again) before the delete.
    for r in cals.cache().items(Some(ROW_GOOGLE)).unwrap() {
        let mut r = r;
        r.state = crate::meetings::ItemState::Sent;
        cals.cache().put_item(&r).unwrap();
    }
    cals.inbound(Utc::now()).await.unwrap();
    let standup = format!("notion:work:{CAL}:{STANDUP}");
    let item = cals
        .cache()
        .items(Some(ROW_GOOGLE))
        .unwrap()
        .into_iter()
        .find(|r| r.source == standup)
        .unwrap();
    assert_eq!(item.state, crate::meetings::ItemState::Excluded);
    let r = cals.project(false, false).await.unwrap();
    assert_eq!(r.upserts, 0, "never sent to Zak again");
    let infos = cals.connection_infos().unwrap();
    let zak = infos.iter().find(|c| c.name == "Zak's TRL").unwrap();
    assert_eq!(
        (zak.excluded, zak.two_way, zak.provider.as_str()),
        (1, true, "google")
    );

    // A failed write shows on the row; once it goes through, the row says
    // again what it said before, once.
    let statuses = || async {
        patches(&s, ROW_GOOGLE)
            .await
            .iter()
            .filter_map(|p| text(p, "Atrium"))
            .collect::<Vec<_>>()
    };
    let before = statuses().await.len();
    let ok = statuses().await.last().unwrap().clone();
    assert!(ok.starts_with('✓'), "{ok}");
    let mut own = cals
        .cache()
        .items(Some(ROW_GOOGLE))
        .unwrap()
        .into_iter()
        .find(|r| r.target_id == "zaks-own")
        .unwrap();
    // An event Google refuses is named with Google's reason; a calendar
    // Atrium may not change asks for sharing.
    let fail = |error: &str| {
        let mut r = own.clone();
        r.state = crate::meetings::ItemState::Failed;
        r.error = Some(error.into());
        cals.cache().put_item(&r).unwrap();
    };
    fail("google API 403: The operation can only be performed by the creator of the event.");
    cals.project(false, false).await.unwrap();
    cals.flush_all().await;
    fail("google API 403: You need to have writer access to this calendar.");
    cals.project(false, false).await.unwrap();
    cals.flush_all().await;
    own.state = crate::meetings::ItemState::Sent;
    own.error = None;
    cals.cache().put_item(&own).unwrap();
    for _ in 0..2 {
        cals.project(false, false).await.unwrap();
        cals.flush_all().await;
    }
    let after = statuses().await;
    assert_eq!(after.len(), before + 3, "{after:#?}");
    assert_eq!(
        after[before],
        "⚠ Could not update \"Design chat\" in this calendar: The operation can only be performed by the creator of the event."
    );
    assert_eq!(
        after[before + 1],
        format!(
            "⚠ Atrium cannot write to {ZAK}. Share it with atrium@p.iam.gserviceaccount.com and give it \"Make changes to events\"."
        )
    );
    assert_eq!(after[before + 2], ok);
}

#[tokio::test]
async fn meeting_bodies_read_and_take_agenda_points() {
    let s = setup().await;
    s.sync().await;
    let block = |id: &str, kind: &str, text: &str| {
        json!({ "object": "block", "id": id, "type": kind, "has_children": false,
                kind: { "rich_text": if text.is_empty() { json!([]) } else {
                    json!([{ "type": "text", "plain_text": text, "text": { "content": text },
                             "annotations": {} }]) } } })
    };
    // The standup's page: an agenda with one point, a spacing line, then
    // the summary of an earlier meeting.
    Mock::given(method("GET"))
        .and(path(format!("/v1/blocks/{STANDUP}/children")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "has_more": false, "next_cursor": null, "results": [
                block("b0000000-0000-4000-8000-000000000001", "heading_2", "Agenda:"),
                block("b0000000-0000-4000-8000-000000000002", "bulleted_list_item", "Budget"),
                block("b0000000-0000-4000-8000-000000000003", "paragraph", ""),
                block("b0000000-0000-4000-8000-000000000004", "heading_2", "AI Summary"),
                block("b0000000-0000-4000-8000-000000000005", "paragraph", "We met.")
            ]
        })))
        .mount(&s.notion)
        .await;
    Mock::given(method("PATCH"))
        .and(path(format!("/v1/blocks/{STANDUP}/children")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list", "has_more": false, "next_cursor": null, "results": []
        })))
        .mount(&s.notion)
        .await;
    let tomorrow = day(1);
    Mock::given(method("GET"))
        .and(path(format!("/v1/pages/{STANDUP}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(
            STANDUP,
            "Standup",
            json!({ "start": format!("{tomorrow}T10:00:00.000"), "end": format!("{tomorrow}T10:15:00.000"), "time_zone": "Europe/Amsterdam" }),
            "Meeting",
        )))
        .mount(&s.notion)
        .await;
    let standup = meeting_ref(&SourceRef {
        container: s.cal.clone(),
        external_id: STANDUP.into(),
    });
    let dentist = meeting_ref(&SourceRef {
        container: s.shown.clone(),
        external_id: "dentist".into(),
    });
    let reader = s.token("reader", &["meetings:read:work"]);
    let bot = s.token(
        "discord-work",
        &["meetings:read:work", "meetings:write:work"],
    );
    let tasks_only = s.token("tasks", &["tasks:read"]);
    let mine = s.token("me", &["meetings:read", "meetings:write"]);

    // Read: Markdown, editable, a version; scoped like meetings.get.
    let (status, body) = s
        .call(
            "GET",
            &format!("/v1/meetings/{standup}/body"),
            &reader,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ref"], standup.as_str());
    assert_eq!(
        body["markdown"],
        "## Agenda:\n\n- Budget\n\n## AI Summary\n\nWe met.\n"
    );
    assert_eq!(body["editable"], true);
    assert!(!body["version"].as_str().unwrap().is_empty());
    let (status, _) = s
        .call(
            "GET",
            &format!("/v1/meetings/{standup}/body"),
            &tasks_only,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let personal_only = s.token("personal", &["meetings:read:personal"]);
    let (status, _) = s
        .call(
            "GET",
            &format!("/v1/meetings/{standup}/body"),
            &personal_only,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "another account's entry");
    // Google entries have no page body.
    let (status, e) = s
        .call("GET", &format!("/v1/meetings/{dentist}/body"), &mine, None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{e}");
    assert!(e["error"].as_str().unwrap().contains("page body"), "{e}");

    let appends = || async {
        s.notion
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| {
                r.method.as_str() == "PATCH"
                    && r.url.path() == format!("/v1/blocks/{STANDUP}/children")
            })
            .map(|r| serde_json::from_slice::<Value>(&r.body).unwrap())
            .collect::<Vec<_>>()
    };

    // An agenda point goes at the end of the Agenda section, above the
    // spacing line and the summary.
    let (status, w) = s
        .call(
            "PATCH",
            &format!("/v1/meetings/{standup}"),
            &bot,
            Some(json!({ "append_body": "- Discord: add to meeting", "append_under": "agenda" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{w}");
    assert_eq!(w["status"], "sent", "{w}");
    assert_eq!(w["meeting"]["title"], "Standup");
    let sent = appends().await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["after"], "b0000000-0000-4000-8000-000000000002");
    assert_eq!(sent[0]["children"][0]["type"], "bulleted_list_item");
    let audit = s.audited();
    assert_eq!(audit["actor"], "discord-work");
    // A point already on the agenda is not added again.
    let (status, w) = s
        .call(
            "PATCH",
            &format!("/v1/meetings/{standup}"),
            &bot,
            Some(json!({ "append_body": "- Budget", "append_under": "Agenda" })),
        )
        .await;
    assert_eq!(
        (status, w["status"].as_str()),
        (StatusCode::OK, Some("sent"))
    );
    assert_eq!(appends().await.len(), 1);
    // No such heading: it is made at the end, with the text under it.
    let (status, _) = s
        .call(
            "PATCH",
            &format!("/v1/meetings/{standup}"),
            &bot,
            Some(json!({ "append_body": "- Ship", "append_under": "Decisions" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let sent = appends().await;
    assert_eq!(sent.len(), 2);
    assert!(sent[1].get("after").is_none(), "{}", sent[1]);
    assert_eq!(sent[1]["children"][0]["type"], "heading_2");
    assert_eq!(sent[1]["children"][1]["type"], "bulleted_list_item");
    // A plain append goes at the end.
    let (status, _) = s
        .call(
            "PATCH",
            &format!("/v1/meetings/{standup}"),
            &bot,
            Some(json!({ "append_body": "A note." })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let sent = appends().await;
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[2]["children"][0]["type"], "paragraph");

    // Refused before anything is queued.
    for (token, r, req) in [
        (&reader, &standup, json!({ "append_body": "- x" })),
        (&mine, &dentist, json!({ "append_body": "- x" })),
        (&bot, &standup, json!({ "body": "x", "append_body": "y" })),
        (&bot, &standup, json!({ "append_under": "Agenda" })),
        (&bot, &standup, json!({ "append_body": "  " })),
        (&bot, &standup, json!({ "body_version": "v1" })),
        (
            &bot,
            &standup,
            json!({ "append_body": "- x", "append_under": " " }),
        ),
    ] {
        let (status, e) = s
            .call(
                "PATCH",
                &format!("/v1/meetings/{r}"),
                token,
                Some(req.clone()),
            )
            .await;
        assert!(
            status == StatusCode::BAD_REQUEST || status == StatusCode::FORBIDDEN,
            "{req}: {status} {e}"
        );
    }
    assert_eq!(appends().await.len(), 3);
}
