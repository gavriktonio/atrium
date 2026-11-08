//! [`crate::Embedder`] implementations.
//!
//! The knowledge base uses one embedding space (model + dimensions) at a
//! time. Several endpoints can serve that space (the Mac, the desktop PC,
//! llama.cpp on the VPS, a cloud host); [`FallbackEmbedder`] tries them in
//! order (ADR 0007).

mod fallback;
mod mock;
mod ollama;
mod openai;

use std::sync::Arc;

use lifehub_core::config::{AiConfig, EmbedderEndpoint, KbConfig};
use lifehub_core::{Error, Result};

pub use fallback::FallbackEmbedder;
pub use mock::MockEmbedder;
pub use ollama::OllamaEmbedder;
pub use openai::OpenAiEmbedder;

use crate::Embedder;
use crate::providers::DEFAULT_OLLAMA_URL;

/// Default embedding space: Qwen3-Embedding-0.6B, which runs on the Mac,
/// a PC, a small CPU box and several cloud hosts.
pub const DEFAULT_MODEL: &str = "qwen3-embedding-0.6b";
pub const DEFAULT_DIMENSIONS: usize = 1024;
pub const DEFAULT_OLLAMA_MODEL: &str = "qwen3-embedding:0.6b";

/// Query instruction recommended for Qwen3-Embedding; documents get none.
pub const QWEN3_QUERY_INSTRUCTION: &str = "Instruct: Given a search query, retrieve relevant \
     notes, pages and messages from a personal knowledge base\nQuery: ";

/// The instruction a model family expects in front of queries, if any.
pub fn query_instruction_for(model: &str) -> Option<&'static str> {
    let m = model.to_lowercase();
    (m.contains("qwen3-embedding") || m.contains("qwen3_embedding"))
        .then_some(QWEN3_QUERY_INSTRUCTION)
}

/// `<model>@<dimensions>`, e.g. `qwen3-embedding-0.6b@1024`.
pub fn space_id(model: &str, dimensions: usize) -> String {
    format!("{model}@{dimensions}")
}

/// Truncates (Matryoshka) and L2-normalises a vector, so every endpoint of
/// a space returns vectors of the same shape.
pub(crate) fn fit(mut v: Vec<f32>, dims: usize, endpoint: &str) -> Result<Vec<f32>> {
    if v.len() < dims {
        return Err(Error::connector(
            endpoint,
            format!("returned {} dimensions, the space needs {dims}", v.len()),
        ));
    }
    v.truncate(dims);
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        v.iter_mut().for_each(|x| *x /= norm);
    }
    Ok(v)
}

/// Builds the embedder described by the `kb` config section.
///
/// With `embedders` set, each endpoint serves `embedding_model` at
/// `embedding_dimensions`. Without it, `embedder: ollama` (the default)
/// uses Qwen3-Embedding on `ai.ollama_url`, and `embedder: openai` uses
/// `text-embedding-3-small` with `ai.openai_key_env`.
pub fn from_config(kb: Option<&KbConfig>, ai: Option<&AiConfig>) -> Result<Arc<dyn Embedder>> {
    let endpoints: Vec<EmbedderEndpoint> = match kb {
        Some(k) if !k.embedders.is_empty() => k.embedders.clone(),
        _ => match kb.and_then(|k| k.embedder.as_deref()).unwrap_or("ollama") {
            "ollama" => vec![EmbedderEndpoint {
                name: "ollama".into(),
                kind: "ollama".into(),
                url: ai
                    .and_then(|a| a.ollama_url.clone())
                    .unwrap_or_else(|| DEFAULT_OLLAMA_URL.into()),
                model: DEFAULT_OLLAMA_MODEL.into(),
                key_env: None,
            }],
            "openai" => {
                let key_env = ai
                    .and_then(|a| a.openai_key_env.clone())
                    .unwrap_or_else(|| "LIFEHUB_OPENAI_API_KEY".into());
                let model = kb
                    .and_then(|k| k.embedding_model.clone())
                    .unwrap_or_else(|| "text-embedding-3-small".into());
                let dims = kb.and_then(|k| k.embedding_dimensions).unwrap_or(1536);
                let key = lifehub_core::config::secret(&key_env)?;
                return Ok(Arc::new(OpenAiEmbedder::new(
                    "openai",
                    "https://api.openai.com/v1",
                    &model,
                    Some(key),
                    &space_id(&model, dims),
                    dims,
                )));
            }
            other => return Err(Error::Config(format!("unknown kb.embedder {other:?}"))),
        },
    };
    let model = kb
        .and_then(|k| k.embedding_model.clone())
        .unwrap_or_else(|| DEFAULT_MODEL.into());
    let dims = kb
        .and_then(|k| k.embedding_dimensions)
        .unwrap_or(DEFAULT_DIMENSIONS);
    let space = space_id(&model, dims);
    let instruction = query_instruction_for(&model);

    let mut members: Vec<Arc<dyn Embedder>> = Vec::new();
    for e in endpoints {
        let key = match &e.key_env {
            Some(env) => Some(lifehub_core::config::secret(env)?),
            None => None,
        };
        let member: Arc<dyn Embedder> = match e.kind.as_str() {
            "ollama" => Arc::new(
                OllamaEmbedder::new(&e.name, &e.url, &e.model, &space, dims)
                    .with_query_instruction(instruction),
            ),
            "openai" => Arc::new(
                OpenAiEmbedder::new(&e.name, &e.url, &e.model, key, &space, dims)
                    .with_query_instruction(instruction),
            ),
            other => {
                return Err(Error::Config(format!(
                    "embedder {}: unknown kind {other:?}",
                    e.name
                )));
            }
        };
        members.push(member);
    }
    if members.len() == 1 {
        return Ok(members.pop().expect("one member"));
    }
    Ok(Arc::new(FallbackEmbedder::new(members)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_truncates_and_normalises() {
        let v = fit(vec![3.0, 4.0, 12.0], 2, "t").unwrap();
        assert!((v[0] - 0.6).abs() < 1e-6 && (v[1] - 0.8).abs() < 1e-6);
        assert!(fit(vec![1.0], 2, "t").is_err());
    }

    #[test]
    fn example_config_builds_a_fallback_chain() {
        let cfg = lifehub_core::config::Config::from_yaml(include_str!(
            "../../../../config/example.yaml"
        ))
        .unwrap();
        let e = from_config(cfg.kb.as_ref(), cfg.ai.as_ref()).unwrap();
        assert_eq!(e.space(), "qwen3-embedding-0.6b@1024");
        assert_eq!(e.dimensions(), 1024);
    }

    #[test]
    fn qwen_gets_a_query_instruction() {
        assert!(query_instruction_for("Qwen/Qwen3-Embedding-0.6B").is_some());
        assert!(query_instruction_for("text-embedding-3-small").is_none());
    }
}
