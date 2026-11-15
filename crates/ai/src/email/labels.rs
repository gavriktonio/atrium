//! What the scorer learns from (ADR 0033): each email's embedding, the
//! label it was given and by whom, and the user's corrections; and the
//! heads trained from them. The hub keeps a store for Gmail in its own
//! database, the app one for work mail on the Mac, with the same tables
//! ([`SCHEMA`]).

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, params};

use atrium_core::inbox::FeedbackReason;

use super::head::{Head, Row};
use super::{DecidedBy, Leaf};

/// The tables, for a migration (`email/0001_labels` on the hub).
pub const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS email_labels (
        key TEXT PRIMARY KEY,
        mailbox TEXT NOT NULL,
        embedding BLOB,
        leaf TEXT NOT NULL,
        decided_by TEXT NOT NULL,
        corrected TEXT,
        weight REAL NOT NULL DEFAULT 1,
        created_at TEXT NOT NULL,
        corrected_at TEXT
    );
    CREATE INDEX IF NOT EXISTS email_labels_mailbox ON email_labels (mailbox, created_at);
    CREATE TABLE IF NOT EXISTS email_heads (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        mailbox TEXT NOT NULL,
        head TEXT NOT NULL,
        rows INTEGER NOT NULL,
        holdout REAL,
        active INTEGER NOT NULL DEFAULT 0,
        created_at TEXT NOT NULL
    );";

/// A correction's weight: the user said so.
pub const STRONG: f32 = 5.0;
/// All of an email's items dismissed: a weaker "nothing to do".
pub const WEAK: f32 = 2.0;
/// A head is refit at most this often, unless this many labels came in.
const REFIT_EVERY: i64 = 24;
const REFIT_AFTER: i64 = 20;
/// The newest share of corrections held out to check a new head.
const HOLDOUT_SHARE: f64 = 0.2;
/// Rows trained on, newest first.
const MAX_ROWS: usize = 5000;

fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

fn from_blob(b: &[u8]) -> Vec<f32> {
    b.as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect()
}

/// Records how an email was decided. A later decision of the same email
/// replaces the label but keeps a correction.
pub fn record(
    conn: &Connection,
    key: &str,
    mailbox: &str,
    embedding: Option<&[f32]>,
    leaf: Leaf,
    by: DecidedBy,
    now: DateTime<Utc>,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO email_labels (key, mailbox, embedding, leaf, decided_by, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (key) DO UPDATE SET leaf = excluded.leaf, decided_by = excluded.decided_by,
             embedding = coalesce(excluded.embedding, email_labels.embedding)",
        params![
            key,
            mailbox,
            embedding.map(to_blob),
            leaf.as_str(),
            by.as_str(),
            ts(now)
        ],
    )?;
    Ok(())
}

/// The user's verdict on an email; answers whether it was recorded (the
/// email must have been decided first).
pub fn correct(
    conn: &Connection,
    key: &str,
    leaf: Leaf,
    weight: f32,
    now: DateTime<Utc>,
) -> rusqlite::Result<bool> {
    let n = conn.execute(
        "UPDATE email_labels SET corrected = ?2, weight = ?3, corrected_at = ?4
         WHERE key = ?1 AND (corrected IS NOT ?2 OR weight IS NOT ?3)",
        params![key, leaf.as_str(), weight, ts(now)],
    )?;
    Ok(n > 0)
}

/// What the user did with one email's items.
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    /// The email's key (`email:<mailbox>:<message id>`).
    pub key: String,
    /// Items accepted or completed.
    pub done: usize,
    pub dismissed: usize,
    /// Every item, whatever its state.
    pub total: usize,
    /// The reasons given when dismissing them (ADR 0034).
    pub reasons: Vec<FeedbackReason>,
}

