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
