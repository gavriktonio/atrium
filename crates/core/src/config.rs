//! Hub configuration (`config/*.yaml`). Secrets are never in config: fields
//! ending in `_env` name the environment variable that holds the secret.

use std::net::SocketAddr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub hub: HubConfig,
    #[serde(default)]
    pub notion: Vec<NotionAccount>,
    /// Google accounts for calendars (ADR 0016).
    #[serde(default)]
    pub google: Vec<GoogleAccount>,
    /// Gmail mailboxes read as the user, through OAuth (M8).
    #[serde(default)]
    pub gmail: Vec<GmailAccount>,
    pub ai: Option<AiConfig>,
    pub kb: Option<KbConfig>,
    /// Toggl Track entries mirrored into Notion (M7, ADR 0026).
    pub time_tracking: Option<TimeTracking>,
    /// Recurring series and calendar connections controlled from Notion
    /// databases, and subscribe links (ADR 0039).
    pub calendars: Option<CalendarsConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HubConfig {
    /// Bind to the tailnet address (or loopback); never 0.0.0.0 in production.
    pub bind: SocketAddr,
    pub data_dir: PathBuf,
    /// Directory with `mappings/` and `projects.yaml`, relative to the config file.
    #[serde(default = "default_config_dir")]
    pub config_dir: PathBuf,
    /// Env var holding the legacy bearer token for the HTTP API (`/v1/...`),
    /// which has every scope. Per-client tokens are created with
    /// `atrium-hub token create`.
    pub api_token_env: Option<String>,
    /// The user's own person: an id, name, alias or email from the people
    /// directory. Used for "can you…" captures and notes to self.
    pub me: Option<String>,
    /// IANA time zone for relative dates such as "before Friday",
    /// e.g. `Europe/Amsterdam`. Defaults to UTC.
    pub timezone: Option<String>,
    /// Browser origins allowed to call the MCP endpoint (`/mcp`), e.g.
    /// `https://dashboard.example:443`. A request carrying any other
    /// `Origin` header is refused; native clients send none. Empty (the
    /// default) refuses every request that carries an `Origin`.
    #[serde(default)]
    pub mcp_allowed_origins: Vec<String>,
}

fn default_config_dir() -> PathBuf {
    PathBuf::from(".")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotionAccount {
    /// Account id used in [`crate::model::ContainerRef::account`], e.g. `personal`.
    pub id: String,
    pub token_env: String,
    /// Pages whose children are project pages. Empty = search all shared pages.
    #[serde(default)]
    pub project_roots: Vec<String>,
    /// Whether Atrium may write to this workspace. Off by default: an
    /// account is read-only unless the config says `writable: true`.
    #[serde(default)]
    pub writable: bool,
}

/// A Google account, reached through a service account the user shared
/// calendars with (ADR 0016).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoogleAccount {
    /// Account id used in refs and scopes, e.g. `personal`. May equal a
    /// Notion account id: `meetings:read:personal` then covers both.
    pub id: String,
    /// Env var holding the service account's JSON key (raw, or base64).
    pub credentials_env: String,
    /// Whether Atrium may write to this account's calendars (the
    /// projection). Off by default.
    #[serde(default)]
    pub writable: bool,
    /// Calendars shown in the Atrium apps next to Notion's, read-only.
    #[serde(default)]
    pub show: Vec<ShownCalendar>,
    /// Where Notion calendar entries are projected (one way).
    pub projection: Option<Projection>,
}