/// Records what the user did as corrections: a skipped email promoted to
/// an item (`promoted`, keys) needed them; an accepted item says its label
/// was right. Every item dismissed says the email didn't need them, unless
/// a reason says otherwise: handled already or wrong details mean it did;
/// a reason given counts as strongly as an accepted item.
pub fn apply_outcomes(
    conn: &Connection,
    promoted: &[String],
    outcomes: &[Outcome],
    now: DateTime<Utc>,
) -> rusqlite::Result<()> {
    for key in promoted {
        correct(conn, key, Leaf::Ask, STRONG, now)?;
    }
    for o in outcomes {
        if o.done > 0 {
            let leaf = label_of(conn, &o.key)?
                .filter(|l| l.actionable())
                .unwrap_or(Leaf::Ask);
            correct(conn, &o.key, leaf, STRONG, now)?;
        } else if o.total > 0 && o.dismissed == o.total {
            let has = |r: FeedbackReason| o.reasons.contains(&r);
            let (leaf, weight) = if o.reasons.iter().any(|r| r.was_actionable()) {
                let leaf = label_of(conn, &o.key)?
                    .filter(|l| l.actionable())
                    .unwrap_or(Leaf::Ask);
                (leaf, STRONG)
            } else if has(FeedbackReason::Automated) {
                (Leaf::Notification, STRONG)
            } else if has(FeedbackReason::NotForMe) {
                (Leaf::Fyi, STRONG)
            } else {
                (Leaf::Fyi, WEAK)
            };
            correct(conn, &o.key, leaf, weight, now)?;
        }
    }
    Ok(())
}

/// The embedding an email was decided with, if it was.
pub fn embedding_of(conn: &Connection, key: &str) -> rusqlite::Result<Option<Vec<f32>>> {
    Ok(conn
        .query_row(
            "SELECT embedding FROM email_labels WHERE key = ?1 AND embedding IS NOT NULL",
            [key],
            |r| r.get::<_, Vec<u8>>(0),
        )
        .optional()?
        .map(|b| from_blob(&b)))
}

