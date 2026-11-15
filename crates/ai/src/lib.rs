//! AI router: picks a provider per job (local Qwen first, cloud fallback,
//! ADR 0003 / ADR 0008) and runs structured-output requests.
//!
//! - [`providers`]: Ollama, the ChatGPT subscription through the Codex CLI,
//!   and the OpenAI API.
//! - [`router::Router`]: tries providers in order and honours [`Privacy`].
//! - [`embed`]: [`Embedder`] implementations for the knowledge base.
//! - [`jobs`]: concrete jobs such as `guess_task_properties`.
//! - [`email`]: email classification (ADR 0033), for the hub and the app.
//! - [`prompts`]: versioned prompt templates from `crates/ai/prompts/`.

use async_trait::async_trait;
use atrium_core::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod dates;
pub mod email;
pub mod embed;
pub mod eval;
pub mod jobs;
pub mod prompts;
pub mod providers;
pub mod router;
mod util;

pub use router::{Routed, Router};

/// Where a job's data may be sent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Privacy {
    /// Only local providers (the Mac's Ollama). If none is reachable the job
    /// fails with [`atrium_core::Error::Unavailable`] so the caller can queue it.
    LocalOnly,
    /// Any provider. The default for every job (ADR 0003).
    #[default]
    CloudOk,
}

/// A request whose answer must match `schema` (JSON Schema).
#[derive(Debug, Clone)]
pub struct JsonRequest {
    /// Prompt template id, e.g. `guess_task_properties/v1`.
    pub template: String,
    pub system: String,
    pub user: String,
    pub schema: Value,
    pub privacy: Privacy,
    /// Too hard for the local model: go to the cloud first.
    pub hard: bool,
}

impl JsonRequest {
    pub fn new(
        template: impl Into<String>,
        system: impl Into<String>,
        user: impl Into<String>,
        schema: Value,
    ) -> Self {
        Self {
            template: template.into(),
            system: system.into(),
            user: user.into(),
            schema,
            privacy: Privacy::default(),
            hard: false,
        }
    }
}

#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn name(&self) -> &str;
    /// Data stays on the user's own machines (used for [`Privacy::LocalOnly`]).
    fn is_local(&self) -> bool {
        false
    }
    /// Cheap reachability check (e.g. the Mac is awake and Ollama answers).
    async fn available(&self) -> bool;
    async fn complete_json(&self, req: &JsonRequest) -> Result<Value>;
}

#[async_trait]
pub trait Embedder: Send + Sync {
    /// Id of the embedding space, e.g. `qwen3-embedding-0.6b@1024`. Vectors
    /// are only comparable within one space; a new space means a re-embed.
    fn space(&self) -> &str;
    fn dimensions(&self) -> usize;
    /// Embeds documents.
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
    /// Embeds a search query. Models trained with a query instruction
    /// (Qwen3-Embedding) get it here; the default embeds the text as is.
    async fn embed_query(&self, text: &str) -> Result<Vec<f32>> {
        let mut v = self.embed(&[text.to_string()]).await?;
        v.pop()
            .ok_or_else(|| atrium_core::Error::Unavailable("embedder returned nothing".into()))
    }
}