/// A Gmail mailbox, read-only, signed in as the user with OAuth (M8). New
/// mail is announced through a Pub/Sub pull subscription, so the hub needs
/// no public endpoint; without one it polls.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GmailAccount {
    /// Account id used in refs and scopes, e.g. `personal`. May equal a
    /// Notion account id: `messages:read:personal` then covers it.
    pub id: String,
    /// Env vars holding the OAuth client's id and secret (a Desktop app
    /// client in the user's Google Cloud project).
    pub client_id_env: String,
    pub client_secret_env: String,
    /// Env var holding the refresh token from `atrium-hub gmail sign-in`.
    pub refresh_token_env: String,
    /// The Pub/Sub topic Gmail publishes changes to, e.g.
    /// `projects/atrium-123/topics/gmail`. With `subscription`; without
    /// both the hub polls every few minutes.
    pub topic: Option<String>,
    /// The pull subscription the hub reads, e.g.
    /// `projects/atrium-123/subscriptions/atrium-hub`.
    pub subscription: Option<String>,
    /// Labels whose new mail is read. Default: `[INBOX]`.
    #[serde(default = "default_gmail_labels")]
    pub labels: Vec<String>,
    /// How many days of mail to read on the first run. Default 2.
    #[serde(default = "default_backfill_days")]
    pub backfill_days: u32,
    /// Bodies are kept this many days, then only the metadata and the
    /// summary. Default 90.
    #[serde(default = "default_retention_days")]
    pub retention_days: u32,
    /// A writable calendar ref (from `calendar.status`) for meetings the
    /// classifier proposes; without one they become tasks "Schedule …".
    pub calendar: Option<String>,
}

fn default_gmail_labels() -> Vec<String> {
    vec!["INBOX".to_owned()]
}

fn default_backfill_days() -> u32 {
    2
}

fn default_retention_days() -> u32 {
    90
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShownCalendar {
    /// The Google calendar id, e.g. `you@gmail.com`.
    pub calendar: String,
    /// The label the apps show, e.g. `Personal`.
    pub name: Option<String>,
    /// Whether entries can be created, changed and deleted here from
    /// Atrium (the account must be writable too). Share the calendar with
    /// "Make changes to events" for this.
    #[serde(default)]
    pub writable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Projection {
    /// The id of a calendar used only for this (e.g. one named "Atrium"):
    /// Atrium creates, changes and deletes every event in it.
    pub calendar: String,
    /// Which kinds of entries are projected. Entries without a kind count
    /// as `meeting`.
    #[serde(default = "default_projected_kinds")]
    pub kinds: Vec<crate::model::EventKind>,
    /// Notion accounts whose calendars are projected (empty = all).
    #[serde(default)]
    pub accounts: Vec<String>,
    /// Entries that ended more than this many days ago are left alone.
    #[serde(default = "default_past_days")]
    pub past_days: u32,
    /// Entries starting more than this many days ahead wait.
    #[serde(default = "default_future_days")]
    pub future_days: u32,
}

fn default_projected_kinds() -> Vec<crate::model::EventKind> {
    vec![crate::model::EventKind::Meeting]
}

fn default_past_days() -> u32 {
    7
}

fn default_future_days() -> u32 {
    120
}

/// Notion databases that control calendars (ADR 0039). Database and
/// calendar refs have the mapping form `notion:<account>/<data_source_id>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CalendarsConfig {
    /// How many weeks ahead occurrences of a series are made. Default 8.
    #[serde(default = "default_horizon_weeks")]
    pub horizon_weeks: u32,
    /// Recurring events databases.
    #[serde(default)]
    pub series: Vec<SeriesDatabase>,
    /// Calendar connections databases.
    #[serde(default)]
    pub connections: Vec<ConnectionsDatabase>,
    /// Subscribe links (ICS feeds), served on their own listener.
    pub feeds: Option<FeedsConfig>,
}

fn default_horizon_weeks() -> u32 {
    8
}

/// A Recurring events database and the calendar its occurrences go to.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeriesDatabase {
    pub database: String,
    /// A calendar with an `entity: events` mapping, in the same account.
    pub calendar: String,
}

/// A Calendar connections database.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionsDatabase {
    pub database: String,
    /// The calendars its rows send entries from, in the same account
    /// (empty = every calendar of the account). New events made in a
    /// two-way calendar go to the first.
    #[serde(default)]
    pub calendars: Vec<String>,
    /// The Google account (its service account) that writes to the rows'
    /// Google calendars; it must be writable.
    pub google: Option<String>,
}

