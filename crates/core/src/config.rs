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
    pub ai: Option<AiConfig>,
    pub kb: Option<KbConfig>,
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
    /// `lifehub-hub token create`.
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
    /// Whether lifehub may write to this workspace. Off by default: an
    /// account is read-only unless the config says `writable: true`.
    #[serde(default)]
    pub writable: bool,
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
        names.extend(self.ai.as_ref().and_then(|ai| ai.openai_key_env.as_deref()));
        if let Some(kb) = &self.kb {
            names.extend(kb.embedders.iter().filter_map(|e| e.key_env.as_deref()));
        }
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
                "LIFEHUB_API_TOKEN",
                "LIFEHUB_NOTION_PERSONAL_TOKEN",
                "LIFEHUB_NOTION_WORK_TOKEN",
                "LIFEHUB_OPENAI_API_KEY"
            ]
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
        kb.embedders[0].key_env = Some("LIFEHUB_EMBED_KEY".into());
        assert!(c.secret_env_vars().contains(&"LIFEHUB_EMBED_KEY"));
    }
}
