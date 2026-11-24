//! Meeting attendees into OpenWhispr (ADR 0042): a meeting note being
//! recorded, or just recorded, that overlaps a Notion meeting gets that
//! meeting's attendees as its participants, by name. OpenWhispr uses them
//! to expect the right number of speakers, to name the other person in a
//! one-to-one, and to offer their names first when a speaker is labelled.
//!
//! OpenWhispr's database is only read. The write goes through its own local
//! API (the CLI bridge: `~/.openwhispr/cli-bridge.json` names the port and
//! token while OpenWhispr runs), so nothing is written behind its back.
//!
//! Only notes from the last day, of the meeting kind, with nobody but the
//! user among their participants, are filled; a list OpenWhispr took from a
//! calendar invite is never touched. Each note is filled once: what was
//! filled is remembered in a small file, so a participant the user removes
//! stays removed. Names are first names, the full name only when two
//! attendees share a first name, as OpenWhispr's voice profiles go by first
//! names. No emails are sent.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use atrium_core::api::{MeetingItem, MeetingListQuery, PeopleResponse};
use atrium_core::inbox::{MeetingNote, match_meeting};
use chrono::{DateTime, TimeDelta, Utc};
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::SharedClient;

/// The file in the app's data folder that remembers the notes filled.
pub const FILLED_FILE: &str = "openwhispr-attendees.json";
/// How far back a note is still filled.
pub const RECENT: TimeDelta = TimeDelta::hours(24);
/// Where OpenWhispr says how to reach its local API, under the home folder.
const BRIDGE_FILE: &str = ".openwhispr/cli-bridge.json";

/// A recent meeting note in OpenWhispr.
#[derive(Debug, Clone, PartialEq)]
pub struct Recording {
    /// OpenWhispr's row id, which its API takes.
    pub id: i64,
    pub title: String,
    pub started_at: DateTime<Utc>,
    pub minutes: Option<u32>,
    /// Someone besides the user is among its participants already.
    pub has_others: bool,
}

/// The recent meeting notes in the database at `path`, oldest first.
pub fn recent_notes(path: &Path, now: DateTime<Utc>) -> Result<Vec<Recording>, String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    conn.busy_timeout(Duration::from_secs(2))
        .map_err(|e| e.to_string())?;
    // OpenWhispr's times are UTC `YYYY-MM-DD HH:MM:SS`, which sort as text.
    let since = (now - RECENT).format("%Y-%m-%d %H:%M:%S").to_string();
    let mut stmt = conn
        .prepare(
            "SELECT id, title, created_at, participants, audio_duration_seconds
             FROM notes
             WHERE deleted_at IS NULL AND note_type = 'meeting' AND created_at >= ?1
             ORDER BY created_at, id",
        )
        .map_err(|e| format!("OpenWhispr's notes table is not as expected: {e}"))?;
    let rows = stmt
        .query_map(params![since], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<f64>>(4)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for row in rows {
        let (id, title, created, participants, seconds) = row.map_err(|e| e.to_string())?;
        let Some(started_at) = created.as_deref().and_then(crate::openwhispr::utc) else {
            continue;
        };
        out.push(Recording {
            id,
            title: title.trim().to_owned(),
            started_at,
            minutes: seconds
                .filter(|s| *s > 0.0)
                .map(|s| (s / 60.0).ceil() as u32),
            has_others: has_others(participants.as_deref()),
        });
    }
    Ok(out)
}

/// Whether a note's participants (OpenWhispr's JSON) name anyone besides
/// the user. Rooms don't count; JSON that doesn't parse counts as someone,
/// so a list we can't read is left alone.
pub fn has_others(participants: Option<&str>) -> bool {
    let Some(text) = participants.map(str::trim).filter(|t| !t.is_empty()) else {
        return false;
    };
    let Ok(list) = serde_json::from_str::<Vec<Value>>(text) else {
        return text != "null";
    };
    list.iter().any(|p| {
        let flag = |k: &str| p.get(k).and_then(Value::as_bool) == Some(true);
        let named = ["displayName", "email"].iter().any(|k| {
            p.get(*k)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        });
        p.is_object() && !flag("self") && !flag("resource") && named
    })
}

