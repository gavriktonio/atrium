//! Probes Apple Mail's local store, read-only, for the work-mail watcher
//! (M8). Prints metadata only (senders, subjects, dates, paths), never a
//! body. Needs Full Disk Access for the terminal running it.
//!
//! ```sh
//! cargo run -p atrium-edge-client --example applemail -- schema
//! cargo run -p atrium-edge-client --example applemail -- accounts
//! cargo run -p atrium-edge-client --example applemail -- recent <account> [n]
//! cargo run -p atrium-edge-client --example applemail -- watch <account>
//! cargo run -p atrium-edge-client --example applemail -- new <account> [days]
//! cargo run -p atrium-edge-client --example applemail -- one <account> <message-id>
//! ```
//!
//! `one` finds a message by its `Message-ID` as the app's "Where it came
//! from" does, in any folder, and prints its body's length.
//!
//! `new` reads as the watcher does (`atrium_edge_client::applemail`) and
//! prints each message's date, Apple's category and its body's length.
//!
//! `<account>` is the id in the mailbox URLs that `accounts` lists.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, params};

fn mail_dir() -> Result<PathBuf, String> {
    let home = PathBuf::from(std::env::var("HOME").map_err(|e| e.to_string())?);
    let mail = home.join("Library/Mail");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(&mail)
        .map_err(|e| format!("cannot read {} (Full Disk Access?): {e}", mail.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with('V') && n[1..].parse::<u32>().is_ok())
        })
        .collect();
    versions.sort_by_key(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n[1..].parse::<u32>().ok())
    });
    versions
        .pop()
        .ok_or_else(|| format!("no V<n> folder in {}", mail.display()))
}

fn open(dir: &Path) -> Result<Connection, String> {
    let index = dir.join("MailData/Envelope Index");
    let conn = Connection::open_with_flags(
        &index,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("cannot open {}: {e}", index.display()))?;
    conn.busy_timeout(Duration::from_secs(2))
        .map_err(|e| e.to_string())?;
    Ok(conn)
}

fn columns(conn: &Connection, table: &str) -> Vec<String> {
    conn.prepare(&format!("PRAGMA table_info(\"{table}\")"))
        .and_then(|mut s| {
            s.query_map([], |r| r.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap_or_default()
}

fn schema(conn: &Connection) -> Result<(), String> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .map_err(|e| e.to_string())?;
    let tables: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .and_then(|r| r.collect())
        .map_err(|e| e.to_string())?;
    for t in tables {
        let n: i64 = conn
            .query_row(&format!("SELECT COUNT(*) FROM \"{t}\""), [], |r| r.get(0))
            .unwrap_or(-1);
        println!("{t} ({n} rows): {}", columns(conn, &t).join(", "));
    }
    Ok(())
}

/// The account part of a mailbox URL: `ews://<id>/Inbox` → `<id>`.
fn account_of(url: &str) -> String {
    url.split_once("://")
        .map(|(_, rest)| rest.split('/').next().unwrap_or_default().to_owned())
        .unwrap_or_default()
}

fn accounts(conn: &Connection, dir: &Path) -> Result<(), String> {
    let mut stmt = conn
        .prepare(
            "SELECT mb.url, COUNT(m.ROWID), MAX(m.date_received)
             FROM mailboxes mb LEFT JOIN messages m ON m.mailbox = mb.ROWID
             GROUP BY mb.ROWID ORDER BY mb.url",
        )
        .map_err(|e| format!("mailboxes or messages are not as expected: {e}"))?;
    let rows: Vec<(String, i64, Option<i64>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .and_then(|r| r.collect())
        .map_err(|e| e.to_string())?;
    let mut last = String::new();
    for (url, n, latest) in rows {
        let account = account_of(&url);
        if account != last {
            let folder = dir.join(&account);
            println!(
                "\n{account}  (folder {}: {})",
                folder.display(),
                if folder.exists() { "yes" } else { "no" }
            );
            last = account;
        }
        let latest = latest
            .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
            .map_or("-".into(), |t| t.to_rfc3339());
        println!("  {url}: {n} messages, newest {latest}");
    }
    Ok(())
}

/// Finds a message's `.emlx` (or `.partial.emlx`) under the account folder.
fn emlx(dir: &Path, account: &str, rowid: i64) -> Option<PathBuf> {
    let names = [format!("{rowid}.emlx"), format!("{rowid}.partial.emlx")];
    let mut stack = vec![dir.join(account)];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).ok()?.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| names.iter().any(|w| w == n))
            {
                return Some(p);
            }
        }
    }
    None
}

