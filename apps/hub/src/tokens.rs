//! Per-client API tokens with scopes. Each client (the edge app, coding
//! agents, Hermes) gets its own token, so access can be narrowed, revoked and
//! audited per client. Tailscale stays the outer wall.
//!
//! Tokens are `lh_` + 32 random bytes (base64url). They are high-entropy, so
//! only a plain SHA-256 of each is stored, next to a short prefix for display.
//! The plaintext is printed once, when the token is created.
//!
//! The legacy token named by `hub.api_token_env` authenticates as
//! [`LEGACY_PRINCIPAL`] with scope `*`.

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use atrium_core::config::Config;
use atrium_store::{Db, Migration};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use clap::Subcommand;
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};

/// Names are unique among tokens that are not revoked, so a client's token
/// can be rotated by revoking it and creating a new one with the same name.
pub const MIGRATIONS: &[Migration] = &[Migration {
    name: "tokens/0001_init",
    sql: "CREATE TABLE api_tokens (
              id INTEGER PRIMARY KEY,
              name TEXT NOT NULL,
              prefix TEXT NOT NULL,
              token_sha256 TEXT NOT NULL UNIQUE,
              scopes TEXT NOT NULL,
              created_at TEXT NOT NULL,
              last_used_at TEXT,
              revoked_at TEXT,
              expires_at TEXT
          );
          CREATE UNIQUE INDEX api_tokens_active_name ON api_tokens (name)
              WHERE revoked_at IS NULL;",
}];

/// The principal for the `hub.api_token_env` token.
pub const LEGACY_PRINCIPAL: &str = "api_token_env";
/// The actor recorded for writes made from the command line.
pub const CLI_ACTOR: &str = "cli";

const TOKEN_PREFIX: &str = "lh_";
/// Characters of the token shown in listings: `lh_` and 6 of the secret.
const DISPLAY_LEN: usize = 9;
/// How often `last_used_at` is written for one token.
const LAST_USED_EVERY: Duration = Duration::from_secs(60);

/// What a token may do. `tasks:*` scopes without an account cover every
/// account; `tasks:write` does not imply `tasks:read`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Scope {
    /// `*`: everything.
    All,
    /// `tasks:read` or `tasks:read:<account>`.
    TasksRead(Option<String>),
    /// `tasks:write` or `tasks:write:<account>`: task writes through the outbox.
    TasksWrite(Option<String>),
    /// `suggestions:write`: create suggestions.
    SuggestionsWrite,
    /// `suggestions:review`: list, get, accept and dismiss suggestions.
    SuggestionsReview,
    /// `inbox:read`: list and get inbox items and the Skipped log (ADR 0030).
    InboxRead,
    /// `inbox:add`: add inbox items, log skipped email, and complete or
    /// return items handed off. Covers `inbox:read`.
    InboxAdd,
    /// `inbox:review`: what the user does with items: accept, dismiss,
    /// snooze, hand off, push and process notes, promote skipped email.
    InboxReview,
    /// `capture`: form options, captures and the debug model input.
    Capture,
    /// `search`: knowledge base search.
    Search,
    /// `events`: the live event stream.
    Events,
    /// `meetings:read` or `meetings:read:<account>`: calendar entries of a
    /// Notion or Google account (ADR 0016).
    MeetingsRead(Option<String>),
    /// `meetings:write` or `meetings:write:<account>`: calendar writes
    /// through the outbox.
    MeetingsWrite(Option<String>),
    /// `messages:read` or `messages:read:<account>`: email the hub read
    /// from a mailbox (M8), bodies included.
    MessagesRead(Option<String>),
    /// `knowledge:write` or `knowledge:write:<account>`: create, change,
    /// move and trash knowledge documents through the outbox (ADR 0040).
    /// Only `*` covers it: no task scope does, so older tokens never gain
    /// it.
    KnowledgeWrite(Option<String>),
}

