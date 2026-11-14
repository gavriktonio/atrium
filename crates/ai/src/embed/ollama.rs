use std::time::Duration;

use async_trait::async_trait;
use atrium_core::Result;
use serde_json::{Value, json};

use super::fit;
use crate::Embedder;
use crate::util::{http_err, provider_err, trim_url};

const BATCH: usize = 32;

/// Ollama's `/api/embed` (the Mac or the desktop PC).
pub struct OllamaEmbedder {
    name: String,
    client: reqwest::Client,
    base_url: String,
    model: String,
    space: String,
    dims: usize,
    query_instruction: Option<String>,
    keep_alive: Option<String>,
}

impl OllamaEmbedder {
    pub fn new(name: &str, base_url: &str, model: &str, space: &str, dims: usize) -> Self {
        Self {
            name: name.to_string(),
            client: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(3))
                .timeout(Duration::from_secs(120))
                .build()
                .expect("reqwest client"),
            base_url: trim_url(base_url),
            model: model.to_string(),
            space: space.to_string(),
            dims,
            query_instruction: None,
            keep_alive: None,
        }
    }

    /// How long Ollama keeps the model loaded after a request (`60s`).
    pub fn with_keep_alive(mut self, keep_alive: &str) -> Self {
        self.keep_alive = Some(keep_alive.to_owned());
        self
    }

    pub fn with_query_instruction(mut self, instruction: Option<&str>) -> Self {
        self.query_instruction = instruction.map(str::to_string);
        self
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let mut body = json!({"model": self.model, "input": texts, "truncate": true});
        if let Some(k) = &self.keep_alive {
            body["keep_alive"] = k.as_str().into();
        }
        let res = self
            .client
            .post(format!("{}/api/embed", self.base_url))
            .json(&body)
            .send()
            .await
            .map_err(|e| http_err(&self.name, e))?;
        let status = res.status();
        let body: Value = res.json().await.map_err(|e| http_err(&self.name, e))?;
        if !status.is_success() {
            return Err(provider_err(&self.name, format!("HTTP {status}: {body}")));
        }
        let rows: Vec<Vec<f32>> = serde_json::from_value(body["embeddings"].clone())
            .map_err(|e| provider_err(&self.name, format!("bad embeddings: {e}")))?;
        if rows.len() != texts.len() {
            return Err(provider_err(&self.name, "embedding count mismatch"));
        }
        rows.into_iter()
            .map(|v| fit(v, self.dims, &self.name))
            .collect()
    }
}

#[async_trait]
impl Embedder for OllamaEmbedder {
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