/// ROWID, date received, address, display name, subject, mailbox URL.
type Row = (
    i64,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
);

fn recent(conn: &Connection, dir: &Path, account: &str, after: i64, n: i64) -> Result<i64, String> {
    let mut stmt = conn
        .prepare(
            "SELECT m.ROWID, m.date_received, a.address, a.comment, s.subject, mb.url
             FROM messages m
             JOIN mailboxes mb ON mb.ROWID = m.mailbox
             LEFT JOIN addresses a ON a.ROWID = m.sender
             LEFT JOIN subjects s ON s.ROWID = m.subject
             WHERE mb.url LIKE '%://' || ?1 || '/%' AND m.ROWID > ?2
             ORDER BY m.ROWID DESC LIMIT ?3",
        )
        .map_err(|e| format!("messages are not as expected: {e}"))?;
    let rows: Vec<Row> = stmt
        .query_map(params![account, after, n], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .and_then(|r| r.collect())
        .map_err(|e| e.to_string())?;
    let mut max = after;
    for (rowid, at, address, name, subject, url) in rows.into_iter().rev() {
        max = max.max(rowid);
        let at = at
            .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
            .map_or("-".into(), |t| t.to_rfc3339());
        let file = emlx(dir, account, rowid);
        println!(
            "{rowid}  {at}  {} <{}>  {:?}  [{}]  body: {}",
            name.unwrap_or_default(),
            address.unwrap_or_default(),
            subject.unwrap_or_default(),
            url.rsplit('/').next().unwrap_or_default(),
            file.map_or("not downloaded".into(), |p| p.display().to_string())
        );
    }
    Ok(max)
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = mail_dir()?;
    let conn = open(&dir)?;
    println!("store: {}", dir.display());
    match args.first().map(String::as_str) {
        Some("schema") | None => schema(&conn),
        Some("accounts") => accounts(&conn, &dir),
        Some("recent") => {
            let account = args.get(1).ok_or("recent <account> [n]")?;
            let n = args.get(2).and_then(|n| n.parse().ok()).unwrap_or(10);
            recent(&conn, &dir, account, 0, n).map(|_| ())
        }
        Some("watch") => {
            let account = args.get(1).ok_or("watch <account>")?;
            let mut cursor: i64 = conn
                .query_row("SELECT COALESCE(MAX(ROWID), 0) FROM messages", [], |r| {
                    r.get(0)
                })
                .map_err(|e| e.to_string())?;
            println!("watching for messages after {cursor} (Ctrl-C stops)");
            loop {
                std::thread::sleep(Duration::from_secs(10));
                cursor = recent(&conn, &dir, account, cursor, 100)?;
            }
        }
        Some("one") => {
            let (Some(account), Some(id)) = (args.get(1), args.get(2)) else {
                return Err("one <account> <message-id>".into());
            };
            match atrium_edge_client::applemail::read_one(&dir, account, id)? {
                Some(m) => println!(
                    "{}  {}  to {}  cc {}  body {}",
                    m.rowid,
                    m.received_at.to_rfc3339(),
                    m.to.len(),
                    m.cc.len(),
                    m.body
                        .as_ref()
                        .map_or("missing".into(), |b| format!("{} chars", b.chars().count()))
                ),
                None => println!("not found"),
            }
            Ok(())
        }
        Some("new") => {
            let account = args.get(1).ok_or("new <account> [days]")?;
            let days: i64 = args.get(2).and_then(|d| d.parse().ok()).unwrap_or(7);
            let since = chrono::Utc::now() - chrono::Duration::days(days);
            let (mail, top) =
                atrium_edge_client::applemail::read_new(&dir, account, 0, since, 500)?;
            for m in &mail {
                println!(
                    "{}  {}  {:<12}  urgent {}  body {}",
                    m.rowid,
                    m.received_at.to_rfc3339(),
                    m.apple.name().unwrap_or("-"),
                    m.apple.urgent,
                    m.body
                        .as_ref()
                        .map_or("missing".into(), |b| format!("{} chars", b.chars().count()))
                );
            }
            println!("{} messages in {days} days; cursor {top}", mail.len());
            Ok(())
        }
        Some(other) => Err(format!("unknown command {other:?}")),
    }
}
