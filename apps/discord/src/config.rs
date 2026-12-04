//! The bot's YAML config (`deploy/discord.example.yaml`). Secrets are not in
//! it: `*_env` fields name the environment variables that hold them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub discord: DiscordConfig,
    pub atrium: AtriumConfig,
    #[serde(default)]
    pub agent: AgentConfig,
    /// Where the bot keeps its SQLite state and the agent's empty working
    /// folder.
    pub state_dir: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscordConfig {
    /// The env var holding the bot token.
    #[serde(default = "default_discord_token_env")]
    pub token_env: String,
    /// The servers the bot serves, by id. It answers in every channel of
    /// these and leaves any other server it is added to.
    pub guilds: Vec<u64>,
    /// The owner's Discord user id: approves who may DM the bot.
    pub owner: u64,
    /// Discord user id → Atrium person id (from `atrium people`), so the
    /// agent knows who is asking.
    #[serde(default)]
    pub people: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AtriumConfig {
    /// The `atrium` CLI the bot runs for the agent.
    #[serde(default = "default_cli")]
    pub cli: PathBuf,
    /// The hub's base URL.
    pub url: String,
    /// The env var holding the bot's hub token (work scopes only).
    #[serde(default = "default_atrium_token_env")]
    pub token_env: String,
    /// The env var holding a second hub token with the owner's wider
    /// scopes (every account), used only in the owner's own DM with the
    /// bot. Unset: the owner's DM reaches only the work account too.
    #[serde(default)]
    pub owner_token_env: Option<String>,
    /// Seconds one CLI call may take.
    #[serde(default = "default_cli_timeout")]
    pub timeout_secs: u64,
}

/// Which hub token a turn runs the CLI with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// The work token (`atrium.token_env`): everyone, in the server and in
    /// DMs.
    Work,
    /// The owner's token (`atrium.owner_token_env`): only in the owner's
    /// own DM, which nobody else can write in.
    Owner,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentConfig {
    /// The Codex CLI, logged in with "Sign in with ChatGPT" for the user
    /// the bot runs as.
    #[serde(default = "default_codex")]
    pub codex: PathBuf,
    /// The model: a slug from `codex debug models`. Its catalog entry is
    /// patched so it has no tools of its own.
    #[serde(default = "default_model")]
    pub model: String,
    /// Codex `model_reasoning_effort`.
    #[serde(default = "default_effort")]
    pub reasoning_effort: String,
    /// Seconds one answer may take, its tool calls included.
    #[serde(default = "default_run_timeout")]
    pub timeout_secs: u64,
    /// A Codex permission profile that lets Codex's own tools read only
    /// system files and the empty working folder. The model has no such
    /// tools; this guards against one coming back in a Codex update.
    #[serde(default = "yes")]
    pub restrict_files: bool,
    /// Agent runs at the same time, across every conversation.
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent: usize,
    /// Messages one person may send the agent per hour.
    #[serde(default = "default_per_hour")]
    pub runs_per_user_per_hour: u32,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            codex: default_codex(),
            model: default_model(),
            reasoning_effort: default_effort(),
            timeout_secs: default_run_timeout(),
            restrict_files: true,
            max_concurrent: default_max_concurrent(),
            runs_per_user_per_hour: default_per_hour(),
        }
    }
}

