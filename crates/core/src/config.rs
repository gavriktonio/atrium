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
        serde_yaml_ng::from_str(text).map_err(|e| Error::Config(e.to_string()))
    }

    pub fn load(path: &std::path::Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| Error::Config(format!("{}: {e}", path.display())))?;
        Self::from_yaml(&text)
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
    }
}
