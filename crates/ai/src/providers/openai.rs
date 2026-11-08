use std::time::Duration;

use async_trait::async_trait;
use lifehub_core::Result;
use serde_json::{Value, json};

use crate::util::{http_err, parse_json_answer, provider_err, trim_url};
use crate::{JsonRequest, LlmProvider};

/// OpenAI Responses API (`POST /v1/responses`) with structured outputs
/// (`text.format` of type `json_schema`, strict). Needs an API key.
pub struct OpenAiProvider {
    client: reqwest::Client,
    base_url: String,
    model: String,
    api_key: String,
    /// `reasoning.effort`; `none` is valid for gpt-6-luna and gpt-6.1-terra.
    reasoning_effort: Option<String>,
    timeout: Duration,
}

impl OpenAiProvider {
    pub fn new(model: &str, api_key: String) -> Self {
        Self {
            client: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .build()
                .expect("reqwest client"),
            base_url: "https://api.openai.com/v1".into(),
            model: model.to_string(),
            api_key,
            reasoning_effort: None,
            timeout: Duration::from_secs(90),
        }
    }

    pub fn with_base_url(mut self, url: &str) -> Self {
        self.base_url = trim_url(url);
        self
    }

    pub fn with_reasoning_effort(mut self, effort: Option<&str>) -> Self {
        self.reasoning_effort = effort.map(str::to_string);
        self
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub(crate) fn body(&self, req: &JsonRequest) -> Value {
        let name: String = req
            .template
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let mut body = json!({
            "model": self.model,
            "input": [
                {"role": "system", "content": req.system},
                {"role": "user", "content": req.user},
            ],
            "text": {"format": {
                "type": "json_schema",
                "name": name,
                "schema": req.schema,
                "strict": true,
            }},
            "store": false,
        });
        if let Some(effort) = &self.reasoning_effort {
            body["reasoning"] = json!({ "effort": effort });
        }
        body
    }
}

/// Concatenates the `output_text` parts of a Responses API answer.
pub(crate) fn output_text(body: &Value) -> Result<String> {
    let mut text = String::new();
    for item in body["output"].as_array().into_iter().flatten() {
        if item["type"] != "message" {
            continue;
        }
        for part in item["content"].as_array().into_iter().flatten() {
            match part["type"].as_str() {
                Some("output_text") => text.push_str(part["text"].as_str().unwrap_or_default()),
                Some("refusal") => {
                    return Err(provider_err(
                        "openai",
                        format!("refused: {}", part["refusal"].as_str().unwrap_or_default()),
                    ));
                }
                _ => {}
            }
        }
    }
    if text.is_empty() {
        let reason = &body["incomplete_details"]["reason"];
        return Err(provider_err(
            "openai",
            format!(
                "no output text (status {}, reason {reason})",
                body["status"]
            ),
        ));
    }
    Ok(text)
}

#[async_trait]
impl LlmProvider for OpenAiProvider {
    fn name(&self) -> &str {
        "openai"
    }

    async fn available(&self) -> bool {
        !self.api_key.is_empty()
    }

    async fn complete_json(&self, req: &JsonRequest) -> Result<Value> {
        let res = self
            .client
            .post(format!("{}/responses", self.base_url))
            .bearer_auth(&self.api_key)
            .timeout(self.timeout)
            .json(&self.body(req))
            .send()
            .await
            .map_err(|e| http_err("openai", e))?;
        let status = res.status();
        if status.as_u16() == 429 {
            let wait = res
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()?.parse().ok())
                .unwrap_or(30);
            return Err(lifehub_core::Error::RateLimited(wait));
        }
        let body: Value = res.json().await.map_err(|e| http_err("openai", e))?;
        if !status.is_success() {
            return Err(provider_err(
                "openai",
                format!("HTTP {status}: {}", body["error"]["message"]),
            ));
        }
        parse_json_answer("openai", &output_text(&body)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_is_strict_json_schema() {
        let p = OpenAiProvider::new("gpt-6-luna", "k".into()).with_reasoning_effort(Some("none"));
        let req = JsonRequest::new("guess/v1", "s", "u", json!({"type": "object"}));
        let b = p.body(&req);
        assert_eq!(b["text"]["format"]["type"], "json_schema");
        assert_eq!(b["text"]["format"]["name"], "guess_v1");
        assert_eq!(b["text"]["format"]["strict"], true);
        assert_eq!(b["reasoning"]["effort"], "none");
    }

    #[test]
    fn reads_output_text_and_refusals() {
        let ok = json!({"output": [
            {"type": "reasoning", "content": []},
            {"type": "message", "content": [{"type": "output_text", "text": "{\"a\":1}"}]}
        ]});
        assert_eq!(output_text(&ok).unwrap(), "{\"a\":1}");
        let refused = json!({"output": [
            {"type": "message", "content": [{"type": "refusal", "refusal": "no"}]}
        ]});
        assert!(output_text(&refused).is_err());
    }
}