fn default_discord_token_env() -> String {
    "ATRIUM_DISCORD_TOKEN".into()
}
fn default_atrium_token_env() -> String {
    "ATRIUM_TOKEN".into()
}
fn default_cli() -> PathBuf {
    "atrium".into()
}
fn default_cli_timeout() -> u64 {
    90
}
fn default_codex() -> PathBuf {
    "codex".into()
}
fn default_model() -> String {
    "gpt-6.2-sol".into()
}
fn yes() -> bool {
    true
}
fn default_effort() -> String {
    "low".into()
}
fn default_run_timeout() -> u64 {
    300
}
fn default_max_concurrent() -> usize {
    2
}
fn default_per_hour() -> u32 {
    30
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let config: Self = serde_yaml_ng::from_str(&text)
            .with_context(|| format!("parsing {}", path.display()))?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        if self.discord.guilds.is_empty() {
            bail!("discord.guilds is empty: list the server ids the bot serves");
        }
        if self.discord.owner == 0 {
            bail!("discord.owner must be your Discord user id");
        }
        for (id, person) in &self.discord.people {
            if id.parse::<u64>().is_err() {
                bail!("discord.people: {id:?} is not a Discord user id");
            }
            if person.trim().is_empty() {
                bail!("discord.people: {id} has an empty person id");
            }
        }
        if let Some(owner) = &self.atrium.owner_token_env
            && (owner.trim().is_empty() || *owner == self.atrium.token_env)
        {
            bail!("atrium.owner_token_env must name its own env var, not atrium.token_env");
        }
        if !self.atrium.url.starts_with("http://") && !self.atrium.url.starts_with("https://") {
            bail!("atrium.url must be an http(s) URL");
        }
        if self.agent.max_concurrent == 0 {
            bail!("agent.max_concurrent must be at least 1");
        }
        if self.agent.runs_per_user_per_hour == 0 {
            bail!("agent.runs_per_user_per_hour must be at least 1");
        }
        if self.agent.model.trim().is_empty() {
            bail!("agent.model is empty: give a slug from `codex debug models`");
        }
        if !matches!(
            self.agent.reasoning_effort.as_str(),
            "none" | "minimal" | "low" | "medium" | "high" | "xhigh"
        ) {
            bail!(
                "agent.reasoning_effort {:?} is not one of none, minimal, low, medium, high, xhigh",
                self.agent.reasoning_effort
            );
        }
        Ok(())
    }

    /// Checks that the secrets are set, for `--check-config` and start-up.
    pub fn check_env(&self) -> anyhow::Result<()> {
        let owner = self.atrium.owner_token_env.iter();
        for name in [&self.discord.token_env, &self.atrium.token_env]
            .into_iter()
            .chain(owner)
        {
            if std::env::var(name).map_or(true, |v| v.trim().is_empty()) {
                bail!("{name} is not set");
            }
        }
        Ok(())
    }

    /// The access for a turn by `user`: the owner's token only in the
    /// owner's own DM (`dm`), when one is configured; the work token
    /// everywhere else, the owner's turns in the server included.
    pub fn access(&self, user: u64, dm: bool) -> Access {
        if dm && user == self.discord.owner && self.atrium.owner_token_env.is_some() {
            Access::Owner
        } else {
            Access::Work
        }
    }

    /// The env var holding the hub token for `access`.
    pub fn token_env(&self, access: Access) -> &str {
        match (access, &self.atrium.owner_token_env) {
            (Access::Owner, Some(env)) => env,
            _ => &self.atrium.token_env,
        }
    }

    /// The Atrium person id for a Discord user, when configured.
    pub fn person(&self, discord_user: u64) -> Option<&str> {
        self.discord
            .people
            .get(&discord_user.to_string())
            .map(String::as_str)
    }

    pub fn db_path(&self) -> PathBuf {
        self.state_dir.join("discord.sqlite")
    }

    /// The patched model catalog Codex reads (`model_catalog_json`).
    pub fn catalog_path(&self) -> PathBuf {
        self.state_dir.join("model-catalog.json")
    }

    /// The agent's working folder: empty, so there is nothing to read.
    pub fn work_dir(&self) -> PathBuf {
        self.state_dir.join("work")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../../deploy/discord.example.yaml");

    #[test]
    fn the_example_config_parses() {
        let c: Config = serde_yaml_ng::from_str(EXAMPLE).unwrap();
        c.validate().unwrap();
        assert_eq!(c.discord.token_env, "ATRIUM_DISCORD_TOKEN");
        assert_eq!(c.agent.max_concurrent, 2);
        assert!(c.person(111111111111111111).is_some());
        assert!(c.person(5).is_none());
    }

    #[test]
    fn bad_configs_are_refused() {
        let base: serde_yaml_ng::Value = serde_yaml_ng::from_str(EXAMPLE).unwrap();
        let refused = |edit: &dyn Fn(&mut serde_yaml_ng::Value)| {
            let mut v = base.clone();
            edit(&mut v);
            let c: Config = serde_yaml_ng::from_value(v).unwrap();
            c.validate().unwrap_err().to_string()
        };
        assert!(
            refused(&|v| v["discord"]["guilds"] = serde_yaml_ng::Value::Sequence(vec![]))
                .contains("guilds")
        );
        assert!(refused(&|v| v["atrium"]["url"] = "hermes-live:7410".into()).contains("url"));
        assert!(
            refused(&|v| v["agent"]["reasoning_effort"] = "extreme".into())
                .contains("reasoning_effort")
        );
        assert!(
            refused(&|v| {
                v["discord"]["people"] = serde_yaml_ng::from_str("{ivan: ivan-sakal}").unwrap()
            })
            .contains("not a Discord user id")
        );
    }

    #[test]
    fn only_the_owners_dm_gets_the_owners_token() {
        let mut c: Config = serde_yaml_ng::from_str(EXAMPLE).unwrap();
        let owner = c.discord.owner;
        assert_eq!(c.access(owner, true), Access::Owner);
        assert_eq!(c.token_env(Access::Owner), "ATRIUM_OWNER_TOKEN");
        assert_eq!(c.access(owner, false), Access::Work);
        assert_eq!(c.access(5, true), Access::Work);
        assert_eq!(c.token_env(Access::Work), "ATRIUM_TOKEN");
        c.atrium.owner_token_env = None;
        assert_eq!(c.access(owner, true), Access::Work);
        assert_eq!(c.token_env(Access::Owner), "ATRIUM_TOKEN");
        c.atrium.owner_token_env = Some("ATRIUM_TOKEN".into());
        assert!(
            c.validate()
                .unwrap_err()
                .to_string()
                .contains("owner_token_env")
        );
    }

    #[test]
    fn unknown_keys_are_refused() {
        let text = format!("{EXAMPLE}\nextra: 1\n");
        assert!(serde_yaml_ng::from_str::<Config>(&text).is_err());
    }
}
