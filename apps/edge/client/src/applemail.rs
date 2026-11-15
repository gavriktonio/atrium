//! Apple Mail's local store, read-only (M8): the work account's new mail
//! for the watcher, which classifies it on the Mac. What the store looks
//! like is in `docs/apple-mail-probe.md`. The schema is Apple's and
//! undocumented, so a query that fails stops the watcher with a warning
//! rather than guessing.
//!
//! - The index is `~/Library/Mail/V<n>/MailData/Envelope Index` (SQLite);
//!   an account is the UUID in its mailboxes' URLs (`ews://<UUID>/Inbox`).
//! - New mail is rows of the account's Inbox with a `ROWID` above the
//!   cursor. Row ids follow the order Mail stored rows in, not dates, so
//!   the first run takes mail received since a time instead.
//! - Bodies are `<ROWID>.emlx` (or `.partial.emlx`) files under the
//!   account's folder: a byte count, the RFC 822 message, a property list.
//!
//! Nothing here writes to Mail's files.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};

/// Bodies longer than this are cut (a classifier reads the start).
pub const MAX_BODY: usize = 64 * 1024;

/// Work mail from Apple Mail into the Inbox (`work_mail` in `edge.yaml`,
/// ADR 0033). Off until an account is chosen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkMailSettings {
    pub enabled: bool,
    /// The Mail account's UUID (Settings lists them).
    pub account: Option<String>,
    /// The mailbox name items and skips carry on the hub.
    pub mailbox: String,
    /// The Mac's Ollama.
    pub ollama_url: String,
    /// Models; None takes the classifier's defaults.
    pub triage_model: Option<String>,
    pub extract_model: Option<String>,
    pub embed_model: Option<String>,
    /// Days of mail read the first time.
    pub backfill_days: u32,
    /// A writable calendar ref for proposed meetings; without one they
    /// become tasks "Schedule …".
    pub calendar: Option<String>,
    /// Where the classifier answers other tools (`POST
    /// /v1/email/classify`); empty turns it off. Loopback by default: it
    /// takes no token, like Ollama.
    pub endpoint: String,
}

impl Default for WorkMailSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            account: None,
            mailbox: "work".into(),
            ollama_url: "http://127.0.0.1:11434".into(),
            triage_model: None,
            extract_model: None,
            embed_model: None,
            backfill_days: 3,
            calendar: None,
            endpoint: "127.0.0.1:7412".into(),
        }
    }
}

/// A Mail account, for the Settings picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailAccount {
    /// The UUID in mailbox URLs and the folder name.
    pub id: String,
    /// The URL scheme: `ews` (Exchange), `imap`, `local`.
    pub kind: String,
    /// macOS's name for it, e.g. `Exchange`.
    pub name: Option<String>,
    /// The account's address, when macOS has it.
    pub address: Option<String>,
    /// Messages in its Inbox.
    pub inbox: usize,
}

/// How Apple Mail classified a message on the Mac (Apple Intelligence's
/// categories), when it did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppleCategory {
    /// 0 Primary, 1 Transactions, 2 Updates, 3 Promotions.
    pub category: Option<i64>,
    pub subcategory: Option<i64>,
    pub high_impact: bool,
    pub urgent: bool,
    /// Mail's guess that the conversation is automated (0 is a person).
    pub automated: Option<i64>,
    /// Set when the message offers an unsubscribe link or address.
    pub unsubscribe: Option<i64>,
}

impl AppleCategory {
    pub fn name(&self) -> Option<&'static str> {
        match self.category? {
            0 => Some("primary"),
            1 => Some("transactions"),
            2 => Some("updates"),
            3 => Some("promotions"),
            _ => None,
        }
    }
}

/// A name and an address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Address {
    pub name: Option<String>,
    pub email: String,
}

/// One message from the store.
#[derive(Debug, Clone)]
pub struct Mail {
    pub rowid: i64,
    /// The `Message-ID` header, or `rowid:<n>` when Mail has none.
    pub message_id: String,
    pub received_at: DateTime<Utc>,
    pub from: Option<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub subject: String,
    pub conversation_id: Option<i64>,
    pub apple: AppleCategory,
    /// The plain-text body; None when its file isn't there (yet).
    pub body: Option<String>,
    /// Bulk-mail headers from the message file ([`KEPT_HEADERS`]), names
    /// lowercased.
    pub headers: BTreeMap<String, String>,
}