/// Where subscribe links are served: a listener of its own that serves
/// nothing but `GET /ics/<token>.ics`, rate limited.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeedsConfig {
    /// The feed listener, e.g. `0.0.0.0:443`. Anything but loopback or the
    /// tailnet needs `tls`.
    pub bind: SocketAddr,
    /// The public base URL links start with, e.g.
    /// `https://91-92-109-86.sslip.io`.
    pub public_url: String,
    pub tls: Option<FeedsTls>,
    /// Requests per minute one address may make. Default 30.
    #[serde(default = "default_feed_rate")]
    pub rate_per_minute: u32,
}

fn default_feed_rate() -> u32 {
    30
}

/// The feed listener's certificate: from Let's Encrypt, or from PEM files.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeedsTls {
    /// Get the certificate from Let's Encrypt for this domain (TLS-ALPN-01:
    /// the listener must be port 443 and reachable from the internet).
    pub acme_domain: Option<String>,
    /// A contact address for Let's Encrypt, e.g. `you@example.org`.
    pub acme_contact: Option<String>,
    /// Let's Encrypt's staging service (for trying it out).
    #[serde(default)]
    pub acme_staging: bool,
    /// Or a certificate chain and its key, PEM files.
    pub cert: Option<PathBuf>,
    pub key: Option<PathBuf>,
}

/// Whether `addr` is reachable only from this machine or the tailnet.
pub fn is_private_bind(addr: SocketAddr) -> bool {
    match addr.ip() {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback() || (o[0] == 100 && (o[1] & 0xc0) == 64)
        }
        std::net::IpAddr::V6(v6) => {
            let s = v6.segments();
            v6.is_loopback() || (s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0)
        }
    }
}

/// Splits a `notion:<account>/<data_source_id>` ref.
pub fn parse_notion_ref(r: &str) -> Option<(&str, &str)> {
    let (account, id) = r.strip_prefix("notion:")?.split_once('/')?;
    (!account.is_empty() && !id.is_empty()).then_some((account, id))
}

/// Toggl Track → Notion time tracking (ADR 0026): entries, project
/// metadata and Day/Week/Month summaries in three Notion databases.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeTracking {
    /// Env var holding the Toggl Track API token.
    pub toggl_token_env: String,
    /// The Toggl workspace id.
    pub workspace: i64,
    /// The Notion account the three databases are in; it must be writable.
    pub notion_account: String,
    /// Notion database (or data source) ids: one row per Toggl entry ...
    pub entries: String,
    /// ... one per Toggl project ...
    pub projects: String,
    /// ... and one per project and day, week and month.
    pub summaries: String,
    /// How many days back every run reads entries by start date, next to
    /// the entries changed since the last run.
    #[serde(default = "default_window_days")]
    pub window_days: u32,
    /// Once a week a run reads this many days back instead.
    #[serde(default = "default_weekly_days")]
    pub weekly_days: u32,
}

fn default_window_days() -> u32 {
    14
}

