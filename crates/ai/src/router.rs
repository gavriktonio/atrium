//! Picks a provider per job: local first, then the cloud, honouring the
//! job's [`Privacy`] class and `hard` flag (ADR 0003, ADR 0007).

use std::sync::Arc;
use std::time::{Duration, Instant};

use lifehub_core::config::AiConfig;
use lifehub_core::{Error, Result};
use serde_json::Value;

use crate::providers::{
    CodexCliProvider, DEFAULT_OLLAMA_MODEL, DEFAULT_OLLAMA_URL, DEFAULT_OPENAI_MODEL,
    OllamaProvider, OpenAiProvider,
};
use crate::{JsonRequest, LlmProvider, Privacy};

/// One provider the router tried and why it moved on.
#[derive(Debug, Clone)]
pub struct Attempt {
    pub provider: String,
    pub outcome: String,
}

/// A successful answer and which provider gave it.
#[derive(Debug, Clone)]
pub struct Routed {
    pub value: Value,
    pub provider: String,
    pub template: String,
    pub latency: Duration,
    /// Providers skipped or failed before this one.
    pub attempts: Vec<Attempt>,
}

#[derive(Clone, Default)]
pub struct Router {
    providers: Vec<Arc<dyn LlmProvider>>,
}

impl Router {
    /// Providers in preference order; local ones should come first.
    pub fn new(providers: Vec<Arc<dyn LlmProvider>>) -> Self {
        Self { providers }
    }

    /// Ollama, then the configured cloud fallback (`cloud`: `codex` by
    /// default, `openai`, or `none`). An `openai` fallback without its key
    /// env var set is left out with a warning.
    pub fn from_config(cfg: &AiConfig) -> Self {
        let mut providers: Vec<Arc<dyn LlmProvider>> = vec![Arc::new(OllamaProvider::new(
            cfg.ollama_url.as_deref().unwrap_or(DEFAULT_OLLAMA_URL),
            cfg.ollama_model.as_deref().unwrap_or(DEFAULT_OLLAMA_MODEL),
        ))];
        match cfg.cloud.as_deref().unwrap_or("codex") {
            "codex" => providers.push(Arc::new(CodexCliProvider::new(
                cfg.codex_bin.as_deref(),
                cfg.codex_model.as_deref(),
            ))),
            "openai" => {
                let env = cfg
                    .openai_key_env
                    .as_deref()
                    .unwrap_or("LIFEHUB_OPENAI_API_KEY");
                match lifehub_core::config::secret(env) {
                    Ok(key) => providers.push(Arc::new(OpenAiProvider::new(
                        cfg.openai_model.as_deref().unwrap_or(DEFAULT_OPENAI_MODEL),
                        key,
                    ))),
                    Err(e) => tracing::warn!("openai fallback disabled: {e}"),
                }
            }
            "none" => {}
            other => tracing::warn!("unknown ai.cloud value {other:?}; no cloud fallback"),
        }
        Self { providers }
    }

    pub fn providers(&self) -> &[Arc<dyn LlmProvider>] {
        &self.providers
    }

    /// The order to try providers in for this request.
    fn candidates(&self, req: &JsonRequest) -> Vec<&Arc<dyn LlmProvider>> {
        let allowed: Vec<_> = self
            .providers
            .iter()
            .filter(|p| req.privacy == Privacy::CloudOk || p.is_local())
            .collect();
        if !req.hard {
            return allowed;
        }
        // Hard jobs: cloud first, local only as a last resort.
        let (local, cloud): (Vec<_>, Vec<_>) = allowed.into_iter().partition(|p| p.is_local());
        cloud.into_iter().chain(local).collect()
    }