/// The newest `V<n>` folder under `~/Library/Mail`.
pub fn store_dir(home: &Path) -> Result<PathBuf, String> {
    let mail = home.join("Library/Mail");
    let version = |p: &Path| {
        p.file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix('V'))
            .and_then(|n| n.parse::<u32>().ok())
    };
    std::fs::read_dir(&mail)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(1) {
                format!(
                    "Atrium needs Full Disk Access to read Apple Mail ({})",
                    mail.display()
                )
            } else {
                format!("cannot read {}: {e}", mail.display())
            }
        })?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| version(p).is_some() && p.join("MailData").is_dir())
        .max_by_key(|p| version(p))
        .ok_or_else(|| format!("no Apple Mail store in {}", mail.display()))
}

fn open(path: &Path) -> Result<Connection, String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    conn.busy_timeout(Duration::from_secs(2))
        .map_err(|e| e.to_string())?;
    Ok(conn)
}

fn index(dir: &Path) -> Result<Connection, String> {
    open(&dir.join("MailData/Envelope Index"))
}

fn not_as_expected(e: rusqlite::Error) -> String {
    format!("Apple Mail's index is not as expected: {e}")
}

/// The account part of a mailbox URL, and its scheme.
fn account_of(url: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    Some((rest.split('/').next()?, scheme))
}

/// The accounts in the store, named from macOS's accounts database when
/// it can be read.
pub fn accounts(home: &Path, dir: &Path) -> Result<Vec<MailAccount>, String> {
    let conn = index(dir)?;
    let mut stmt = conn
        .prepare(
            "SELECT mb.url, (SELECT COUNT(*) FROM messages m WHERE m.mailbox = mb.ROWID)
             FROM mailboxes mb ORDER BY mb.url",
        )
        .map_err(not_as_expected)?;
    let rows: Vec<(String, usize)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as usize)))
        .and_then(|r| r.collect())
        .map_err(not_as_expected)?;
    let mut out: Vec<MailAccount> = Vec::new();
    for (url, n) in rows {
        let Some((id, kind)) = account_of(&url) else {
            continue;
        };
        let inbox = if url
            .rsplit('/')
            .next()
            .is_some_and(|m| m.eq_ignore_ascii_case("inbox"))
        {
            n
        } else {
            0
        };
        match out.iter_mut().find(|a| a.id == id) {
            Some(a) => a.inbox += inbox,
            None => out.push(MailAccount {
                id: id.to_owned(),
                kind: kind.to_owned(),
                name: None,
                address: None,
                inbox,
            }),
        }
    }
    if let Ok(accts) = open(&home.join("Library/Accounts/Accounts4.sqlite")) {
        for a in &mut out {
            let named: Option<(Option<String>, Option<String>)> = accts
                .query_row(
                    "SELECT ZACCOUNTDESCRIPTION, ZUSERNAME FROM ZACCOUNT WHERE ZIDENTIFIER = ?1",
                    [&a.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .ok()
                .flatten();
            if let Some((name, user)) = named {
                a.name = name;
                a.address = user.filter(|u| u.contains('@'));
            }
        }
    }
    Ok(out)
}

/// Messages of `account`'s Inbox stored after `after` (a `ROWID`) and
/// received at or after `since`, oldest row first, at most `limit`, with
/// their bodies; and the highest `ROWID` of the account's Inbox (the next
/// cursor, also when nothing matched).
pub fn read_new(
    dir: &Path,
    account: &str,
    after: i64,
    since: DateTime<Utc>,
    limit: usize,
) -> Result<(Vec<Mail>, i64), String> {
    let conn = index(dir)?;
    let inbox = format!("%://{account}/Inbox");
    let top: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(m.ROWID), 0) FROM messages m
             JOIN mailboxes mb ON mb.ROWID = m.mailbox
             WHERE mb.url LIKE ?1",
            [&inbox],
            |r| r.get(0),
        )
        .map_err(not_as_expected)?;
    let mut stmt = conn
        .prepare(&format!(
            "{SELECT} WHERE mb.url LIKE ?1 AND m.ROWID > ?2 AND m.date_received >= ?3
               AND coalesce(m.deleted, 0) = 0
             ORDER BY m.ROWID LIMIT ?4"
        ))
        .map_err(not_as_expected)?;
    let rows = stmt
        .query_map(
            params![inbox, after, since.timestamp(), limit as i64],
            mail_row,
        )
        .map_err(not_as_expected)?;
    let mut out: Vec<Mail> = rows.collect::<Result<_, _>>().map_err(not_as_expected)?;
    for m in &mut out {
        complete(&conn, dir, account, m, false)?;
    }
    Ok((out, top))
}

