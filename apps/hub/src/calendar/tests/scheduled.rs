//! Poll the real connectors against changing upstream snapshots. Use explicit
//! pass times for the intervals, and the background loop for announcements.
use super::*;
use chrono::SubsecRound;
use wiremock::matchers::query_param;

fn start() -> DateTime<Utc> {
    "2026-11-02T10:00:00Z".parse().unwrap()
}

fn ok(body: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

fn notion_query() -> wiremock::MockBuilder {
    Mock::given(method("POST")).and(path(format!("/v1/data_sources/{CAL}/query")))
}

fn google_list() -> wiremock::MockBuilder {
    Mock::given(method("GET")).and(path(format!("/calendar/v3/calendars/{SHOWN}/events")))
}

/// Check the entire ordered result twice, including stable source ids.
async fn entries(s: &Setup, token: &str, cal: &ContainerRef, expected: &[(&str, &str, &str)]) {
    let uri = format!(
        "/v1/meetings?from=2026-11-02&to=2026-11-09&account={}",
        cal.account
    );
    let expected: Vec<_> = expected
        .iter()
        .map(|(id, title, day)| json!([format!("{}:{id}", database_ref(cal)), title, day]))
        .collect();
    for _ in 0..2 {
        let (status, list) = s.call("GET", &uri, token, None).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        let got: Vec<_> = list["meetings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| json!([m["ref"], m["title"], m["start_date"]]))
            .collect();
        assert_eq!(got, expected);
    }
}

#[tokio::test]
async fn notion_overlap_date_removal_and_hourly_reconciliation() {
    let s = setup().await;
    let token = s.token("reader", &["meetings:read"]);
    let cals = &s.api.calendars;
    let first = page(STANDUP, "First", json!({"start":"2026-11-03"}), "Meeting");
    let other = page(HOLIDAY, "Other", json!({"start":"2026-11-06"}), "Holiday");
    serve_rows(&s.notion, CAL, vec![first, other], 4).await;
    let now = start();
    let tick = TimeDelta::from_std(SYNC_INTERVAL).unwrap();
    let r = cals.sync_notion(now).await;
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    let unchanged = (HOLIDAY, "Other", "2026-11-06");
    entries(
        &s,
        &token,
        &s.cal,
        &[(STANDUP, "First", "2026-11-03"), unchanged],
    )
    .await;

    // Same edit timestamp on two pages. Replaying both must be a no-op,
    // and an entry missing from the delta must survive.
    let mut moved = page(STANDUP, "Moved", json!({"start":"2026-11-04"}), "Meeting");
    let mut new = page(NEW, "New", json!({"start":"2026-11-05"}), "Meeting");
    for p in [&mut moved, &mut new] {
        p["last_edited_time"] = json!(meetings::ts(now + tick));
    }
    let delta = notion_query()
        .and(body_partial_json(
            json!({"filter":{"timestamp":"last_edited_time"}}),
        ))
        .respond_with(ok(json!({"results":[moved, new]})))
        .with_priority(2)
        .expect(2)
        .mount_as_scoped(&s.notion)
        .await;
    let updated = (STANDUP, "Moved", "2026-11-04");
    for i in 1..=2 {
        let r = cals.sync_notion(now + tick * i).await;
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.changed.len(), usize::from(i == 1));
        entries(
            &s,
            &token,
            &s.cal,
            &[updated, (NEW, "New", "2026-11-05"), unchanged],
        )
        .await;
    }
    drop(delta);

    new["last_edited_time"] = json!(meetings::ts(now + tick * 3));
    new["properties"]["Date"]["date"] = Value::Null;
    notion_query()
        .and(body_partial_json(
            json!({"filter":{"last_edited_time":{"on_or_after":meetings::ts(now)}}}),
        ))
        .respond_with(ok(json!({"results":[new]})))
        .with_priority(1)
        .expect(1)
        .mount(&s.notion)
        .await;
    let r = cals.sync_notion(now + tick * 3).await;
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    entries(&s, &token, &s.cal, &[updated, unchanged]).await;

    // Only the unfiltered hourly pass discovers a silently deleted page.
    notion_query()
        .and(|r: &wiremock::Request| r.body_json::<Value>().unwrap().get("filter").is_none())
        .respond_with(ok(json!({"results": [moved]})))
        .with_priority(3)
        .expect(1)
        .mount(&s.notion)
        .await;
    let r = cals.sync_notion(now + FULL_RESYNC).await;
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(r.changed, std::slice::from_ref(&s.cal));
    entries(&s, &token, &s.cal, &[updated]).await;
}

#[tokio::test]
async fn loop_announces_partial_notion_changes_and_still_polls_google() {
    let s = setup().await;
    let token = s.token("reader", &["meetings:read"]);
    let cals = &s.api.calendars;
    let other = page(HOLIDAY, "Other", json!({"start":"2026-11-06"}), "Holiday");
    let old = Utc::now() - FULL_RESYNC - TimeDelta::minutes(1);
    serve_rows(&s.notion, CAL, vec![other.clone()], 4).await;
    assert!(cals.sync_notion(old).await.errors.is_empty());

    let new = page(NEW, "New", json!({"start":"2026-11-05"}), "Meeting");
    notion_query()
        .and(body_partial_json(json!({"start_cursor":"page2"})))
        .respond_with(ResponseTemplate::new(403))
        .with_priority(1)
        .expect(1)
        .mount(&s.notion)
        .await;
    notion_query()
        .respond_with(ok(
            json!({"results":[new],"has_more":true,"next_cursor":"page2"}),
        ))
        .with_priority(2)
        .up_to_n_times(1)
        .expect(1)
        .mount(&s.notion)
        .await;

    // Stop the loop after its first two source notifications.
    let mut events = s.api.events.subscribe();
    tokio::select! {
        () = cals.clone().run() => panic!("calendar loop exited"),
        () = tokio::time::sleep(Duration::from_secs(10)) => panic!("missing calendar change"),
        () = async {
            for c in [&s.cal, &s.shown] {
                let event = events.next().await.unwrap();
                assert!(matches!(&event, HubEvent::MeetingsChanged { calendar, meeting: None, .. }
                    if *calendar == database_ref(c)), "{event:?}");
            }
        } => {}
    }
    let state = cals.cache().state(&s.cal).unwrap().unwrap();
    assert!(state.last_error.is_some());
    assert_eq!(state.last_full_sync_at, Some(old.trunc_subsecs(3)));
    let both = [(NEW, "New", "2026-11-05"), (HOLIDAY, "Other", "2026-11-06")];
    entries(&s, &token, &s.cal, &both).await;

    // The failed full pass must not sweep unseen rows. A successful replay
    // has nothing left to announce, even though it clears the error.
    serve_rows(&s.notion, CAL, vec![new, other], 3).await;
    let retry = state.last_error_at.unwrap() + TimeDelta::minutes(1);
    let r = cals.sync_notion(retry).await;
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert!(r.changed.is_empty());
    let state = cals.cache().state(&s.cal).unwrap().unwrap();
    assert!(state.last_error.is_none());
    assert_eq!(state.last_full_sync_at, Some(retry));
    entries(&s, &token, &s.cal, &both).await;
}

fn google_event(id: &str, title: &str, date: &str) -> Value {
    json!({
        "id": id, "summary": title, "updated": meetings::ts(start()),
        "start": {"dateTime": format!("{date}T10:00:00Z")},
        "end": {"dateTime": format!("{date}T11:00:00Z")}
    })
}

#[tokio::test]
async fn google_replaces_the_window_only_after_every_page_succeeds() {
    let s = setup().await;
    let token = s.token("reader", &["meetings:read"]);
    let cals = &s.api.calendars;
    let now = start();
    let first = google_event("first", "First", "2026-11-03");
    let other = google_event("other", "Other", "2026-11-06");
    google_list()
        .and(query_param("singleEvents", "true"))
        .and(query_param("timeMin", (now - GOOGLE_PAST).to_rfc3339()))
        .and(query_param("timeMax", (now + GOOGLE_FUTURE).to_rfc3339()))
        .respond_with(ok(json!({"items":[first,other]})))
        .with_priority(1)
        .expect(1)
        .mount(&s.google)
        .await;
    let r = cals.sync_google(now).await;
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    let initial = [
        ("first", "First", "2026-11-03"),
        ("other", "Other", "2026-11-06"),
    ];
    entries(&s, &token, &s.shown, &initial).await;

    let mut moved = google_event("first", "Moved", "2026-11-04");
    moved["updated"] = json!(meetings::ts(now + GOOGLE_INTERVAL));
    google_list()
        .and(query_param("pageToken", "next"))
        .respond_with(ResponseTemplate::new(403))
        .with_priority(1)
        .expect(1)
        .up_to_n_times(1)
        .mount(&s.google)
        .await;
    let new = google_event("new", "New", "2026-11-05");
    google_list()
        .and(query_param("pageToken", "next"))
        .respond_with(ok(json!({"items":[new]})))
        .with_priority(2)
        .expect(2)
        .mount(&s.google)
        .await;
    google_list()
        .respond_with(ok(json!({"items":[moved],"nextPageToken":"next"})))
        .with_priority(3)
        .expect(3)
        .up_to_n_times(3)
        .mount(&s.google)
        .await;
    let r = cals.sync_google(now + GOOGLE_INTERVAL).await;
    assert_eq!(r.errors.len(), 1);
    assert!(r.changed.is_empty());
    let state = cals.cache().state(&s.shown).unwrap().unwrap();
    assert!(state.last_error.is_some());
    assert_eq!(state.last_success_at, Some(now));
    entries(&s, &token, &s.shown, &initial).await;

    for i in 2..=3 {
        let t = now + GOOGLE_INTERVAL * i;
        let r = cals.sync_google(t).await;
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.changed.len(), usize::from(i == 2));
        let state = cals.cache().state(&s.shown).unwrap().unwrap();
        assert!(state.last_error.is_none());
        assert_eq!(state.last_success_at, Some(t));
        entries(
            &s,
            &token,
            &s.shown,
            &[
                ("first", "Moved", "2026-11-04"),
                ("new", "New", "2026-11-05"),
            ],
        )
        .await;
    }
}

#[tokio::test]
async fn google_snapshot_cannot_sweep_a_write_that_landed_during_the_request() {
    let s = setup().await;
    let token = s.token("reader", &["meetings:read"]);
    let cals = &s.api.calendars;
    let cache = cals.cache().clone();
    let event = google_event("new", "New", "2026-11-05");
    let saved = convert::to_event(&s.shown, &event, &|_| None).unwrap();
    // Simulate the write completing after Google took its snapshot but
    // before the response reaches the hub. No sleeps or races.
    google_list()
        .respond_with(move |_: &wiremock::Request| {
            cache.upsert(&saved).unwrap();
            ok(json!({"items":[]}))
        })
        .with_priority(1)
        .up_to_n_times(1)
        .expect(1)
        .mount(&s.google)
        .await;
    let r = cals.sync_google(start()).await;
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    entries(&s, &token, &s.shown, &[("new", "New", "2026-11-05")]).await;
    google_list()
        .respond_with(ok(json!({"items":[]})))
        .with_priority(2)
        .mount(&s.google)
        .await;
    let r = cals.sync_google(start() + GOOGLE_INTERVAL).await;
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(r.changed, std::slice::from_ref(&s.shown));
    entries(&s, &token, &s.shown, &[]).await;
}