fn valid_account(a: &str) -> bool {
    !a.is_empty()
        && a.len() <= 64
        && a.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

impl FromStr for Scope {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let account = |a: &str| {
            if valid_account(a) {
                Ok(Some(a.to_owned()))
            } else {
                Err(format!("bad account {a:?} in scope {s:?}"))
            }
        };
        Ok(match s {
            "*" => Self::All,
            "tasks:read" => Self::TasksRead(None),
            "tasks:write" => Self::TasksWrite(None),
            "suggestions:write" => Self::SuggestionsWrite,
            "suggestions:review" => Self::SuggestionsReview,
            "inbox:read" => Self::InboxRead,
            "inbox:add" => Self::InboxAdd,
            "inbox:review" => Self::InboxReview,
            "capture" => Self::Capture,
            "search" => Self::Search,
            "events" => Self::Events,
            "meetings:read" => Self::MeetingsRead(None),
            "meetings:write" => Self::MeetingsWrite(None),
            "messages:read" => Self::MessagesRead(None),
            "knowledge:write" => Self::KnowledgeWrite(None),
            _ => {
                if let Some(a) = s.strip_prefix("tasks:read:") {
                    Self::TasksRead(account(a)?)
                } else if let Some(a) = s.strip_prefix("tasks:write:") {
                    Self::TasksWrite(account(a)?)
                } else if let Some(a) = s.strip_prefix("meetings:read:") {
                    Self::MeetingsRead(account(a)?)
                } else if let Some(a) = s.strip_prefix("meetings:write:") {
                    Self::MeetingsWrite(account(a)?)
                } else if let Some(a) = s.strip_prefix("messages:read:") {
                    Self::MessagesRead(account(a)?)
                } else if let Some(a) = s.strip_prefix("knowledge:write:") {
                    Self::KnowledgeWrite(account(a)?)
                } else {
                    return Err(format!(
                        "unknown scope {s:?} (known: *, tasks:read[:<account>], \
                         tasks:write[:<account>], suggestions:write, suggestions:review, \
                         inbox:read, inbox:add, inbox:review, \
                         capture, search, events, meetings:read[:<account>], \
                         meetings:write[:<account>], messages:read[:<account>], \
                         knowledge:write[:<account>])"
                    ));
                }
            }
        })
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::All => f.write_str("*"),
            Self::TasksRead(None) => f.write_str("tasks:read"),
            Self::TasksRead(Some(a)) => write!(f, "tasks:read:{a}"),
            Self::TasksWrite(None) => f.write_str("tasks:write"),
            Self::TasksWrite(Some(a)) => write!(f, "tasks:write:{a}"),
            Self::SuggestionsWrite => f.write_str("suggestions:write"),
            Self::SuggestionsReview => f.write_str("suggestions:review"),
            Self::InboxRead => f.write_str("inbox:read"),
            Self::InboxAdd => f.write_str("inbox:add"),
            Self::InboxReview => f.write_str("inbox:review"),
            Self::Capture => f.write_str("capture"),
            Self::Search => f.write_str("search"),
            Self::Events => f.write_str("events"),
            Self::MeetingsRead(None) => f.write_str("meetings:read"),
            Self::MeetingsRead(Some(a)) => write!(f, "meetings:read:{a}"),
            Self::MeetingsWrite(None) => f.write_str("meetings:write"),
            Self::MeetingsWrite(Some(a)) => write!(f, "meetings:write:{a}"),
            Self::MessagesRead(None) => f.write_str("messages:read"),
            Self::MessagesRead(Some(a)) => write!(f, "messages:read:{a}"),
            Self::KnowledgeWrite(None) => f.write_str("knowledge:write"),
            Self::KnowledgeWrite(Some(a)) => write!(f, "knowledge:write:{a}"),
        }
    }
}

impl Scope {
    /// Whether holding `self` grants `wanted`. An account-wide `tasks:read`
    /// covers `tasks:read:<any>`, but not the other way round. The
    /// suggestion scopes from before inbox items cover their inbox ones, so
    /// older tokens keep working (ADR 0030).
    pub fn covers(&self, wanted: &Scope) -> bool {
        match (self, wanted) {
            (Self::All, _) => true,
            (Self::SuggestionsWrite, Self::InboxAdd | Self::InboxRead)
            | (Self::SuggestionsReview, Self::InboxReview | Self::InboxRead)
            | (Self::InboxReview | Self::InboxAdd, Self::InboxRead) => true,
            (Self::TasksRead(None), Self::TasksRead(_))
            | (Self::TasksWrite(None), Self::TasksWrite(_))
            | (Self::MeetingsRead(None), Self::MeetingsRead(_))
            | (Self::MeetingsWrite(None), Self::MeetingsWrite(_))
            | (Self::MessagesRead(None), Self::MessagesRead(_))
            | (Self::KnowledgeWrite(None), Self::KnowledgeWrite(_)) => true,
            _ => self == wanted,
        }
    }
}

/// A missing scope; the API answers 403 with this message.
#[derive(Debug)]
pub struct Forbidden {
    pub principal: String,
    pub scope: Scope,
}

