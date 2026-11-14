//! Reads OpenWhispr's database as the watcher does and shows which calendar
//! entry each finished note matches, without adding anything to the Inbox:
//!
//! ```sh
//! ATRIUM_TOKEN=... cargo run -p atrium-edge-client --example openwhispr [-- <db>]
//! ```
//!
//! The hub is `$ATRIUM_URL` (default `http://hermes-live:7410`); the
//! entries are its `meetings.list` around each note.

use std::path::PathBuf;
use std::time::Duration;

use atrium_core::api::MeetingListQuery;
use atrium_core::inbox::match_meeting;
use atrium_edge_client::HubClient;
use atrium_edge_client::chat::expand_home;
use atrium_edge_client::openwhispr::{MeetingNoteSettings, read_notes};

#[tokio::main]
async fn main() -> Result<(), String> {
    let home = PathBuf::from(std::env::var("HOME").map_err(|e| e.to_string())?);
    let db = std::env::args()
        .nth(1)
        .unwrap_or_else(|| expand_home(&MeetingNoteSettings::default().db, &home));
    let found = read_notes(&PathBuf::from(&db))?;
    let url = std::env::var("ATRIUM_URL").unwrap_or_else(|_| "http://hermes-live:7410".into());
    let token = std::env::var("ATRIUM_TOKEN").map_err(|_| "set ATRIUM_TOKEN")?;
    let client = HubClient::new(&url, &token, Duration::from_secs(20));
    println!("{} finished notes in {db}", found.len());
    for f in &found {
        let n = &f.note;
        let Some(start) = n.started_at else {
            println!("- {} ({}): no start time", n.title, f.key);
            continue;
        };
        let day = start.date_naive();
        let q = MeetingListQuery {
            from: Some(day - chrono::Days::new(1)),
            to: Some(day + chrono::Days::new(1)),
            ..MeetingListQuery::default()
        };
        let list = client.list_meetings(&q).await.map_err(|e| e.to_string())?;
        let m = match_meeting(n, &list.meetings);
        println!(
            "- {start} {} min · {}\n    → {}",
            n.minutes.map_or("?".into(), |m| m.to_string()),
            n.title,
            m.map_or(
                "no Notion entry: Push offers to add one".into(),
                |m| format!(
                    "{} ({}, {})",
                    m.title,
                    m.calendar_name.as_deref().unwrap_or("?"),
                    m.start
                )
            ),
        );
    }
    Ok(())
}