/// The names to give a note for `meeting`: its attendees but the user,
/// those the hub knows, as first names unless two share one.
pub fn attendee_names(meeting: &MeetingItem, people: &PeopleResponse) -> Vec<String> {
    let full: Vec<&str> = meeting
        .attendees
        .iter()
        .filter(|id| people.me.as_ref() != Some(*id))
        .filter_map(|id| people.people.iter().find(|p| &p.id == id))
        .map(|p| p.name.trim())
        .filter(|n| !n.is_empty())
        .collect();
    let mut names: Vec<String> = Vec::new();
    for n in &full {
        let first = first_name(n);
        let shared = full
            .iter()
            .filter(|m| first_name(m).to_lowercase() == first.to_lowercase())
            .count()
            > 1;
        let name = if shared { *n } else { first }.to_owned();
        if !names.iter().any(|x| x.eq_ignore_ascii_case(&name)) {
            names.push(name);
        }
    }
    names
}

/// The first word of a name; Notion names are sometimes `Léa_DAE`.
fn first_name(name: &str) -> &str {
    name.split(|c: char| c.is_whitespace() || c == '_')
        .find(|w| !w.is_empty())
        .unwrap_or(name)
}

/// OpenWhispr's participants JSON for `names`: a name each, no email.
pub fn participants_json(names: &[String]) -> String {
    let list: Vec<Value> = names
        .iter()
        .map(|n| json!({ "displayName": n, "self": false }))
        .collect();
    Value::Array(list).to_string()
}

/// OpenWhispr's local API, while OpenWhispr runs.
pub struct Bridge {
    url: String,
    token: String,
    http: reqwest::Client,
}

#[derive(Deserialize)]
struct BridgeFile {
    port: u16,
    token: String,
}

impl Bridge {
    /// The bridge named in `~/.openwhispr/cli-bridge.json`, if OpenWhispr
    /// has written one.
    pub fn find(home: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(home.join(BRIDGE_FILE)).ok()?;
        let f: BridgeFile = serde_json::from_str(&text).ok()?;
        Some(Self::at(format!("http://127.0.0.1:{}", f.port), f.token))
    }

    pub fn at(url: String, token: String) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_default();
        Self { url, token, http }
    }

    /// Sets note `id`'s participants. False when OpenWhispr no longer has
    /// the note.
    pub async fn set_participants(&self, id: i64, participants: &str) -> Result<bool, String> {
        let body = json!({ "participants": participants }).to_string();
        let res = self
            .http
            .patch(format!("{}/v1/notes/{id}", self.url))
            .bearer_auth(&self.token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .map_err(|e| format!("OpenWhispr's local API is not answering: {e}"))?;
        match res.status() {
            s if s.is_success() => Ok(true),
            reqwest::StatusCode::NOT_FOUND => Ok(false),
            s => Err(format!(
                "OpenWhispr did not take the participants ({s}): {}",
                res.text().await.unwrap_or_default()
            )),
        }
    }
}

/// The notes filled: OpenWhispr's note id and the meeting it was filled
/// from.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Filled(BTreeMap<String, String>);

impl Filled {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn save(&self, path: &Path) {
        let tmp = path.with_extension("tmp");
        let written = serde_json::to_vec(self)
            .map_err(std::io::Error::other)
            .and_then(|b| std::fs::write(&tmp, b))
            .and_then(|()| std::fs::rename(&tmp, path));
        if let Err(e) = written {
            tracing::warn!(error = %e, "cannot remember the notes given attendees");
        }
    }

    pub fn contains(&self, id: i64) -> bool {
        self.0.contains_key(&id.to_string())
    }
}

/// The meeting each recording took place in, and the names to give it.
/// Recordings filled before, with participants already, or without a
/// meeting that has attendees are left out.
pub fn plan(
    notes: &[Recording],
    filled: &Filled,
    meetings: &[MeetingItem],
    people: &PeopleResponse,
) -> Vec<(i64, String, Vec<String>)> {
    notes
        .iter()
        .filter(|n| !n.has_others && !filled.contains(n.id))
        .filter_map(|n| {
            let note = MeetingNote {
                title: n.title.clone(),
                started_at: Some(n.started_at),
                minutes: n.minutes,
                ..MeetingNote::default()
            };
            let m = match_meeting(&note, meetings)?;
            let names = attendee_names(m, people);
            (!names.is_empty()).then(|| (n.id, m.meeting_ref.clone(), names))
        })
        .collect()
}

