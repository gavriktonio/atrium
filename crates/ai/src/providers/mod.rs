//! [`crate::LlmProvider`] implementations.

mod codex;
mod mock;
mod ollama;
mod openai;

pub use codex::CodexCliProvider;
pub use mock::MockProvider;
pub use ollama::OllamaProvider;
pub use openai::OpenAiProvider;

/// Default local chat model on the Mac.
pub const DEFAULT_OLLAMA_MODEL: &str = "qwen3.8:27b-dflash2-nvfp4";
pub const DEFAULT_OLLAMA_URL: &str = "http://127.0.0.1:11434";
/// Cheapest current OpenAI model that does structured output well
/// (checked on developers.openai.com/api/docs/models, 2026-11-08).
pub const DEFAULT_OPENAI_MODEL: &str = "gpt-6-luna";
