//! The OpenWhispr watcher (M5, ADR 0030): finished meeting notes from
//! OpenWhispr's SQLite database become meeting-note items in the Inbox.
//! The database is opened read-only and its schema is OpenWhispr's, not
//! ours, so a column that is gone stops the watcher with a warning rather
//! than guessing.
//!
//! A note counts once it has a transcript and a summary (OpenWhispr's
//! enhanced notes) and is not deleted. Notes recorded before the watcher
//! ran come in too. Each one is sent with the idempotency key
//! `openwhispr:<note>`; sending it again after an edit in OpenWhispr
//! refreshes the item until it is pushed. What was sent is remembered in a
//! small file, so an unchanged note is not sent again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use atrium_core::inbox::{AddInboxItemRequest, MeetingNote};
use chrono::{DateTime, NaiveDateTime, Utc};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use crate::chat::expand_home;
use crate::{Settings, SharedClient};

/// How often the database is read.
pub const EVERY: Duration = Duration::from_secs(60);
/// The file in the app's data folder that remembers what was sent.
pub const SEEN_FILE: &str = "openwhispr-seen.json";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MeetingNoteSettings {
    /// Watch OpenWhispr for meeting notes.
    pub enabled: bool,
    /// OpenWhispr's database (`~` is the home folder).
    pub db: String,
    /// Give a note being recorded the attendees of the Notion meeting it
    /// overlaps, by name, through OpenWhispr's local API (ADR 0042).
    pub attendees: bool,
}

impl Default for MeetingNoteSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            db: "~/Library/Application Support/open-whispr/transcriptions.db".into(),
            attendees: true,
        }
    }
}

/// One finished note, as it goes to the hub.
#[derive(Debug, Clone)]
pub struct Found {
    /// The idempotency key: `openwhispr:<note>`.
    pub key: String,
    /// Changes whenever the note is edited in OpenWhispr.
    pub version: String,
    pub note: MeetingNote,
}

/// One line of OpenWhispr's transcript (a JSON array of these).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Line {
    #[serde(default)]
    timestamp: Option<f64>,
    #[serde(default)]
    speaker_name: Option<String>,
    #[serde(default)]
    speaker_is_placeholder: bool,
}

/// One entry of a note's `participants` (from its calendar event).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Participant {
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default, rename = "self")]
    me: bool,
}

/// The finished notes in the database at `path`, oldest first.
pub fn read_notes(path: &Path) -> Result<Vec<Found>, String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    conn.busy_timeout(Duration::from_secs(2))
        .map_err(|e| e.to_string())?;
    let mut stmt = conn
        .prepare(
            "SELECT id, client_note_id, title, created_at, updated_at, enhanced_content,
                 transcript, participants
             FROM notes
             WHERE deleted_at IS NULL
               AND trim(coalesce(enhanced_content, '')) <> ''
               AND trim(coalesce(transcript, '')) <> ''
             ORDER BY created_at, id",
        )
        .map_err(|e| format!("OpenWhispr's notes table is not as expected: {e}"))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, Option<String>>(7)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for row in rows {
        let (id, client_id, title, created, updated, summary, transcript, participants) =
            row.map_err(|e| e.to_string())?;
        let note_id = client_id
            .filter(|c| !c.trim().is_empty())
            .unwrap_or_else(|| id.to_string());
        let lines: Vec<Line> = serde_json::from_str(&transcript).unwrap_or_default();
        let mut people: Vec<String> = Vec::new();
        let mut add = |name: &str| {
            let name = name.trim();
            if !name.is_empty() && !people.iter().any(|p| p.eq_ignore_ascii_case(name)) {
                people.push(name.to_owned());
            }
        };
        for l in lines.iter().filter(|l| !l.speaker_is_placeholder) {
            add(l.speaker_name.as_deref().unwrap_or_default());
        }
        let invited: Vec<Participant> = participants
            .as_deref()
            .and_then(|p| serde_json::from_str(p).ok())
            .unwrap_or_default();
        for p in invited.iter().filter(|p| !p.me) {
            add(p.display_name.as_deref().unwrap_or_default());
        }
        let seconds = lines
            .iter()
            .filter_map(|l| l.timestamp)
            .fold(0.0_f64, f64::max);
        let minutes = (seconds > 0.0).then(|| (seconds / 60.0).ceil() as u32);
        let note = MeetingNote {
            note_id: note_id.clone(),
            title: match title.trim() {
                "" => "Untitled meeting".to_owned(),
                t => t.to_owned(),
            },
            started_at: created.as_deref().and_then(utc),
            minutes,
            people,
            summary: summary.trim().to_owned(),
            ..MeetingNote::default()
        };
        out.push(Found {
            key: format!("openwhispr:{note_id}"),
            version: updated.unwrap_or_default(),
            note,
        });
    }
    Ok(out)
}

/// OpenWhispr's `CURRENT_TIMESTAMP` times, which are UTC.
pub(crate) fn utc(s: &str) -> Option<DateTime<Utc>> {
    NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|t| t.and_utc())
        .or_else(|| DateTime::parse_from_rfc3339(s).ok().map(|t| t.to_utc()))
}

/// What was sent: each note's key and the version that went.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Seen(BTreeMap<String, String>);

impl Seen {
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
            tracing::warn!(error = %e, "cannot remember the meeting notes sent");
        }
    }

    /// The notes not sent yet in their current version.
    pub fn new_in(&self, found: Vec<Found>) -> Vec<Found> {
        found
            .into_iter()
            .filter(|f| self.0.get(&f.key) != Some(&f.version))
            .collect()
    }
}