/// Reads OpenWhispr once and fills the notes that are waiting; returns how
/// many were filled.
pub async fn fill_once(
    hub: &SharedClient,
    db: &Path,
    bridge: &Bridge,
    filled_path: &Path,
    now: DateTime<Utc>,
) -> Result<usize, String> {
    let Some(client) = hub.get() else {
        return Ok(0);
    };
    let path = db.to_owned();
    let notes = tokio::task::spawn_blocking(move || recent_notes(&path, now))
        .await
        .map_err(|e| e.to_string())??;
    let mut filled = Filled::load(filled_path);
    // Notes that left the window are never looked at again.
    let before = filled.0.len();
    filled
        .0
        .retain(|id, _| notes.iter().any(|n| n.id.to_string() == *id));
    let mut changed = filled.0.len() != before;
    let waiting: Vec<&Recording> = notes
        .iter()
        .filter(|n| !n.has_others && !filled.contains(n.id))
        .collect();
    let (Some(first), Some(last)) = (
        waiting.iter().map(|n| n.started_at).min(),
        waiting.iter().map(|n| n.started_at).max(),
    ) else {
        if changed {
            filled.save(filled_path);
        }
        return Ok(0);
    };
    // A day either side covers any hub time zone.
    let q = MeetingListQuery {
        from: Some((first - TimeDelta::days(1)).date_naive()),
        to: Some((last + TimeDelta::days(1)).date_naive()),
        include_archived: true,
        limit: Some(500),
        ..MeetingListQuery::default()
    };
    let meetings = client
        .list_meetings(&q)
        .await
        .map_err(|e| format!("the hub did not list meetings: {e}"))?
        .meetings;
    let people = client
        .people()
        .await
        .map_err(|e| format!("the hub did not list people: {e}"))?;
    let mut done = 0;
    let mut result = Ok(());
    for (id, meeting, names) in plan(&notes, &filled, &meetings, &people) {
        match bridge
            .set_participants(id, &participants_json(&names))
            .await
        {
            Ok(_) => {
                filled.0.insert(id.to_string(), meeting);
                changed = true;
                done += 1;
            }
            Err(e) => {
                result = Err(e);
                break;
            }
        }
    }
    if changed {
        filled.save(filled_path);
    }
    result.map(|()| done)
}