/// One message of the account by its `Message-ID` (as [`Mail::message_id`]
/// gives it, `rowid:<n>` too), in any of its mailboxes, with its body.
pub fn read_one(dir: &Path, account: &str, message_id: &str) -> Result<Option<Mail>, String> {
    let conn = index(dir)?;
    let folder = format!("%://{account}/%");
    let mut stmt = conn
        .prepare(&format!(
            "{SELECT} WHERE mb.url LIKE ?1 AND coalesce(m.deleted, 0) = 0
               AND (g.message_id_header IN (?2, '<' || ?2 || '>') OR 'rowid:' || m.ROWID = ?2)
             ORDER BY m.ROWID DESC LIMIT 1"
        ))
        .map_err(not_as_expected)?;
    let found = stmt
        .query_row(params![folder, message_id], mail_row)
        .optional()
        .map_err(not_as_expected)?;
    let Some(mut m) = found else {
        return Ok(None);
    };
    complete(&conn, dir, account, &mut m, true)?;
    Ok(Some(m))
}

/// The columns [`mail_row`] reads.
const SELECT: &str = "SELECT m.ROWID, g.message_id_header, m.date_received, a.address, a.comment,
         coalesce(m.subject_prefix, '') || coalesce(s.subject, ''), m.conversation_id,
         g.model_category, g.model_subcategory, g.model_high_impact, g.urgent,
         m.automated_conversation, m.unsubscribe_type
     FROM messages m
     JOIN mailboxes mb ON mb.ROWID = m.mailbox
     LEFT JOIN addresses a ON a.ROWID = m.sender
     LEFT JOIN subjects s ON s.ROWID = m.subject
     LEFT JOIN message_global_data g ON g.ROWID = m.global_message_id";

fn mail_row(r: &rusqlite::Row) -> rusqlite::Result<Mail> {
    Ok(Mail {
        rowid: r.get(0)?,
        message_id: r
            .get::<_, Option<String>>(1)?
            .map(|m| m.trim().trim_matches(['<', '>']).to_owned())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| format!("rowid:{}", r.get::<_, i64>(0).unwrap_or_default())),
        received_at: DateTime::from_timestamp(r.get::<_, Option<i64>>(2)?.unwrap_or(0), 0)
            .unwrap_or_default(),
        from: r.get::<_, Option<String>>(3)?.map(|email| Address {
            name: r
                .get::<_, Option<String>>(4)
                .ok()
                .flatten()
                .filter(|n| !n.is_empty()),
            email: email.to_lowercase(),
        }),
        to: Vec::new(),
        cc: Vec::new(),
        subject: r.get(5)?,
        conversation_id: r.get(6)?,
        apple: AppleCategory {
            category: r.get(7)?,
            subcategory: r.get(8)?,
            high_impact: r.get::<_, Option<i64>>(9)?.unwrap_or(0) != 0,
            urgent: r.get::<_, Option<i64>>(10)?.unwrap_or(0) != 0,
            automated: r.get(11)?,
            unsubscribe: r.get(12)?,
        },
        body: None,
        headers: BTreeMap::new(),
    })
}

/// Adds the recipients and, when its file is there, the body and headers.
/// `any_folder`: look beyond the Inbox (a message moved since).
fn complete(
    conn: &Connection,
    dir: &Path,
    account: &str,
    m: &mut Mail,
    any_folder: bool,
) -> Result<(), String> {
    let mut rcpt = conn
        .prepare_cached(
            "SELECT a.address, a.comment, r.type FROM recipients r
             JOIN addresses a ON a.ROWID = r.address
             WHERE r.message = ?1 ORDER BY r.type, r.position",
        )
        .map_err(not_as_expected)?;
    let list: Vec<(String, Option<String>, i64)> = rcpt
        .query_map([m.rowid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .and_then(|r| r.collect())
        .map_err(not_as_expected)?;
    for (email, name, kind) in list {
        let a = Address {
            name: name.filter(|n| !n.is_empty()),
            email: email.to_lowercase(),
        };
        match kind {
            0 => m.to.push(a),
            1 => m.cc.push(a),
            _ => {}
        }
    }
    if let Some(parsed) =
        find_emlx(&dir.join(account), m.rowid, any_folder).and_then(|p| read_emlx(&p))
    {
        m.body = Some(parsed.body);
        m.headers = parsed.headers;
    }
    Ok(())
}

/// The message file for `rowid` under the account folder: in the Inbox,
/// or with `any_folder` in any mailbox.
fn find_emlx(root: &Path, rowid: i64, any_folder: bool) -> Option<PathBuf> {
    let names = [format!("{rowid}.emlx"), format!("{rowid}.partial.emlx")];
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            let name = e.file_name();
            let name = name.to_string_lossy();
            if names.iter().any(|w| *w == name) {
                return Some(p);
            }
            // Messages live under `<mailbox>.mbox/<UUID>/Data/…/Messages`.
            if p.is_dir() && (any_folder || !name.ends_with(".mbox") || name == "Inbox.mbox") {
                stack.push(p);
            }
        }
    }
    None
}