impl fmt::Display for Forbidden {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "token {:?} lacks the scope {}",
            self.principal, self.scope
        )
    }
}

impl std::error::Error for Forbidden {}

/// Who is calling the API, and what they may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    /// The token's name; recorded as the actor of the caller's writes.
    pub name: String,
    pub scopes: Vec<Scope>,
}

impl Principal {
    /// The `hub.api_token_env` token: scope `*`.
    pub fn legacy() -> Self {
        Self {
            name: LEGACY_PRINCIPAL.into(),
            scopes: vec![Scope::All],
        }
    }

    pub fn allows(&self, scope: &Scope) -> bool {
        self.scopes.iter().any(|s| s.covers(scope))
    }

    pub fn require(&self, scope: &Scope) -> Result<(), Forbidden> {
        if self.allows(scope) {
            Ok(())
        } else {
            Err(Forbidden {
                principal: self.name.clone(),
                scope: scope.clone(),
            })
        }
    }

    /// The accounts out of `all` whose tasks the caller may read.
    #[allow(dead_code, reason = "for the task routes and MCP tools")]
    pub fn readable_accounts<I>(&self, all: I) -> Vec<String>
    where
        I: IntoIterator,
        I::Item: AsRef<str>,
    {
        self.accounts(all, |a| Scope::TasksRead(Some(a)))
    }

    /// The accounts out of `all` whose calendar entries the caller may read.
    pub fn meeting_accounts<I>(&self, all: I) -> Vec<String>
    where
        I: IntoIterator,
        I::Item: AsRef<str>,
    {
        self.accounts(all, |a| Scope::MeetingsRead(Some(a)))
    }

    /// The accounts out of `all` the caller may write tasks to.
    #[allow(dead_code, reason = "for the task routes and MCP tools")]
    pub fn writable_accounts<I>(&self, all: I) -> Vec<String>
    where
        I: IntoIterator,
        I::Item: AsRef<str>,
    {
        self.accounts(all, |a| Scope::TasksWrite(Some(a)))
    }

    #[allow(dead_code, reason = "for the task routes and MCP tools")]
    fn accounts<I>(&self, all: I, scope: impl Fn(String) -> Scope) -> Vec<String>
    where
        I: IntoIterator,
        I::Item: AsRef<str>,
    {
        all.into_iter()
            .map(|a| a.as_ref().to_owned())
            .filter(|a| self.allows(&scope(a.clone())))
            .collect()
    }
}

/// A stored token, without its secret.
#[derive(Debug, Clone)]
pub struct TokenInfo {
    pub name: String,
    /// The token's first characters, e.g. `lh_Ab3dEf`. Not secret.
    pub prefix: String,
    pub scopes: Vec<Scope>,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
}

/// A new token. `token` is the only copy of the plaintext.
pub struct Created {
    pub token: String,
    pub info: TokenInfo,
}