/// The label an email was given (before corrections), if it was decided.
pub fn label_of(conn: &Connection, key: &str) -> rusqlite::Result<Option<Leaf>> {
    Ok(conn
        .query_row("SELECT leaf FROM email_labels WHERE key = ?1", [key], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .and_then(|l| Leaf::parse(&l)))
}

/// The mailbox's rows to learn from, newest first: corrections, and what
/// rules and models decided. The head's own answers teach it nothing.
fn rows(conn: &Connection, mailbox: &str) -> rusqlite::Result<Vec<(Row, bool)>> {
    let mut stmt = conn.prepare(
        "SELECT embedding, coalesce(corrected, leaf), weight, corrected IS NOT NULL
         FROM email_labels
         WHERE mailbox = ?1 AND embedding IS NOT NULL
           AND (corrected IS NOT NULL OR decided_by <> 'scorer')
         ORDER BY created_at DESC LIMIT ?2",
    )?;
    let out = stmt
        .query_map(params![mailbox, MAX_ROWS as i64], |r| {
            Ok((
                r.get::<_, Vec<u8>>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, f64>(2)?,
                r.get::<_, bool>(3)?,
            ))
        })?
        .filter_map(|r| r.ok())
        .filter_map(|(blob, leaf, weight, corrected)| {
            Some((
                Row {
                    x: from_blob(&blob),
                    leaf: Leaf::parse(&leaf)?,
                    weight: weight as f32,
                },
                corrected,
            ))
        })
        .collect();
    Ok(out)
}

/// The mailbox's active head.
pub fn active_head(conn: &Connection, mailbox: &str) -> rusqlite::Result<Option<Head>> {
    Ok(conn
        .query_row(
            "SELECT head FROM email_heads WHERE mailbox = ?1 AND active = 1
             ORDER BY id DESC LIMIT 1",
            [mailbox],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|h| serde_json::from_str(&h).ok()))
}

/// Whether the head is a day old, or enough labels came in since.
pub fn refit_due(conn: &Connection, mailbox: &str, now: DateTime<Utc>) -> rusqlite::Result<bool> {
    let last: Option<String> = conn
        .query_row(
            "SELECT max(created_at) FROM email_heads WHERE mailbox = ?1",
            [mailbox],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(last) = last else {
        return Ok(true);
    };
    if last < ts(now - Duration::hours(REFIT_EVERY)) {
        return Ok(true);
    }
    let new: i64 = conn.query_row(
        "SELECT COUNT(*) FROM email_labels WHERE mailbox = ?1
           AND (created_at > ?2 OR corrected_at > ?2)",
        params![mailbox, last],
        |r| r.get(0),
    )?;
    Ok(new >= REFIT_AFTER)
}

/// What a refit did.
#[derive(Debug, Clone, PartialEq)]
pub struct Refit {
    pub rows: usize,
    pub holdout: Option<f32>,
    /// The new head replaced the old one.
    pub activated: bool,
}

/// Trains a new head on the mailbox's rows, holds out the newest fifth of
/// the corrections (of every row while there are few corrections), and
/// activates it unless it does worse than the active one on them. None
/// when there is too little to learn from.
pub fn refit(
    conn: &Connection,
    mailbox: &str,
    now: DateTime<Utc>,
) -> rusqlite::Result<Option<Refit>> {
    let all = rows(conn, mailbox)?;
    let plain: Vec<Row> = all.iter().map(|(r, _)| r.clone()).collect();
    if !Head::enough(&plain) {
        return Ok(None);
    }
    let corrected: Vec<usize> = (0..all.len()).filter(|i| all[*i].1).collect();
    let pool: Vec<usize> = if corrected.len() >= 10 {
        corrected
    } else {
        (0..all.len()).collect()
    };
    let held = ((pool.len() as f64 * HOLDOUT_SHARE).ceil() as usize).max(1);
    // Rows are newest first, so the first of the pool are the newest.
    let holdout_idx: std::collections::BTreeSet<usize> = pool.into_iter().take(held).collect();
    let (holdout, train): (Vec<_>, Vec<_>) = all
        .into_iter()
        .enumerate()
        .partition(|(i, _)| holdout_idx.contains(i));
    let train: Vec<Row> = train.into_iter().map(|(_, (r, _))| r).collect();
    let holdout: Vec<Row> = holdout.into_iter().map(|(_, (r, _))| r).collect();
    let Some(mut head) = Head::train(&train, now) else {
        return Ok(None);
    };
    head.holdout = head.accuracy(&holdout);
    let old = active_head(conn, mailbox)?.and_then(|h| h.accuracy(&holdout));
    let activated = match (head.holdout, old) {
        (Some(new), Some(old)) => new + 0.02 >= old,
        _ => true,
    };
    if activated {
        conn.execute(
            "UPDATE email_heads SET active = 0 WHERE mailbox = ?1",
            [mailbox],
        )?;
    }
    conn.execute(
        "INSERT INTO email_heads (mailbox, head, rows, holdout, active, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            mailbox,
            serde_json::to_string(&head).expect("a head serialises"),
            head.rows as i64,
            head.holdout,
            activated,
            ts(now)
        ],
    )?;
    // Keep the last ten heads.
    conn.execute(
        "DELETE FROM email_heads WHERE mailbox = ?1 AND active = 0 AND id NOT IN
             (SELECT id FROM email_heads WHERE mailbox = ?1 ORDER BY id DESC LIMIT 10)",
        [mailbox],
    )?;
    Ok(Some(Refit {
        rows: head.rows,
        holdout: head.holdout,
        activated,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::email::head::tests::rows as cluster_rows;

    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(SCHEMA).unwrap();
        c
    }

    #[test]
    fn records_corrects_and_refits() {
        let c = conn();
        let now = Utc::now();
        assert!(refit(&c, "personal", now).unwrap().is_none(), "nothing yet");
        for (i, r) in cluster_rows(60).iter().enumerate() {
            let at = now - Duration::minutes(60 - i as i64);
            record(
                &c,
                &format!("email:personal:{i}"),
                "personal",
                Some(&r.x),
                r.leaf,
                DecidedBy::Triage,
                at,
            )
            .unwrap();
        }
        // The head's own answers are not learned from.
        record(
            &c,
            "email:personal:h",
            "personal",
            Some(&[0.0; 8]),
            Leaf::Ask,
            DecidedBy::Scorer,
            now,
        )
        .unwrap();
        assert_eq!(label_of(&c, "email:personal:0").unwrap(), Some(Leaf::Ask));
        assert!(correct(&c, "email:personal:1", Leaf::Ask, STRONG, now).unwrap());
        assert!(
            !correct(&c, "email:personal:1", Leaf::Ask, STRONG, now).unwrap(),
            "same again"
        );
        assert!(!correct(&c, "email:personal:none", Leaf::Ask, STRONG, now).unwrap());
        // Re-deciding keeps the correction.
        record(
            &c,
            "email:personal:1",
            "personal",
            None,
            Leaf::Newsletter,
            DecidedBy::Rule,
            now,
        )
        .unwrap();
        let (leaf, weight): (String, f64) = c
            .query_row(
                "SELECT coalesce(corrected, leaf), weight FROM email_labels WHERE key = 'email:personal:1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((leaf.as_str(), weight), ("ask", 5.0));

        assert!(refit_due(&c, "personal", now).unwrap());
        let r = refit(&c, "personal", now).unwrap().unwrap();
        assert!(r.activated);
        assert_eq!(r.rows, 48, "60 rows, 12 held out, the head's own left out");
        assert!(r.holdout.unwrap() >= 0.8, "{r:?}");
        let head = active_head(&c, "personal").unwrap().unwrap();
        assert!(head.trusted());
        assert!(!refit_due(&c, "personal", now).unwrap());
        assert!(refit_due(&c, "personal", now + Duration::hours(25)).unwrap());
        assert!(
            active_head(&c, "work").unwrap().is_none(),
            "mailboxes learn apart"
        );
    }

    #[test]
    fn dismissal_reasons_decide_the_correction() {
        let c = conn();
        let now = Utc::now();
        let cases = [
            ("plain", vec![], Leaf::Fyi, WEAK),
            (
                "not-mine",
                vec![FeedbackReason::NotForMe],
                Leaf::Fyi,
                STRONG,
            ),
            (
                "bot",
                vec![FeedbackReason::Automated],
                Leaf::Notification,
                STRONG,
            ),
            (
                "handled",
                vec![FeedbackReason::AlreadyDone],
                Leaf::Meeting,
                STRONG,
            ),
            (
                "details",
                vec![FeedbackReason::NotForMe, FeedbackReason::WrongDetails],
                Leaf::Meeting,
                STRONG,
            ),
        ];
        let mut outcomes = Vec::new();
        for (key, reasons, _, _) in &cases {
            record(
                &c,
                key,
                "m",
                Some(&[0.0]),
                Leaf::Meeting,
                DecidedBy::Triage,
                now,
            )
            .unwrap();
            outcomes.push(Outcome {
                key: (*key).into(),
                dismissed: 1,
                total: 1,
                reasons: reasons.clone(),
                ..Default::default()
            });
        }
        apply_outcomes(&c, &[], &outcomes, now).unwrap();
        for (key, _, leaf, weight) in cases {
            let got: (String, f32) = c
                .query_row(
                    "SELECT corrected, weight FROM email_labels WHERE key = ?1",
                    [key],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(got, (leaf.as_str().to_owned(), weight), "{key}");
        }
        assert_eq!(embedding_of(&c, "plain").unwrap(), Some(vec![0.0]));
        assert_eq!(embedding_of(&c, "missing").unwrap(), None);
    }

    #[test]
    fn embeddings_round_trip() {
        let v = vec![0.25f32, -1.5, 3.0];
        assert_eq!(from_blob(&to_blob(&v)), v);
    }
}
