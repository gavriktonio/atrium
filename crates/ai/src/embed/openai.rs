use std::time::Duration;

use async_trait::async_trait;
use lifehub_core::Result;
use serde_json::{Value, json};

use super::fit;
use crate::Embedder;
use crate::util::{http_err, provider_err, trim_url};

const BATCH: usize = 64;

/// Any OpenAI-compatible `POST {base_url}/embeddings`: OpenAI itself,
/// cloud hosts of open models, or a llama.cpp server on the VPS.
pub struct OpenAiEmbedder {
    name: String,
    client: reqwest::Client,
    base_url: String,
    model: String,
    api_key: Option<String>,
    space: String,
    dims: usize,
    query_instruction: Option<String>,
}

impl OpenAiEmbedder {
    /// `base_url` includes the version, e.g. `https://api.openai.com/v1`.
    pub fn new(
        name: &str,
        base_url: &str,
        model: &str,
        api_key: Option<String>,
        space: &str,
        dims: usize,
    ) -> Self {
        Self {
            name: name.to_string(),
            client: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(120))
                .build()
                .expect("reqwest client"),
            base_url: trim_url(base_url),
            model: model.to_string(),
            api_key,
            space: space.to_string(),
            dims,
            query_instruction: None,
        }
    }

    pub fn with_query_instruction(mut self, instruction: Option<&str>) -> Self {
        self.query_instruction = instruction.map(str::to_string);
        self
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let mut req = self
            .client
            .post(format!("{}/embeddings", self.base_url))
            .json(&json!({"model": self.model, "input": texts, "encoding_format": "float"}));
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key);
        }
        let res = req.send().await.map_err(|e| http_err(&self.name, e))?;
        let status = res.status();
        if status.as_u16() == 429 {
            return Err(lifehub_core::Error::RateLimited(30));
        }
        let body: Value = res.json().await.map_err(|e| http_err(&self.name, e))?;
        if !status.is_success() {
            return Err(provider_err(
                &self.name,
                format!("HTTP {status}: {}", body["error"]),
            ));
        }
        let mut rows: Vec<(usize, Vec<f32>)> = body["data"]
            .as_array()
            .ok_or_else(|| provider_err(&self.name, "response has no data"))?
            .iter()
            .map(|d| {
                let idx = d["index"].as_u64().unwrap_or(0) as usize;
                let v: Vec<f32> = serde_json::from_value(d["embedding"].clone())
                    .map_err(|e| provider_err(&self.name, format!("bad embedding: {e}")))?;
                Ok((idx, v))
            })
            .collect::<Result<_>>()?;
        if rows.len() != texts.len() {
            return Err(provider_err(&self.name, "embedding count mismatch"));
        }
        rows.sort_by_key(|(i, _)| *i);
        rows.into_iter()
            .map(|(_, v)| fit(v, self.dims, &self.name))
            .collect()
    }
}

#[async_trait]
impl Embedder for OpenAiEmbedder {
    fn space(&self) -> &str {
        &self.space
    }

    fn dimensions(&self) -> usize {
        self.dims
    }

    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let mut out = Vec::with_capacity(texts.len());
        for batch in texts.chunks(BATCH) {
            out.extend(self.embed_batch(batch).await?);
        }
        Ok(out)
    }

    async fn embed_query(&self, text: &str) -> Result<Vec<f32>> {
        let q = format!("{}{text}", self.query_instruction.as_deref().unwrap_or(""));
        let mut v = self.embed_batch(&[q]).await?;
        Ok(v.pop().expect("one embedding"))
    }
}