/// Headers kept for the classifier's rules.
pub const KEPT_HEADERS: &[&str] = &[
    "list-id",
    "list-unsubscribe",
    "list-unsubscribe-post",
    "precedence",
    "auto-submitted",
];

/// The [`KEPT_HEADERS`] of a raw message, unfolded, names lowercased.
fn kept_headers(raw: &[u8]) -> BTreeMap<String, String> {
    let text = String::from_utf8_lossy(raw);
    let head = text
        .split("\r\n\r\n")
        .next()
        .and_then(|h| h.split("\n\n").next())
        .unwrap_or_default();
    let mut out = BTreeMap::new();
    let mut current: Option<(String, String)> = None;
    let mut keep = |c: Option<(String, String)>| {
        if let Some((n, v)) = c
            && KEPT_HEADERS.contains(&n.as_str())
        {
            out.entry(n).or_insert_with(|| v.trim().to_owned());
        }
    };
    for line in head.lines() {
        if line.starts_with([' ', '\t']) {
            if let Some((_, v)) = current.as_mut() {
                v.push(' ');
                v.push_str(line.trim());
            }
            continue;
        }
        keep(current.take());
        current = line
            .split_once(':')
            .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.to_owned()));
    }
    keep(current);
    out
}

/// What an `.emlx` file holds that the watcher reads.
#[derive(Debug, Clone, Default)]
pub struct Parsed {
    pub body: String,
    pub headers: BTreeMap<String, String>,
}

/// The plain-text body and bulk-mail headers of an `.emlx` file.
pub fn read_emlx(path: &Path) -> Option<Parsed> {
    let data = std::fs::read(path).ok()?;
    parse_emlx(&data)
}