/// Reads the database once and sends the notes that are new or changed;
/// returns how many went.
pub async fn sync_once(hub: &SharedClient, db: &Path, seen_path: &Path) -> Result<usize, String> {
    let Some(client) = hub.get() else {
        return Ok(0);
    };
    let path = db.to_owned();
    let found = tokio::task::spawn_blocking(move || read_notes(&path))
        .await
        .map_err(|e| e.to_string())??;
    let mut seen = Seen::load(seen_path);
    let mut sent = 0;
    for f in seen.new_in(found) {
        let req = AddInboxItemRequest {
            note: Some(f.note),
            idempotency_key: Some(f.key.clone()),
            ..AddInboxItemRequest::default()
        };
        match client.add_inbox_item(&req).await {
            Ok(_) => {
                seen.0.insert(f.key, f.version);
                sent += 1;
            }
            // The hub may be away; the next pass tries again.
            Err(e) => return Err(format!("the hub did not take a meeting note: {e}")),
        }
    }
    if sent > 0 {
        seen.save(seen_path);
    }
    Ok(sent)
}

/// Watches OpenWhispr while the app runs, as `edge.yaml` says: off, or a
/// database that isn't there, means nothing to do.
pub async fn run(hub: Arc<SharedClient>, settings: PathBuf, data_dir: PathBuf, home: PathBuf) {
    let seen = data_dir.join(SEEN_FILE);
    let mut warned = String::new();
    let mut warned_attendees = String::new();
    loop {
        let s = Settings::load_or_create(&settings).unwrap_or_default();
        let db = PathBuf::from(expand_home(&s.meeting_notes.db, &home));
        // Attendees first, so a finished note goes to the Inbox with them.
        if s.meeting_notes.attendees && db.is_file() {
            match crate::openwhispr_attendees::pass(&hub, &db, &home, &data_dir).await {
                Ok(0) => {}
                Ok(n) => tracing::info!(notes = n, "meeting attendees given to OpenWhispr"),
                Err(e) if e != warned_attendees => {
                    tracing::warn!(error = %e, "OpenWhispr attendees");
                    warned_attendees = e;
                }
                Err(_) => {}
            }
        }
        if s.meeting_notes.enabled && db.is_file() {
            match sync_once(&hub, &db, &seen).await {
                Ok(0) => {}
                Ok(n) => tracing::info!(notes = n, "meeting notes sent to the Inbox"),
                Err(e) if e != warned => {
                    tracing::warn!(error = %e, "OpenWhispr watcher");
                    warned = e;
                }
                Err(_) => {}
            }
        }
        tokio::time::sleep(EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An invented OpenWhispr database with the columns the watcher reads.
    fn db(dir: &Path) -> PathBuf {
        let path = dir.join("transcriptions.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE notes (id INTEGER PRIMARY KEY, title TEXT NOT NULL DEFAULT 'Untitled Note',
                 content TEXT NOT NULL DEFAULT '', created_at DATETIME, updated_at DATETIME,
                 enhanced_content TEXT, transcript TEXT, participants TEXT, client_note_id TEXT,
                 deleted_at TEXT);
             INSERT INTO notes VALUES (1, 'Harbor weekly', '', '2026-11-09 10:00:14', '2026-11-09 10:36:41',
                 '## Outcome\n\nShip the berth pricing.',
                 '[{\"text\":\"Hello\",\"timestamp\":40.1,\"speakerName\":\"Sam\",\"speakerIsPlaceholder\":false},
                   {\"text\":\"Hi\",\"timestamp\":1770.4,\"speakerName\":\"Speaker 2\",\"speakerIsPlaceholder\":true}]',
                 '[{\"email\":\"me@example.org\",\"self\":true},{\"email\":\"lena@example.org\",\"displayName\":\"Lena\",\"self\":false}]',
                 'b5277eb5', NULL);
             INSERT INTO notes VALUES (2, 'Still recording', '', '2026-11-10 08:00:00', '2026-11-10 08:00:00',
                 NULL, '[{\"text\":\"so\"}]', NULL, 'c1', NULL);
             INSERT INTO notes VALUES (3, 'Deleted', '', '2026-11-10 09:00:00', '2026-11-10 09:00:00',
                 'x', '[]', NULL, NULL, '2026-11-10 10:00:00');",
        )
        .unwrap();
        path
    }

    #[test]
    fn finished_notes_are_read_with_their_people_and_length() {
        let dir = tempfile::tempdir().unwrap();
        let found = read_notes(&db(dir.path())).unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        let f = &found[0];
        assert_eq!(f.key, "openwhispr:b5277eb5");
        assert_eq!(f.version, "2026-11-09 10:36:41");
        assert_eq!(f.note.title, "Harbor weekly");
        assert_eq!(f.note.started_at, utc("2026-11-09 10:00:14"));
        assert_eq!(f.note.minutes, Some(30));
        assert_eq!(f.note.people, ["Sam", "Lena"]);
        assert!(f.note.summary.starts_with("## Outcome"));
        assert!(f.note.meeting.is_none(), "the hub finds the entry");
    }

    #[test]
    fn a_note_goes_again_only_once_it_changed() {
        let dir = tempfile::tempdir().unwrap();
        let found = read_notes(&db(dir.path())).unwrap();
        let mut seen = Seen::default();
        assert_eq!(seen.new_in(found.clone()).len(), 1);
        seen.0
            .insert(found[0].key.clone(), found[0].version.clone());
        assert!(seen.new_in(found.clone()).is_empty());
        let mut edited = found;
        edited[0].version = "2026-11-09 11:00:00".into();
        assert_eq!(seen.new_in(edited).len(), 1);
    }

    #[test]
    fn a_database_that_is_not_openwhispr_s_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("other.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE notes (id INTEGER PRIMARY KEY)")
            .unwrap();
        assert!(read_notes(&path).unwrap_err().contains("not as expected"));
    }
}
