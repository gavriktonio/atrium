use std::time::Duration;

use async_trait::async_trait;
use atrium_core::Result;
use serde_json::{Value, json};

use crate::util::{http_err, parse_json_answer, provider_err, trim_url};
use crate::{JsonRequest, LlmProvider};

/// Ollama's native `/api/chat` with `format` set to the JSON schema
/// (structured output) and thinking disabled.
pub struct OllamaProvider {
    client: reqwest::Client,
    base_url: String,
    model: String,
    request_timeout: Duration,
    probe_timeout: Duration,
    /// How long Ollama keeps the model loaded after a request (`60s`,
    /// `10m`); Ollama's default when None.
    keep_alive: Option<String>,
}

impl OllamaProvider {
    pub fn new(base_url: &str, model: &str) -> Self {
        Self {
            client: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(3))
                .build()
                .expect("reqwest client"),
            base_url: trim_url(base_url),
            model: model.to_string(),
            // Generous: the first request may have to load a 27B model.
            request_timeout: Duration::from_secs(180),
            probe_timeout: Duration::from_secs(2),
            keep_alive: None,
        }
    }

    pub fn with_keep_alive(mut self, keep_alive: &str) -> Self {
        self.keep_alive = Some(keep_alive.to_owned());
        self
    }

    /// The models Ollama has loaded now (`/api/ps`); empty when it can't
    /// be reached.
    pub async fn loaded(&self) -> Vec<String> {
        let res = self
            .client
            .get(format!("{}/api/ps", self.base_url))
            .timeout(self.probe_timeout)
            .send()
            .await;
        let Ok(res) = res else { return Vec::new() };
        let Ok(ps) = res.json::<Value>().await else {
            return Vec::new();
        };
        ps["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["name"].as_str().map(str::to_owned))
            .collect()
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub(crate) fn chat_body(&self, req: &JsonRequest) -> Value {
        let mut body = json!({
            "model": self.model,
            "messages": [
                {"role": "system", "content": req.system},
                {"role": "user", "content": req.user},
            ],
            "format": req.schema,
            "stream": false,
            "think": false,
            "options": {"temperature": 0},
        });
        if let Some(k) = &self.keep_alive {
            body["keep_alive"] = k.as_str().into();
        }
        body
    }
}

#[async_trait]
impl LlmProvider for OllamaProvider {
    fn name(&self) -> &str {
        "ollama"
    }

    fn is_local(&self) -> bool {
        true
    }

    async fn available(&self) -> bool {
        let res = self
            .client
            .get(format!("{}/api/tags", self.base_url))
            .timeout(self.probe_timeout)
            .send()
            .await;
        let Ok(res) = res else { return false };
        let Ok(tags) = res.json::<Value>().await else {
            return false;
        };
        tags["models"].as_array().is_some_and(|models| {
            models
                .iter()
                .any(|m| m["name"].as_str() == Some(self.model.as_str()))
        })
    }

    async fn complete_json(&self, req: &JsonRequest) -> Result<Value> {
        let res = self
            .client
            .post(format!("{}/api/chat", self.base_url))
            .timeout(self.request_timeout)
            .json(&self.chat_body(req))
            .send()
            .await
            .map_err(|e| http_err("ollama", e))?;
        let status = res.status();
        let body: Value = res.json().await.map_err(|e| http_err("ollama", e))?;
        if !status.is_success() {
            return Err(provider_err("ollama", format!("HTTP {status}: {body}")));
        }
        let content = body["message"]["content"]
            .as_str()
            .ok_or_else(|| provider_err("ollama", "response has no message.content"))?;
        parse_json_answer("ollama", content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_uses_schema_and_disables_thinking() {
        let p = OllamaProvider::new("http://x:11434/", "m");
        let req = JsonRequest::new("t/v1", "sys", "usr", json!({"type": "object"}));
        let b = p.chat_body(&req);
        assert_eq!(b["think"], false);
        assert_eq!(b["format"]["type"], "object");
        assert_eq!(b["messages"][1]["content"], "usr");
        assert_eq!(p.base_url, "http://x:11434");
        assert!(b.get("keep_alive").is_none());
        let b = p.with_keep_alive("60s").chat_body(&req);
        assert_eq!(b["keep_alive"], "60s");
    }
}