fn default_weekly_days() -> u32 {
    30
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiConfig {
    /// e.g. `http://100.64.102.74:11434` (an IP: Ollama refuses other Host names).
    pub ollama_url: Option<String>,
    pub ollama_model: Option<String>,
    pub openai_model: Option<String>,
    pub openai_key_env: Option<String>,
    /// Cloud fallback after Ollama: `codex` (ChatGPT subscription through the
    /// Codex CLI, the default), `openai` (API key) or `none`.
    pub cloud: Option<String>,
    /// Path to the `codex` binary; defaults to `codex` on `PATH`.
    pub codex_bin: Option<String>,
    pub codex_model: Option<String>,
    /// Email classification (ADR 0033), always on `ollama_url`: the model
    /// for emails the scorer isn't sure of (default `qwen3.5:4b-mxfp8`),
    /// the one that writes items (default `qwen3.8:27b-dflash2-nvfp4`) and
    /// the embedding model (default `qwen3-embedding:0.6b`).
    pub email_triage_model: Option<String>,
    pub email_extract_model: Option<String>,
    pub email_embedding_model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KbConfig {
    /// `openai` (default) or `ollama`. Ignored when `embedders` is set.
    pub embedder: Option<String>,
    pub embedding_model: Option<String>,
    /// Vector size of the embedding space; must match every endpoint.
    pub embedding_dimensions: Option<usize>,
    /// Endpoints serving the same embedding model, tried in order
    /// (e.g. the Mac, then the desktop PC, then a cloud host).
    #[serde(default)]
    pub embedders: Vec<EmbedderEndpoint>,
    /// Knowledge sources (ADR 0040): Knowledge sources databases, and
    /// sources listed here directly. Project pages are sources anyway.
    #[serde(default)]
    pub sources: Vec<KbSource>,
}

/// One `kb.sources` entry: either a Knowledge sources database
/// (`database: notion:<account>/<data_source_id>`), whose rows are the
/// sources, or one source (`account` and `link`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KbSource {
    /// A Knowledge sources database.
    pub database: Option<String>,
    /// The Notion account of a source listed here.
    pub account: Option<String>,
    /// A Notion page or database: its URL or id.
    pub link: Option<String>,
    /// Shown instead of the page's or database's title.
    pub name: Option<String>,
    /// What lives there and what to write there, for agents.
    pub purpose: Option<String>,
    /// A project id or name.
    pub project: Option<String>,
    /// Default true.
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmbedderEndpoint {
    pub name: String,
    /// `ollama` (`/api/embed`) or `openai` (any OpenAI-compatible `/v1/embeddings`).
    pub kind: String,
    pub url: String,
    /// The endpoint's own name for the model, e.g. `qwen3-embedding:0.6b`.
    pub model: String,
    pub key_env: Option<String>,
}

impl Config {
    pub fn from_yaml(text: &str) -> Result<Self> {
        let config: Self =
            serde_yaml_ng::from_str(text).map_err(|e| Error::Config(e.to_string()))?;
        let mut ids = std::collections::BTreeSet::new();
        for a in &config.notion {
            if !ids.insert(a.id.as_str()) {
                return Err(Error::Config(format!(
                    "duplicate notion account {:?}",
                    a.id
                )));
            }
        }
        let mut ids = std::collections::BTreeSet::new();
        for a in &config.google {
            if !ids.insert(a.id.as_str()) {
                return Err(Error::Config(format!(
                    "duplicate google account {:?}",
                    a.id
                )));
            }
        }
        let mut ids = std::collections::BTreeSet::new();
        for a in &config.gmail {
            if !ids.insert(a.id.as_str()) {
                return Err(Error::Config(format!("duplicate gmail account {:?}", a.id)));
            }
            if a.topic.is_some() != a.subscription.is_some() {
                return Err(Error::Config(format!(
                    "gmail account {:?} needs both topic and subscription, or neither",
                    a.id
                )));
            }
        }
        let projections: Vec<_> = config
            .google
            .iter()
            .filter_map(|a| a.projection.as_ref().map(|p| (a, p)))
            .collect();
        if projections.len() > 1 {
            return Err(Error::Config(
                "only one google account may have a projection".into(),
            ));
        }
        if let Some((a, p)) = projections.first() {
            if !a.writable {
                return Err(Error::Config(format!(
                    "google account {:?} has a projection but is not writable",
                    a.id
                )));
            }
            if a.show.iter().any(|c| c.calendar == p.calendar) {
                return Err(Error::Config(format!(
                    "calendar {:?} is the projection target and cannot also be shown",
                    p.calendar
                )));
            }
            for n in &p.accounts {
                if !config.notion.iter().any(|x| &x.id == n) {
                    return Err(Error::Config(format!(
                        "projection names unknown notion account {n:?}"
                    )));
                }
            }
        }
        if let Some(c) = &config.calendars {
            config.check_calendars(c)?;
        }
        if let Some(kb) = &config.kb {
            config.check_kb_sources(&kb.sources)?;
        }
        if let Some(t) = &config.time_tracking
            && !config.notion.iter().any(|n| n.id == t.notion_account)
        {
            return Err(Error::Config(format!(
                "time_tracking names unknown notion account {:?}",
                t.notion_account
            )));
        }
        Ok(config)
    }

    fn check_kb_sources(&self, sources: &[KbSource]) -> Result<()> {
        let known = |a: &str| self.notion.iter().any(|n| n.id == a);
        for (i, s) in sources.iter().enumerate() {
            let fail = |m: String| Err(Error::Config(format!("kb: sources[{i}]: {m}")));
            match (&s.database, &s.account, &s.link) {
                (Some(db), None, None) => {
                    let Some((account, _)) = parse_notion_ref(db) else {
                        return fail(format!(
                            "database {db:?} is not of the form notion:<account>/<data_source_id>"
                        ));
                    };
                    if !known(account) {
                        return fail(format!("names unknown notion account {account:?}"));
                    }
                    if s.name.is_some()
                        || s.purpose.is_some()
                        || s.project.is_some()
                        || s.enabled.is_some()
                    {
                        return fail(
                            "a Knowledge sources database takes only `database`; its rows hold the rest"
                                .into(),
                        );
                    }
                }
                (None, Some(account), Some(link)) => {
                    if !known(account) {
                        return fail(format!("names unknown notion account {account:?}"));
                    }
                    if link.trim().is_empty() {
                        return fail("link is empty".into());
                    }
                }
                _ => {
                    return fail(
                        "give `database` (a Knowledge sources database), or `account` and `link`"
                            .into(),
                    );
                }
            }
        }
        Ok(())
    }

    fn check_calendars(&self, c: &CalendarsConfig) -> Result<()> {
        let notion = |what: &str, r: &str| -> Result<String> {
            let (account, _) = parse_notion_ref(r).ok_or_else(|| {
                Error::Config(format!(
                    "calendars: {what} {r:?} is not of the form notion:<account>/<data_source_id>"
                ))
            })?;
            if !self.notion.iter().any(|n| n.id == account) {
                return Err(Error::Config(format!(
                    "calendars: {what} {r:?} names unknown notion account {account:?}"
                )));
            }
            Ok(account.to_owned())
        };
        if !(1..=52).contains(&c.horizon_weeks) {
            return Err(Error::Config(
                "calendars: horizon_weeks must be between 1 and 52".into(),
            ));
        }
        for s in &c.series {
            let account = notion("series database", &s.database)?;
            if notion("series calendar", &s.calendar)? != account {
                return Err(Error::Config(format!(
                    "calendars: series {:?} and its calendar are in different accounts",
                    s.database
                )));
            }
        }
        for x in &c.connections {
            let account = notion("connections database", &x.database)?;
            for cal in &x.calendars {
                if notion("connections calendar", cal)? != account {
                    return Err(Error::Config(format!(
                        "calendars: connections {:?} may only send calendars of account {account:?}, not {cal:?}",
                        x.database
                    )));
                }
            }
            if let Some(g) = &x.google {
                match self.google.iter().find(|a| &a.id == g) {
                    None => {
                        return Err(Error::Config(format!(
                            "calendars: connections {:?} names unknown google account {g:?}",
                            x.database
                        )));
                    }
                    Some(a) if !a.writable => {
                        return Err(Error::Config(format!(
                            "calendars: google account {g:?} must be writable to write connections"
                        )));
                    }
                    Some(_) => {}
                }
            }
        }
        if let Some(f) = &c.feeds {
            let fail = |m: &str| Err(Error::Config(format!("calendars: feeds: {m}")));
            if f.bind == self.hub.bind {
                return fail("feeds need their own bind address, not the hub's");
            }
            if !f.public_url.starts_with("https://") {
                return fail("public_url must start with https://");
            }
            if !(1..=600).contains(&f.rate_per_minute) {
                return fail("rate_per_minute must be between 1 and 600");
            }
            match &f.tls {
                None if !is_private_bind(f.bind) => {
                    return fail(
                        "a listener on a public address needs tls (acme_domain, or cert and key)",
                    );
                }
                None => {}
                Some(t) => match (&t.acme_domain, &t.cert, &t.key) {
                    (Some(d), None, None) => {
                        if f.bind.port() != 443 {
                            return fail(
                                "Let's Encrypt (acme_domain) needs the listener on port 443",
                            );
                        }
                        let host = f
                            .public_url
                            .trim_start_matches("https://")
                            .split(['/', ':'])
                            .next()
                            .unwrap_or_default();
                        if !host.eq_ignore_ascii_case(d) {
                            return fail("public_url must be on the acme_domain");
                        }
                    }
                    (None, Some(_), Some(_)) => {}
                    _ => return fail("tls takes acme_domain, or cert and key"),
                },
            }
        }
        Ok(())
    }

    pub fn load(path: &std::path::Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| Error::Config(format!("{}: {e}", path.display())))?;
        Self::from_yaml(&text)
    }

    /// Names of every secret env var the config refers to (`*_env` fields).
    /// When you add an `_env` field, add it here too.
    pub fn secret_env_vars(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.hub.api_token_env.as_deref().into_iter().collect();
        names.extend(self.notion.iter().map(|n| n.token_env.as_str()));
        names.extend(self.google.iter().map(|g| g.credentials_env.as_str()));
        for g in &self.gmail {
            names.extend([
                g.client_id_env.as_str(),
                g.client_secret_env.as_str(),
                g.refresh_token_env.as_str(),
            ]);
        }
        names.extend(self.ai.as_ref().and_then(|ai| ai.openai_key_env.as_deref()));
        if let Some(kb) = &self.kb {
            names.extend(kb.embedders.iter().filter_map(|e| e.key_env.as_deref()));
        }
        names.extend(
            self.time_tracking
                .as_ref()
                .map(|t| t.toggl_token_env.as_str()),
        );
        names
    }
}

/// Reads a secret from the environment variable named by an `_env` field.
pub fn secret(env_name: &str) -> Result<String> {
    std::env::var(env_name)
        .map_err(|_| Error::Config(format!("secret env var {env_name} is not set")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_example_config() {
        let c = Config::from_yaml(include_str!("../../../config/example.yaml")).unwrap();
        assert_eq!(c.notion.len(), 2);
        assert_eq!(c.notion[1].id, "work");
        assert_eq!(
            c.secret_env_vars(),
            [
                "ATRIUM_API_TOKEN",
                "ATRIUM_NOTION_PERSONAL_TOKEN",
                "ATRIUM_NOTION_WORK_TOKEN",
                "ATRIUM_GOOGLE_PERSONAL_KEY",
                "ATRIUM_GMAIL_CLIENT_ID",
                "ATRIUM_GMAIL_CLIENT_SECRET",
                "ATRIUM_GMAIL_REFRESH_TOKEN",
                "ATRIUM_OPENAI_API_KEY",
                "ATRIUM_TOGGL_TOKEN"
            ]
        );
        let t = c.time_tracking.as_ref().unwrap();
        assert_eq!((t.window_days, t.weekly_days), (14, 30));
        let g = &c.google[0];
        let p = g.projection.as_ref().unwrap();
        assert!(g.writable);
        assert_eq!(
            p.kinds,
            [
                crate::model::EventKind::Meeting,
                crate::model::EventKind::TimeOff
            ]
        );
        assert_eq!((p.past_days, p.future_days), (7, 120));
    }

    #[test]
    fn kb_sources_are_checked() {
        let base = "hub: { bind: 127.0.0.1:7410, data_dir: d }\n\
                    notion: [{ id: work, token_env: W }]\n";
        let ok = Config::from_yaml(&format!(
            "{base}kb: {{ sources: [{{ database: notion:work/ks }}, \
             {{ account: work, link: 'https://www.notion.so/Wiki-0123', purpose: Notes, enabled: false }}] }}\n"
        ))
        .unwrap();
        let sources = ok.kb.unwrap().sources;
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[1].enabled, Some(false));
        for bad in [
            "{ database: work/ks }",
            "{ database: notion:home/ks }",
            "{ database: notion:work/ks, purpose: x }",
            "{ account: work }",
            "{ account: home, link: x }",
            "{ account: work, link: ' ' }",
            "{ database: notion:work/ks, account: work, link: x }",
        ] {
            let err = Config::from_yaml(&format!("{base}kb: {{ sources: [{bad}] }}\n"));
            assert!(err.is_err(), "{bad}");
        }
    }

    #[test]
    fn calendar_databases_are_checked() {
        let base = "hub: { bind: 127.0.0.1:7410, data_dir: d }\n\
                    notion: [{ id: work, token_env: W }, { id: home, token_env: H }]\n\
                    google: [{ id: g, credentials_env: K }]\n";
        let ok = Config::from_yaml(&format!(
            "{base}calendars: {{ series: [{{ database: notion:work/s, calendar: notion:work/c }}], connections: [{{ database: notion:work/x }}] }}\n"
        ))
        .unwrap();
        assert_eq!(ok.calendars.unwrap().horizon_weeks, 8);
        let public = Config::from_yaml(&format!(
            "{base}calendars: {{ feeds: {{ bind: '0.0.0.0:443', public_url: 'https://91-92-109-86.sslip.io/', tls: {{ acme_domain: 91-92-109-86.sslip.io }} }} }}\n"
        ))
        .unwrap();
        assert_eq!(public.calendars.unwrap().feeds.unwrap().rate_per_minute, 30);
        assert!(is_private_bind("100.67.16.14:7411".parse().unwrap()));
        assert!(!is_private_bind("91.92.109.86:443".parse().unwrap()));
        assert_eq!(parse_notion_ref("notion:work/abc"), Some(("work", "abc")));
        for (calendars, want) in [
            (
                "{ series: [{ database: work/s, calendar: notion:work/c }] }",
                "not of the form",
            ),
            (
                "{ series: [{ database: notion:nope/s, calendar: notion:nope/c }] }",
                "unknown notion account",
            ),
            (
                "{ series: [{ database: notion:work/s, calendar: notion:home/c }] }",
                "different accounts",
            ),
            (
                "{ connections: [{ database: notion:work/x, calendars: [notion:home/c] }] }",
                "may only send",
            ),
            (
                "{ connections: [{ database: notion:work/x, google: g }] }",
                "must be writable",
            ),
            (
                "{ connections: [{ database: notion:work/x, google: nope }] }",
                "unknown google account",
            ),
            ("{ horizon_weeks: 0 }", "horizon_weeks"),
            (
                "{ feeds: { bind: 127.0.0.1:7410, public_url: https://x } }",
                "own bind",
            ),
            (
                "{ feeds: { bind: 127.0.0.1:7411, public_url: http://x } }",
                "https://",
            ),
            (
                "{ feeds: { bind: 0.0.0.0:443, public_url: https://x } }",
                "needs tls",
            ),
            (
                "{ feeds: { bind: 0.0.0.0:8443, public_url: https://x, tls: { acme_domain: x } } }",
                "port 443",
            ),
            (
                "{ feeds: { bind: 0.0.0.0:443, public_url: https://y, tls: { acme_domain: x } } }",
                "on the acme_domain",
            ),
            (
                "{ feeds: { bind: 0.0.0.0:443, public_url: https://x, tls: { acme_domain: x, cert: c } } }",
                "acme_domain, or cert and key",
            ),
        ] {
            let err = Config::from_yaml(&format!("{base}calendars: {calendars}\n")).unwrap_err();
            assert!(err.to_string().contains(want), "{calendars}: {err}");
        }
    }

    #[test]
    fn projections_are_checked() {
        let base =
            "hub: { bind: 127.0.0.1:7410, data_dir: d }\nnotion: [{ id: work, token_env: N }]\n";
        let cases = [
            (
                "google: [{ id: g, credentials_env: K, projection: { calendar: c } }]",
                "not writable",
            ),
            (
                "google: [{ id: g, credentials_env: K, writable: true, show: [{ calendar: c }], projection: { calendar: c } }]",
                "cannot also be shown",
            ),
            (
                "google: [{ id: g, credentials_env: K, writable: true, projection: { calendar: c, accounts: [home] } }]",
                "unknown notion account",
            ),
            (
                "google: [{ id: g, credentials_env: K, writable: true, projection: { calendar: c } }, { id: h, credentials_env: L, writable: true, projection: { calendar: d } }]",
                "only one",
            ),
            (
                "google: [{ id: g, credentials_env: K }, { id: g, credentials_env: L }]",
                "duplicate",
            ),
        ];
        for (google, want) in cases {
            let err = Config::from_yaml(&format!("{base}{google}\n")).unwrap_err();
            assert!(err.to_string().contains(want), "{google}: {err}");
        }
        let ok = format!(
            "{base}google: [{{ id: g, credentials_env: K, writable: true, projection: {{ calendar: c, accounts: [work] }} }}]\n"
        );
        assert!(Config::from_yaml(&ok).is_ok());
    }

    #[test]
    fn time_tracking_needs_a_known_notion_account() {
        let yaml = "hub: { bind: 127.0.0.1:7410, data_dir: d }\nnotion: [{ id: work, token_env: N }]\ntime_tracking: { toggl_token_env: T, workspace: 1, notion_account: home, entries: a, projects: b, summaries: c }\n";
        let err = Config::from_yaml(yaml).unwrap_err();
        assert!(err.to_string().contains("unknown notion account"), "{err}");
        assert!(Config::from_yaml(&yaml.replace("home", "work")).is_ok());
    }

    #[test]
    fn gmail_accounts_default_and_are_checked() {
        let base = "hub: { bind: 127.0.0.1:7410, data_dir: d }\n";
        let one = "{ id: personal, client_id_env: A, client_secret_env: B, refresh_token_env: C }";
        let c = Config::from_yaml(&format!("{base}gmail: [{one}]\n")).unwrap();
        let g = &c.gmail[0];
        assert_eq!(g.labels, ["INBOX"]);
        assert_eq!((g.backfill_days, g.retention_days), (2, 90));
        assert!(g.topic.is_none());
        for name in ["A", "B", "C"] {
            assert!(c.secret_env_vars().contains(&name), "{name}");
        }
        let err = Config::from_yaml(&format!("{base}gmail: [{one}, {one}]\n")).unwrap_err();
        assert!(err.to_string().contains("duplicate"), "{err}");
        let half = one.replace(" }", ", topic: projects/p/topics/t }");
        let err = Config::from_yaml(&format!("{base}gmail: [{half}]\n")).unwrap_err();
        assert!(
            err.to_string().contains("both topic and subscription"),
            "{err}"
        );
    }

    #[test]
    fn duplicate_notion_accounts_are_rejected() {
        let yaml = "hub: { bind: 127.0.0.1:7410, data_dir: d }\nnotion:\n  - { id: a, token_env: X, writable: true }\n  - { id: a, token_env: Y }\n";
        let err = Config::from_yaml(yaml).unwrap_err();
        assert!(err.to_string().contains("duplicate"), "{err}");
    }

    #[test]
    fn embedder_keys_are_secrets() {
        let mut c = Config::from_yaml(include_str!("../../../config/example.yaml")).unwrap();
        let kb = c.kb.as_mut().unwrap();
        kb.embedders[0].key_env = Some("ATRIUM_EMBED_KEY".into());
        assert!(c.secret_env_vars().contains(&"ATRIUM_EMBED_KEY"));
    }
}