/// One pass of [`fill_once`] where OpenWhispr runs: without its local API
/// there is nothing to do.
pub async fn pass(
    hub: &SharedClient,
    db: &Path,
    home: &Path,
    data_dir: &Path,
) -> Result<usize, String> {
    let Some(bridge) = Bridge::find(home) else {
        return Ok(0);
    };
    let filled: PathBuf = data_dir.join(FILLED_FILE);
    fill_once(hub, db, &bridge, &filled, Utc::now()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use atrium_core::api::PersonInfo;

    fn person(id: &str, name: &str) -> PersonInfo {
        PersonInfo {
            id: id.into(),
            name: name.into(),
            accounts: vec!["work".into()],
        }
    }

    fn people() -> PeopleResponse {
        PeopleResponse {
            people: vec![
                person("sam-rivers", "Sam Rivers"),
                person("lena-park", "Lena Park"),
                person("lena-moss", "Lena Moss"),
                person("odo", "Odo"),
                person("lea-dae", "Léa_DAE"),
                person("me", "Me Myself"),
            ],
            me: Some("me".into()),
        }
    }

    fn meeting(r: &str, title: &str, start: &str, attendees: &[&str]) -> MeetingItem {
        let start: DateTime<Utc> = start.parse().unwrap();
        serde_json::from_value(json!({
            "ref": r,
            "title": title,
            "start": start,
            "end": start + TimeDelta::hours(1),
            "all_day": false,
            "start_date": start.date_naive(),
            "end_date": start.date_naive(),
            "attendees": attendees,
            "account": "work",
            "calendar": "notion:work:cal",
            "writable": true,
            "updated_at": start,
        }))
        .unwrap()
    }

    #[test]
    fn first_names_unless_two_share_one_and_never_the_user() {
        let m = meeting(
            "notion:work:cal:1",
            "Harbor weekly",
            "2026-11-24T10:00:00Z",
            &[
                "me",
                "sam-rivers",
                "lena-park",
                "lena-moss",
                "odo",
                "lea-dae",
                "notion-user:0000",
                "email:x@example.org",
            ],
        );
        assert_eq!(
            attendee_names(&m, &people()),
            ["Sam", "Lena Park", "Lena Moss", "Odo", "Léa"]
        );
    }

    #[test]
    fn participants_are_names_without_emails() {
        let json = participants_json(&["Sam".into(), "Odo".into()]);
        let v: Vec<Value> = serde_json::from_str(&json).unwrap();
        assert_eq!(v[0], json!({ "displayName": "Sam", "self": false }));
        assert!(!json.contains("email"));
        assert!(has_others(Some(&json)));
    }

    #[test]
    fn only_the_user_or_rooms_count_as_nobody() {
        assert!(!has_others(None));
        assert!(!has_others(Some("")));
        assert!(!has_others(Some("[]")));
        assert!(!has_others(Some("null")));
        assert!(!has_others(Some(
            r#"[{"email":"me@example.org","self":true},{"email":"room@r","resource":true}]"#
        )));
        assert!(has_others(Some(
            r#"[{"email":"me@example.org","self":true},{"email":"lena@example.org","self":false}]"#
        )));
        assert!(has_others(Some("not json")), "left alone");
    }

    /// An invented OpenWhispr database with the columns read here.
    fn db(dir: &Path) -> PathBuf {
        let path = dir.join("transcriptions.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE notes (id INTEGER PRIMARY KEY, title TEXT NOT NULL DEFAULT 'Untitled Note',
                     note_type TEXT NOT NULL DEFAULT 'personal', created_at DATETIME,
                     participants TEXT, audio_duration_seconds REAL, deleted_at TEXT);
                 INSERT INTO notes VALUES (1, 'New note', 'meeting', '2026-11-24 10:01:00', NULL, NULL, NULL);
                 INSERT INTO notes VALUES (2, 'Invite', 'meeting', '2026-11-24 12:00:00',
                     '[{\"email\":\"lena@example.org\",\"displayName\":\"Lena\",\"self\":false}]', 1800, NULL);
                 INSERT INTO notes VALUES (3, 'Dictation', 'personal', '2026-11-24 10:05:00', NULL, NULL, NULL);
                 INSERT INTO notes VALUES (4, 'Old', 'meeting', '2026-11-20 10:00:00', NULL, NULL, NULL);
                 INSERT INTO notes VALUES (5, 'Gone', 'meeting', '2026-11-24 10:00:00', NULL, NULL, '2026-11-24');",
            )
            .unwrap();
        path
    }

    #[test]
    fn recent_meeting_notes_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let now: DateTime<Utc> = "2026-11-24T13:00:00Z".parse().unwrap();
        let notes = recent_notes(&db(dir.path()), now).unwrap();
        let ids: Vec<i64> = notes.iter().map(|n| n.id).collect();
        assert_eq!(ids, [1, 2], "meeting notes of the last day, not deleted");
        assert!(!notes[0].has_others);
        assert!(notes[1].has_others);
        assert_eq!(notes[1].minutes, Some(30));
    }

    #[test]
    fn a_note_is_filled_from_the_meeting_it_overlaps_once() {
        let dir = tempfile::tempdir().unwrap();
        let now: DateTime<Utc> = "2026-11-24T13:00:00Z".parse().unwrap();
        let notes = recent_notes(&db(dir.path()), now).unwrap();
        let meetings = vec![
            meeting(
                "notion:work:cal:1",
                "Harbor weekly",
                "2026-11-24T10:00:00Z",
                &["me", "sam-rivers", "odo"],
            ),
            meeting(
                "notion:work:cal:2",
                "Pricing",
                "2026-11-24T12:00:00Z",
                &["lena-park"],
            ),
            meeting(
                "google:personal:me:3",
                "Dentist",
                "2026-11-24T10:00:00Z",
                &["odo"],
            ),
        ];
        let mut filled = Filled::default();
        let plan1 = plan(&notes, &filled, &meetings, &people());
        assert_eq!(
            plan1,
            [(
                1,
                "notion:work:cal:1".to_owned(),
                vec!["Sam".to_owned(), "Odo".to_owned()]
            )],
            "note 2 has its invite's participants already"
        );
        filled.0.insert("1".into(), "notion:work:cal:1".into());
        assert!(plan(&notes, &filled, &meetings, &people()).is_empty());
    }

    #[tokio::test]
    async fn the_bridge_patches_the_note() {
        use wiremock::matchers::{body_json, header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let participants = participants_json(&["Sam".into()]);
        Mock::given(method("PATCH"))
            .and(path("/v1/notes/7"))
            .and(header("authorization", "Bearer secret"))
            .and(body_json(json!({ "participants": participants })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "data": {} })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/v1/notes/8"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let bridge = Bridge::at(server.uri(), "secret".into());
        assert!(bridge.set_participants(7, &participants).await.unwrap());
        assert!(!bridge.set_participants(8, &participants).await.unwrap());
    }

    #[test]
    fn the_bridge_is_found_from_openwhispr_s_file() {
        let home = tempfile::tempdir().unwrap();
        assert!(Bridge::find(home.path()).is_none());
        std::fs::create_dir_all(home.path().join(".openwhispr")).unwrap();
        std::fs::write(
            home.path().join(BRIDGE_FILE),
            r#"{"version":1,"port":8201,"token":"t"}"#,
        )
        .unwrap();
        let b = Bridge::find(home.path()).unwrap();
        assert_eq!(b.url, "http://127.0.0.1:8201");
    }
}
