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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiConfig {
    /// e.g. `http://antons-macbook-pro:11434`.
    pub ollama_url: Option<String>,
    pub ollama_model: Option<String>,
    pub openai_model: Option<String>,
    pub openai_key_env: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KbConfig {
    /// `openai` (default) or `ollama`.
    pub embedder: Option<String>,
    pub embedding_model: Option<String>,
}

impl Config {
    pub fn from_yaml(text: &str) -> Result<Self> {
        serde_yaml_ng::from_str(text).map_err(|e| Error::Config(e.to_string()))
    }

    pub fn load(path: &std::path::Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| Error::Config(format!("{}: {e}", path.display())))?;
        Self::from_yaml(&text)
    }

    /// Names of every secret env var the config refers to (`*_env` fields).
    /// When you add an `_env` field, add it here too.
    pub fn secret_env_vars(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.notion.iter().map(|n| n.token_env.as_str()).collect();
        names.extend(self.ai.as_ref().and_then(|ai| ai.openai_key_env.as_deref()));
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
                "LIFEHUB_NOTION_PERSONAL_TOKEN",
                "LIFEHUB_NOTION_WORK_TOKEN",
                "LIFEHUB_OPENAI_API_KEY"
            ]
        );
    }
}