fn parse_emlx(data: &[u8]) -> Option<Parsed> {
    let nl = data.iter().position(|b| *b == b'\n')?;
    let len: usize = std::str::from_utf8(&data[..nl]).ok()?.trim().parse().ok()?;
    let start = nl + 1;
    let raw = data.get(start..start + len).unwrap_or(&data[start..]);
    let message = mail_parser::MessageParser::default().parse(raw)?;
    let mut text = message
        .body_text(0)
        .map(|t| t.replace("\r\n", "\n").trim().to_owned())
        .unwrap_or_default();
    if text.len() > MAX_BODY {
        let mut end = MAX_BODY;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    let headers = kept_headers(raw);
    Some(Parsed {
        body: text,
        headers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store with Apple's tables, cut down to the columns read here.
    fn fake_store() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("Library/Mail/V10");
        std::fs::create_dir_all(dir.join("MailData")).unwrap();
        let conn = Connection::open(dir.join("MailData/Envelope Index")).unwrap();
        conn.execute_batch(
            "CREATE TABLE mailboxes (ROWID INTEGER PRIMARY KEY, url TEXT);
             CREATE TABLE addresses (ROWID INTEGER PRIMARY KEY, address TEXT, comment TEXT);
             CREATE TABLE subjects (ROWID INTEGER PRIMARY KEY, subject TEXT);
             CREATE TABLE messages (ROWID INTEGER PRIMARY KEY, global_message_id INTEGER,
                 sender INTEGER, subject_prefix TEXT, subject INTEGER, date_received INTEGER,
                 mailbox INTEGER, deleted INTEGER, conversation_id INTEGER,
                 automated_conversation INTEGER, unsubscribe_type INTEGER);
             CREATE TABLE message_global_data (ROWID INTEGER PRIMARY KEY, message_id_header TEXT,
                 model_category INTEGER, model_subcategory INTEGER, model_high_impact INTEGER,
                 urgent INTEGER);
             CREATE TABLE recipients (ROWID INTEGER PRIMARY KEY, message INTEGER, address INTEGER,
                 type INTEGER, position INTEGER);
             INSERT INTO mailboxes VALUES (1, 'ews://ACC/Inbox'), (2, 'ews://ACC/Sent%20Items'),
                 (3, 'imap://OTHER/INBOX');
             INSERT INTO addresses VALUES (1, 'Ada@Example.org', 'Ada Lovelace'),
                 (2, 'me@example.com', ''), (3, 'news@example.org', 'News');
             INSERT INTO subjects VALUES (1, 'Plan review'), (2, 'Weekly digest');
             INSERT INTO message_global_data VALUES (1, '<m1@example.org>', 0, 1, 0, 1),
                 (2, '<m2@example.org>', 3, 2, 0, 0);
             INSERT INTO messages VALUES
                 (10, 1, 1, 'Re: ', 1, 1763100000, 1, 0, 7, 0, 0),
                 (11, 2, 3, NULL, 2, 1763100100, 1, 0, 8, 2, 1),
                 (12, NULL, 1, NULL, 1, 1763100200, 2, 0, 9, 0, 0),
                 (13, NULL, 1, NULL, 1, 1000, 1, 0, 10, 0, 0);
             INSERT INTO recipients VALUES (1, 10, 2, 0, 0), (2, 10, 3, 1, 0);",
        )
        .unwrap();
        let msgs = dir.join("ACC/Inbox.mbox/UUID/Data/1/Messages");
        std::fs::create_dir_all(&msgs).unwrap();
        let raw = "From: Ada <ada@example.org>\r\nSubject: Plan review\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nCan you review the plan by Friday?\r\n";
        std::fs::write(
            msgs.join("10.emlx"),
            format!("{}\n{raw}<?xml version=\"1.0\"?><plist></plist>", raw.len()),
        )
        .unwrap();
        (tmp, dir)
    }

    #[test]
    fn reads_new_inbox_mail_with_bodies_and_apples_category() {
        let (_tmp, dir) = fake_store();
        let since = DateTime::from_timestamp(1_763_000_000, 0).unwrap();
        let (mail, top) = read_new(&dir, "ACC", 0, since, 100).unwrap();
        assert_eq!(top, 13, "the cursor covers the whole Inbox");
        assert_eq!(
            mail.iter().map(|m| m.rowid).collect::<Vec<_>>(),
            [10, 11],
            "Inbox only, received since, oldest row first"
        );
        let m = &mail[0];
        assert_eq!(m.message_id, "m1@example.org");
        assert_eq!(m.subject, "Re: Plan review");
        assert_eq!(m.from.as_ref().unwrap().email, "ada@example.org");
        assert_eq!(m.to[0].email, "me@example.com");
        assert_eq!(m.to[0].name, None);
        assert_eq!(m.cc[0].name.as_deref(), Some("News"));
        assert_eq!(m.apple.name(), Some("primary"));
        assert!(m.apple.urgent);
        assert_eq!(
            m.body.as_deref(),
            Some("Can you review the plan by Friday?")
        );
        assert_eq!(mail[1].apple.name(), Some("promotions"));
        assert_eq!(mail[1].body, None, "no file yet");

        let (again, _) = read_new(&dir, "ACC", top, since, 100).unwrap();
        assert!(again.is_empty(), "nothing after the cursor");
    }

    #[test]
    fn lists_accounts() {
        let (tmp, dir) = fake_store();
        let a = accounts(tmp.path(), &dir).unwrap();
        assert_eq!(a.len(), 2);
        assert_eq!(
            (a[0].id.as_str(), a[0].kind.as_str(), a[0].inbox),
            ("ACC", "ews", 3)
        );
        assert_eq!((a[1].id.as_str(), a[1].kind.as_str()), ("OTHER", "imap"));
        assert_eq!(store_dir(tmp.path()).unwrap(), dir);
    }

    #[test]
    fn html_bodies_become_text() {
        let raw = "Content-Type: text/html\r\n\r\n<p>Hello <b>there</b></p>";
        let emlx = format!("{}\n{raw}", raw.len());
        let text = parse_emlx(emlx.as_bytes()).unwrap().body;
        assert!(text.contains("Hello") && !text.contains("<p>"), "{text}");
        let raw = "List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\nPrecedence: bulk\r\n\r\nhi";
        let p = parse_emlx(format!("{}\n{raw}", raw.len()).as_bytes()).unwrap();
        assert_eq!(p.headers["precedence"], "bulk");
        assert!(p.headers.contains_key("list-unsubscribe-post"));
    }
}
