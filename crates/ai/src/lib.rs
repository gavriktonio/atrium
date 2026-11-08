//! AI router: picks a provider per job (local Qwen first, OpenAI fallback,
//! ADR 0003) and runs structured-output requests.
//!
//! Owned by track M2. Only the provider contract is fixed here.

use async_trait::async_trait;
use lifehub_core::Result;
use serde_json::Value;

/// A request whose answer must match `schema` (JSON Schema).
#[derive(Debug, Clone)]
pub struct JsonRequest {
    /// Prompt template id, e.g. `guess_task_properties/v1`.
    pub template: String,
    pub system: String,
    pub user: String,
    pub schema: Value,
}

#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn name(&self) -> &str;
    /// Cheap reachability check (e.g. the Mac is awake and Ollama answers).
    async fn available(&self) -> bool;
    async fn complete_json(&self, req: &JsonRequest) -> Result<Value>;
}

#[async_trait]
pub trait Embedder: Send + Sync {
    fn dimensions(&self) -> usize;
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
}