fn sha256_hex(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn new_token() -> anyhow::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    Ok(format!("{TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes)))
}

fn valid_name(n: &str) -> bool {
    n.len() <= 64
        && n.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
}

fn parse_time(s: Option<String>) -> anyhow::Result<Option<DateTime<Utc>>> {
    s.map(|s| Ok(DateTime::parse_from_rfc3339(&s)?.with_timezone(&Utc)))
        .transpose()
}

/// Scopes as stored. A scope this build does not know grants nothing.
fn decode_scopes(json: &str) -> Vec<Scope> {
    let names: Vec<String> = serde_json::from_str(json).unwrap_or_default();
    names
        .iter()
        .filter_map(|s| match s.parse() {
            Ok(scope) => Some(scope),
            Err(e) => {
                tracing::warn!(error = %e, "ignoring a stored scope");
                None
            }
        })
        .collect()
}

#[derive(Clone)]
pub struct Store {
    db: Db,
    /// When `last_used_at` was last written, per token id.
    last_used: Arc<Mutex<HashMap<i64, Instant>>>,
}

type RawInfo = (
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

impl Store {
    pub fn new(db: Db) -> Self {
        Self {
            db,
            last_used: Arc::default(),
        }
    }

    /// Creates a token. Names are lowercase (`[a-z0-9][a-z0-9._-]*`) and
    /// unique among tokens that are not revoked.
    pub fn create(
        &self,
        name: &str,
        scopes: &[Scope],
        expires_at: Option<DateTime<Utc>>,
    ) -> anyhow::Result<Created> {
        if !valid_name(name) {
            bail!("token names are 1-64 characters of a-z, 0-9, '-', '_' and '.'");
        }
        if name == LEGACY_PRINCIPAL || name == CLI_ACTOR {
            bail!("{name:?} is reserved");
        }
        if scopes.is_empty() {
            bail!("a token needs at least one scope");
        }
        let token = new_token()?;
        let info = TokenInfo {
            name: name.to_owned(),
            prefix: token[..DISPLAY_LEN].to_owned(),
            scopes: scopes.to_vec(),
            created_at: Utc::now(),
            last_used_at: None,
            revoked_at: None,
            expires_at,
        };
        let scope_names: Vec<String> = scopes.iter().map(Scope::to_string).collect();
        let inserted = self.db.conn()?.execute(
            "INSERT INTO api_tokens (name, prefix, token_sha256, scopes, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                info.name,
                info.prefix,
                sha256_hex(&token),
                serde_json::to_string(&scope_names)?,
                info.created_at.to_rfc3339(),
                expires_at.map(|t| t.to_rfc3339()),
            ],
        );
        match inserted {
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                bail!("a token named {name:?} already exists; revoke it first")
            }
            r => r?,
        };
        Ok(Created { token, info })
    }

    /// Every token, revoked ones too, oldest first. No secrets.
    pub fn list(&self) -> anyhow::Result<Vec<TokenInfo>> {
        let conn = self.db.conn()?;
        let mut stmt = conn.prepare(
            "SELECT name, prefix, scopes, created_at, last_used_at, revoked_at, expires_at
             FROM api_tokens ORDER BY id",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<RawInfo>>>()?;
        rows.into_iter()
            .map(|(name, prefix, scopes, created, used, revoked, expires)| {
                Ok(TokenInfo {
                    name,
                    prefix,
                    scopes: decode_scopes(&scopes),
                    created_at: parse_time(Some(created))?.context("created_at")?,
                    last_used_at: parse_time(used)?,
                    revoked_at: parse_time(revoked)?,
                    expires_at: parse_time(expires)?,
                })
            })
            .collect()
    }

    /// Revokes the active token called `name`. Returns false if there is none.
    /// Takes effect on the next request.
    /// Adds scopes to an active token; returns its scopes afterwards, or
    /// None when there is no active token by that name.
    pub fn grant(&self, name: &str, add: &[Scope]) -> anyhow::Result<Option<Vec<Scope>>> {
        let conn = self.db.conn()?;
        let current: Option<String> = conn
            .query_row(
                "SELECT scopes FROM api_tokens WHERE name = ?1 AND revoked_at IS NULL",
                [name],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current) = current else {
            return Ok(None);
        };
        let mut scopes = decode_scopes(&current);
        for s in add {
            if !scopes.contains(s) {
                scopes.push(s.clone());
            }
        }
        let names: Vec<String> = scopes.iter().map(Scope::to_string).collect();
        conn.execute(
            "UPDATE api_tokens SET scopes = ?2 WHERE name = ?1 AND revoked_at IS NULL",
            params![name, serde_json::to_string(&names)?],
        )?;
        Ok(Some(scopes))
    }

    pub fn revoke(&self, name: &str) -> anyhow::Result<bool> {
        let n = self.db.conn()?.execute(
            "UPDATE api_tokens SET revoked_at = ?2 WHERE name = ?1 AND revoked_at IS NULL",
            params![name, Utc::now().to_rfc3339()],
        )?;
        Ok(n > 0)
    }

    /// The principal for a presented token, or None for an unknown, revoked
    /// or expired one. Looked up on every request, so revocation is immediate.
    pub fn authenticate(&self, token: &str) -> anyhow::Result<Option<Principal>> {
        if !token.starts_with(TOKEN_PREFIX) {
            return Ok(None);
        }
        let now = Utc::now();
        let row: Option<(i64, String, String, Option<String>)> = self
            .db
            .conn()?
            .query_row(
                "SELECT id, name, scopes, expires_at FROM api_tokens
                 WHERE token_sha256 = ?1 AND revoked_at IS NULL",
                [sha256_hex(token)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((id, name, scopes, expires_at)) = row else {
            return Ok(None);
        };
        if parse_time(expires_at)?.is_some_and(|t| t <= now) {
            return Ok(None);
        }
        self.touch(id, now)?;
        Ok(Some(Principal {
            name,
            scopes: decode_scopes(&scopes),
        }))
    }

    /// Records the use, at most once per [`LAST_USED_EVERY`] per token.
    fn touch(&self, id: i64, now: DateTime<Utc>) -> anyhow::Result<()> {
        {
            let mut seen = self.last_used.lock().expect("last_used lock");
            let due = seen.get(&id).is_none_or(|t| t.elapsed() >= LAST_USED_EVERY);
            if !due {
                return Ok(());
            }
            seen.insert(id, Instant::now());
        }
        self.db.conn()?.execute(
            "UPDATE api_tokens SET last_used_at = ?2 WHERE id = ?1",
            params![id, now.to_rfc3339()],
        )?;
        Ok(())
    }
}

/// `atrium-hub token ...`
#[derive(Subcommand)]
pub enum TokenCommand {
    /// Create a token for one client and print it (once).
    Create {
        /// The client's name, e.g. `hermes` or `mac-claude-code`. Recorded
        /// as the actor of its writes.
        name: String,
        /// A scope: *, tasks:read[:<account>], tasks:write[:<account>],
        /// suggestions:write, suggestions:review, capture, search, events,
        /// meetings:read[:<account>], meetings:write[:<account>],
        /// knowledge:write[:<account>].
        #[arg(long = "scope", required = true)]
        scopes: Vec<Scope>,
        /// Let the token expire after this many days.
        #[arg(long)]
        expires_days: Option<u32>,
        /// Also print an `atrium://pair` link and its QR code for the Atrium
        /// app, with the hub address as the device reaches it, e.g.
        /// `http://hermes-live:7410`.
        #[arg(long, value_name = "HUB_URL")]
        qr: Option<String>,
    },
    /// List tokens (no secrets).
    List,
    /// Add scopes to an existing token (e.g. `meetings:read` for a paired
    /// device). Takes effect on the next request.
    Grant {
        name: String,
        #[arg(long = "scope", required = true)]
        scopes: Vec<Scope>,
    },
    /// Revoke a token by name. Takes effect on the next request.
    Revoke { name: String },
}

/// Percent-encodes a query value.
fn query_value(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The link the Atrium app pairs with (`apps/edge/app/src/link.rs`).
fn pairing_link(hub: &str, token: &str) -> String {
    format!(
        "atrium://pair?hub={}&token={}",
        query_value(hub.trim_end_matches('/')),
        query_value(token)
    )
}

/// A QR code in block characters, light on dark like a terminal.
fn qr_code(text: &str) -> anyhow::Result<String> {
    use qrcode::render::unicode::Dense1x2;
    let code = qrcode::QrCode::new(text.as_bytes())?;
    Ok(code
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        .build())
}

fn fmt_time(t: Option<DateTime<Utc>>) -> String {
    t.map_or_else(|| "-".into(), |t| t.format("%Y-%m-%d %H:%M").to_string())
}

/// Refuses scopes for accounts the config does not have; warns about write
/// scopes for read-only accounts.
fn check_scopes(config: &Config, scopes: &[Scope]) -> anyhow::Result<()> {
    for s in scopes {
        match s {
            Scope::TasksRead(Some(a))
            | Scope::TasksWrite(Some(a))
            | Scope::KnowledgeWrite(Some(a)) => {
                let Some(account) = config.notion.iter().find(|n| &n.id == a) else {
                    bail!("scope {s}: no notion account {a:?} in the config");
                };
                if matches!(s, Scope::TasksWrite(_) | Scope::KnowledgeWrite(_)) && !account.writable
                {
                    eprintln!("warning: notion account {a:?} is read-only; {s} allows nothing yet");
                }
            }
            Scope::MeetingsRead(Some(a)) | Scope::MeetingsWrite(Some(a)) => {
                let notion = config
                    .notion
                    .iter()
                    .find(|n| &n.id == a)
                    .map(|n| n.writable);
                let google = config
                    .google
                    .iter()
                    .find(|g| &g.id == a)
                    .map(|g| g.writable);
                if notion.is_none() && google.is_none() {
                    bail!("scope {s}: no notion or google account {a:?} in the config");
                }
                if matches!(s, Scope::MeetingsWrite(_))
                    && notion != Some(true)
                    && google != Some(true)
                {
                    eprintln!("warning: account {a:?} is read-only; {s} allows nothing yet");
                }
            }
            Scope::MessagesRead(Some(a)) if !config.gmail.iter().any(|g| &g.id == a) => {
                bail!("scope {s}: no gmail account {a:?} in the config");
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn run(config: &Config, db: &Db, cmd: TokenCommand) -> anyhow::Result<()> {
    let store = Store::new(db.clone());
    match cmd {
        TokenCommand::Create {
            name,
            scopes,
            expires_days,
            qr,
        } => {
            if let Some(url) = &qr
                && !(url.starts_with("http://") || url.starts_with("https://"))
            {
                bail!("--qr {url:?}: give the hub's address, e.g. http://hermes-live:7410");
            }
            check_scopes(config, &scopes)?;
            let expires_at = expires_days.map(|d| Utc::now() + chrono::Duration::days(d.into()));
            let created = store.create(&name, &scopes, expires_at)?;
            eprintln!(
                "created token {:?} ({}), scopes: {}, expires: {}",
                created.info.name,
                created.info.prefix,
                scopes
                    .iter()
                    .map(Scope::to_string)
                    .collect::<Vec<_>>()
                    .join(" "),
                fmt_time(expires_at),
            );
            eprintln!("store it now; it will not be shown again:");
            println!("{}", created.token);
            if let Some(url) = qr {
                let link = pairing_link(&url, &created.token);
                println!("\n{}\n{link}", qr_code(&link)?);
                eprintln!(
                    "scan it with the phone's camera, or paste the link in Atrium → Connection"
                );
            }
        }
        TokenCommand::List => {
            println!(
                "{:<24} {:<10} {:<16} {:<16} {:<16} scopes",
                "name", "prefix", "created", "last used", "expires"
            );
            for t in store.list()? {
                let expires = match t.revoked_at {
                    Some(r) => format!("revoked {}", fmt_time(Some(r))),
                    None => fmt_time(t.expires_at),
                };
                println!(
                    "{:<24} {:<10} {:<16} {:<16} {:<16} {}",
                    t.name,
                    t.prefix,
                    fmt_time(Some(t.created_at)),
                    fmt_time(t.last_used_at),
                    expires,
                    t.scopes
                        .iter()
                        .map(Scope::to_string)
                        .collect::<Vec<_>>()
                        .join(" ")
                );
            }
        }
        TokenCommand::Grant { name, scopes } => {
            check_scopes(config, &scopes)?;
            let Some(all) = store.grant(&name, &scopes)? else {
                bail!("no active token named {name:?}");
            };
            let names: Vec<String> = all.iter().map(Scope::to_string).collect();
            println!("{name:?} now has: {}", names.join(" "));
        }
        TokenCommand::Revoke { name } => {
            if !store.revoke(&name)? {
                bail!("no active token named {name:?}");
            }
            println!("revoked {name:?}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {

    #[test]
    fn pairing_links_encode_the_hub_and_token() {
        let link = pairing_link("http://hermes-live:7410/", "atr_ab+c");
        assert_eq!(
            link,
            "atrium://pair?hub=http%3A%2F%2Fhermes-live%3A7410&token=atr_ab%2Bc"
        );
        assert!(qr_code(&link).unwrap().lines().count() > 10);
    }
    use super::*;

    fn store() -> Store {
        let db = Db::open_in_memory().unwrap();
        db.migrate(MIGRATIONS).unwrap();
        Store::new(db)
    }

    fn scopes(s: &[&str]) -> Vec<Scope> {
        s.iter().map(|s| s.parse().unwrap()).collect()
    }

    #[test]
    fn meeting_scopes_parse_cover_and_can_be_granted() {
        for s in [
            "meetings:read",
            "meetings:read:work",
            "meetings:write",
            "meetings:write:personal",
        ] {
            assert_eq!(s.parse::<Scope>().unwrap().to_string(), s);
        }
        let p = principal(&["meetings:read", "meetings:write:personal"]);
        assert_eq!(
            p.meeting_accounts(["work", "personal"]),
            ["work", "personal"]
        );
        assert!(p.allows(&Scope::MeetingsWrite(Some("personal".into()))));
        assert!(!p.allows(&Scope::MeetingsWrite(Some("work".into()))));
        assert!(!p.allows(&Scope::TasksRead(Some("work".into()))));

        let store = store();
        store
            .create("pixel", &scopes(&["tasks:read"]), None)
            .unwrap();
        let all = store
            .grant("pixel", &scopes(&["meetings:read", "tasks:read"]))
            .unwrap()
            .unwrap();
        assert_eq!(all, scopes(&["tasks:read", "meetings:read"]));
        assert_eq!(store.list().unwrap()[0].scopes, all);
        assert!(
            store
                .grant("nobody", &scopes(&["events"]))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn knowledge_write_is_its_own_scope_that_no_older_scope_covers() {
        for s in ["knowledge:write", "knowledge:write:personal"] {
            assert_eq!(s.parse::<Scope>().unwrap().to_string(), s);
        }
        let write = |a: &str| Scope::KnowledgeWrite(Some(a.into()));
        let p = principal(&["knowledge:write:personal"]);
        assert!(p.allows(&write("personal")));
        assert!(!p.allows(&write("work")));
        assert!(principal(&["knowledge:write"]).allows(&write("work")));
        // Tokens made before it existed gain nothing.
        let old = principal(&["tasks:read", "tasks:write", "search", "suggestions:write"]);
        assert!(!old.allows(&write("personal")));
        assert!(!old.allows(&Scope::KnowledgeWrite(None)));
        assert!(principal(&["*"]).allows(&write("personal")));
        assert!("knowledge:read".parse::<Scope>().is_err());
    }

    fn principal(s: &[&str]) -> Principal {
        Principal {
            name: "t".into(),
            scopes: scopes(s),
        }
    }

    #[test]
    fn scopes_round_trip() {
        for s in [
            "*",
            "tasks:read",
            "tasks:read:personal",
            "tasks:write",
            "tasks:write:work",
            "suggestions:write",
            "suggestions:review",
            "capture",
            "search",
            "events",
            "messages:read",
            "messages:read:personal",
        ] {
            assert_eq!(s.parse::<Scope>().unwrap().to_string(), s);
        }
        assert_eq!(
            "tasks:write:work".parse::<Scope>().unwrap(),
            Scope::TasksWrite(Some("work".into()))
        );
    }

    #[test]
    fn unknown_scopes_are_rejected() {
        for s in [
            "",
            "tasks",
            "tasks:read:",
            "tasks:read:a:b",
            "tasks:read:has space",
            "tasks:delete",
            "capture:work",
            "admin",
            "**",
        ] {
            assert!(s.parse::<Scope>().is_err(), "{s:?}");
        }
    }

    #[test]
    fn scope_matching() {
        let read_work = Scope::TasksRead(Some("work".into()));
        let write_work = Scope::TasksWrite(Some("work".into()));
        let read_all = Scope::TasksRead(None);

        let p = principal(&["tasks:read"]);
        assert!(p.allows(&read_work) && p.allows(&read_all));
        assert!(!p.allows(&write_work));

        let p = principal(&["tasks:read:work"]);
        assert!(p.allows(&read_work));
        assert!(!p.allows(&read_all), "one account does not cover all");
        assert!(!p.allows(&Scope::TasksRead(Some("personal".into()))));

        let p = principal(&["tasks:write:work"]);
        assert!(p.allows(&write_work));
        assert!(!p.allows(&read_work), "write does not imply read");

        let p = principal(&["*"]);
        assert!(p.allows(&write_work) && p.allows(&read_all) && p.allows(&Scope::Events));
        assert!(Principal::legacy().allows(&Scope::Capture));

        let p = principal(&["capture"]);
        assert!(p.allows(&Scope::Capture));
        assert!(!p.allows(&Scope::SuggestionsReview));
        let err = p.require(&Scope::SuggestionsReview).unwrap_err();
        assert_eq!(
            err.to_string(),
            "token \"t\" lacks the scope suggestions:review"
        );

        // The suggestion scopes cover the inbox ones; agents still cannot
        // review.
        let agent = principal(&["suggestions:write"]);
        assert!(agent.allows(&Scope::InboxAdd) && agent.allows(&Scope::InboxRead));
        assert!(!agent.allows(&Scope::InboxReview));
        let edge = principal(&["suggestions:review"]);
        assert!(edge.allows(&Scope::InboxReview) && edge.allows(&Scope::InboxRead));
        assert!(!edge.allows(&Scope::InboxAdd));
        let p = principal(&["inbox:review"]);
        assert!(p.allows(&Scope::InboxRead) && !p.allows(&Scope::SuggestionsReview));
        let p = principal(&["inbox:add"]);
        assert!(p.allows(&Scope::InboxRead) && !p.allows(&Scope::InboxReview));
        assert_eq!("inbox:add".parse::<Scope>().unwrap(), Scope::InboxAdd);
    }

    #[test]
    fn account_allow_lists() {
        let all = ["personal", "work", "side"];
        let p = principal(&["tasks:read:work", "tasks:read:side", "tasks:write:work"]);
        assert_eq!(p.readable_accounts(all), ["work", "side"]);
        assert_eq!(p.writable_accounts(all), ["work"]);
        let p = principal(&["tasks:read"]);
        assert_eq!(p.readable_accounts(all), all);
        assert!(p.writable_accounts(all).is_empty());
        assert_eq!(principal(&["*"]).writable_accounts(all), all);
    }

    #[test]
    fn create_authenticate_revoke() {
        let st = store();
        let created = st
            .create("hermes", &scopes(&["suggestions:write"]), None)
            .unwrap();
        assert!(created.token.starts_with("lh_"));
        assert_eq!(created.token.len(), 3 + 43);
        assert!(created.token.starts_with(&created.info.prefix));

        // Only the hash is stored.
        let stored: String = st
            .db
            .conn()
            .unwrap()
            .query_row(
                "SELECT token_sha256 || scopes || prefix FROM api_tokens",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!stored.contains(&created.token[DISPLAY_LEN..]));

        let p = st.authenticate(&created.token).unwrap().unwrap();
        assert_eq!(p.name, "hermes");
        assert_eq!(p.scopes, [Scope::SuggestionsWrite]);
        assert_eq!(st.authenticate("lh_wrong").unwrap(), None);
        assert_eq!(st.authenticate("not-a-token").unwrap(), None);

        let list = st.list().unwrap();
        assert_eq!(list.len(), 1);
        assert!(list[0].last_used_at.is_some());

        assert!(
            st.create("hermes", &scopes(&["capture"]), None).is_err(),
            "the name is taken"
        );
        assert!(st.revoke("hermes").unwrap());
        assert!(!st.revoke("hermes").unwrap());
        assert_eq!(st.authenticate(&created.token).unwrap(), None);

        // Rotation: the name is free again once revoked.
        let again = st.create("hermes", &scopes(&["capture"]), None).unwrap();
        assert_eq!(
            st.authenticate(&again.token).unwrap().unwrap().scopes,
            [Scope::Capture]
        );
        assert_eq!(st.list().unwrap().len(), 2);
    }

    #[test]
    fn expired_tokens_are_refused() {
        let st = store();
        let past = st
            .create(
                "old",
                &scopes(&["*"]),
                Some(Utc::now() - chrono::Duration::seconds(1)),
            )
            .unwrap();
        assert_eq!(st.authenticate(&past.token).unwrap(), None);
        let future = st
            .create(
                "new",
                &scopes(&["*"]),
                Some(Utc::now() + chrono::Duration::days(1)),
            )
            .unwrap();
        assert!(st.authenticate(&future.token).unwrap().is_some());
    }

    #[test]
    fn bad_names_and_empty_scopes_are_refused() {
        let st = store();
        for name in ["", "Hermes", "-x", "has space", LEGACY_PRINCIPAL, CLI_ACTOR] {
            assert!(
                st.create(name, &scopes(&["capture"]), None).is_err(),
                "{name:?}"
            );
        }
        assert!(st.create("x", &[], None).is_err());
    }

    #[test]
    fn last_used_is_written_at_most_once_a_minute() {
        let st = store();
        let t = st.create("edge", &scopes(&["capture"]), None).unwrap();
        st.authenticate(&t.token).unwrap();
        let first = st.list().unwrap()[0].last_used_at.unwrap();
        std::thread::sleep(Duration::from_millis(5));
        st.authenticate(&t.token).unwrap();
        assert_eq!(st.list().unwrap()[0].last_used_at.unwrap(), first);
    }

    #[test]
    fn cli_parses() {
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(subcommand)]
            cmd: TokenCommand,
        }
        let cli = Cli::try_parse_from([
            "token",
            "create",
            "hermes",
            "--scope",
            "suggestions:write",
            "--scope",
            "tasks:read:work",
            "--expires-days",
            "90",
        ])
        .unwrap();
        let TokenCommand::Create {
            name,
            scopes,
            expires_days,
            qr,
        } = cli.cmd
        else {
            panic!("not create");
        };
        assert_eq!(name, "hermes");
        assert_eq!(qr, None);
        assert_eq!(
            scopes,
            [
                Scope::SuggestionsWrite,
                Scope::TasksRead(Some("work".into()))
            ]
        );
        assert_eq!(expires_days, Some(90));
        assert!(Cli::try_parse_from(["token", "create", "x", "--scope", "admin"]).is_err());
        assert!(
            Cli::try_parse_from(["token", "create", "x"]).is_err(),
            "a scope is required"
        );
    }

    #[test]
    fn unknown_stored_scopes_grant_nothing() {
        assert_eq!(
            decode_scopes(r#"["capture", "email:read"]"#),
            [Scope::Capture]
        );
        assert!(decode_scopes("not json").is_empty());
    }
}