    pub async fn complete_json(&self, req: &JsonRequest) -> Result<Routed> {
        let validator = jsonschema::validator_for(&req.schema).map_err(|e| {
            Error::Config(format!("{}: invalid response schema: {e}", req.template))
        })?;
        let mut attempts = Vec::new();
        for p in self.candidates(req) {
            if !p.available().await {
                attempts.push(Attempt {
                    provider: p.name().to_string(),
                    outcome: "unavailable".into(),
                });
                continue;
            }
            let start = Instant::now();
            let answer = p.complete_json(req).await.and_then(|value| {
                // Output that does not match the schema is a provider failure.
                let problems: Vec<String> = validator
                    .iter_errors(&value)
                    .take(3)
                    .map(|e| format!("{} at {}", e, e.instance_path()))
                    .collect();
                if problems.is_empty() {
                    Ok(value)
                } else {
                    Err(Error::connector(
                        p.name(),
                        format!("answer does not match the schema: {}", problems.join("; ")),
                    ))
                }
            });
            match answer {
                Ok(value) => {
                    let latency = start.elapsed();
                    tracing::info!(
                        template = %req.template,
                        provider = p.name(),
                        latency_ms = latency.as_millis() as u64,
                        "ai job answered"
                    );
                    return Ok(Routed {
                        value,
                        provider: p.name().to_string(),
                        template: req.template.clone(),
                        latency,
                        attempts,
                    });
                }
                Err(e) => {
                    tracing::warn!(template = %req.template, provider = p.name(), "ai job failed: {e}");
                    attempts.push(Attempt {
                        provider: p.name().to_string(),
                        outcome: e.to_string(),
                    });
                }
            }
        }
        let tried = attempts
            .iter()
            .map(|a| format!("{}: {}", a.provider, a.outcome))
            .collect::<Vec<_>>()
            .join("; ");
        Err(match req.privacy {
            Privacy::LocalOnly => Error::Unavailable(format!(
                "queued: local_only job {} needs a local provider ({tried})",
                req.template
            )),
            Privacy::CloudOk => {
                Error::Unavailable(format!("no provider answered {} ({tried})", req.template))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::MockProvider;
    use serde_json::json;

    fn req() -> JsonRequest {
        JsonRequest::new("t/v1", "s", "u", json!({"type": "object"}))
    }

    #[tokio::test]
    async fn prefers_local() {
        let local = Arc::new(MockProvider::fixed("ollama", json!({"by": "local"})).local());
        let cloud = Arc::new(MockProvider::fixed("codex", json!({"by": "cloud"})));
        let r = Router::new(vec![local.clone(), cloud.clone()]);
        let out = r.complete_json(&req()).await.unwrap();
        assert_eq!(out.provider, "ollama");
        assert_eq!(cloud.calls(), 0);
    }

    #[tokio::test]
    async fn falls_back_when_local_unavailable_or_failing() {
        let cloud = Arc::new(MockProvider::fixed("codex", json!({})));
        let r = Router::new(vec![
            Arc::new(
                MockProvider::fixed("ollama", json!({}))
                    .local()
                    .unavailable(),
            ),
            cloud.clone(),
        ]);
        let out = r.complete_json(&req()).await.unwrap();
        assert_eq!(out.provider, "codex");
        assert_eq!(out.attempts[0].outcome, "unavailable");

        let r = Router::new(vec![
            Arc::new(MockProvider::failing("ollama").local()),
            cloud.clone(),
        ]);
        let out = r.complete_json(&req()).await.unwrap();
        assert_eq!(out.provider, "codex");
        assert!(out.attempts[0].outcome.contains("boom"));
    }

    #[tokio::test]
    async fn invalid_local_answer_falls_back() {
        let schema = json!({
            "type": "object",
            "properties": {"title": {"type": "string"}},
            "required": ["title"],
            "additionalProperties": false,
        });
        let q = JsonRequest::new("t/v1", "s", "u", schema);
        for bad in [
            json!({}),
            json!({"title": 3}),
            json!({"title": "x", "extra": 1}),
        ] {
            let local = Arc::new(MockProvider::fixed("ollama", bad).local());
            let cloud = Arc::new(MockProvider::fixed("codex", json!({"title": "ok"})));
            let r = Router::new(vec![local.clone(), cloud.clone()]);
            let out = r.complete_json(&q).await.unwrap();
            assert_eq!(out.provider, "codex");
            assert_eq!(out.value["title"], "ok");
            assert!(
                out.attempts[0]
                    .outcome
                    .contains("does not match the schema")
            );
            assert_eq!(local.calls(), 1);
        }

        // Nobody answers validly: an error, not a bad value.
        let r = Router::new(vec![Arc::new(
            MockProvider::fixed("ollama", json!({})).local(),
        )]);
        assert!(r.complete_json(&q).await.is_err());
    }

    #[tokio::test]
    async fn hard_jobs_go_to_cloud_first() {
        let local = Arc::new(MockProvider::fixed("ollama", json!({})).local());
        let r = Router::new(vec![
            local.clone(),
            Arc::new(MockProvider::fixed("codex", json!({}))),
        ]);
        let mut q = req();
        q.hard = true;
        assert_eq!(r.complete_json(&q).await.unwrap().provider, "codex");
        assert_eq!(local.calls(), 0);
    }

    #[tokio::test]
    async fn local_only_never_reaches_the_cloud() {
        let cloud = Arc::new(MockProvider::fixed("codex", json!({})));
        let r = Router::new(vec![
            Arc::new(
                MockProvider::fixed("ollama", json!({}))
                    .local()
                    .unavailable(),
            ),
            cloud.clone(),
        ]);
        let mut q = req();
        q.privacy = Privacy::LocalOnly;
        let err = r.complete_json(&q).await.unwrap_err();
        assert!(matches!(&err, Error::Unavailable(m) if m.starts_with("queued")));
        assert_eq!(cloud.calls(), 0);
    }

    #[test]
    fn privacy_defaults_to_cloud_ok() {
        assert_eq!(req().privacy, Privacy::CloudOk);
        let p: Privacy = serde_json::from_value(json!("local_only")).unwrap();
        assert_eq!(p, Privacy::LocalOnly);
    }
}
