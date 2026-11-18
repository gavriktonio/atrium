use std::time::Duration;

use async_trait::async_trait;
use atrium_core::Result;
use serde_json::{Value, json};

use super::fit;
use crate::Embedder;
use crate::util::{http_err, provider_err, trim_url};

/// Inputs per request. A CPU llama.cpp server (the VPS tier, ADR 0008)
/// embeds a few hundred tokens a second, so 16 chunks of up to ~800 tokens
/// stay well inside the request timeout; cloud hosts take more, but gain
/// little from it.
const BATCH: usize = 16;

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
            return Err(atrium_core::Error::RateLimited(30));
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

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    use super::*;

    /// A one-thread HTTP server speaking llama-server's `/v1/embeddings`
    /// (rows returned in reverse order, unnormalised). Records each request
    /// line and body.
    /// Request line and JSON body of each request.
    type Seen = Arc<Mutex<Vec<(String, Value)>>>;

    fn fake_server(dims: usize) -> (String, Seen) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let mut len = 0;
                loop {
                    let mut h = String::new();
                    reader.read_line(&mut h).unwrap();
                    if h.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; len];
                reader.read_exact(&mut body).unwrap();
                let body: Value = serde_json::from_slice(&body).unwrap();
                let n = body["input"].as_array().unwrap().len();
                let data: Vec<Value> = (0..n)
                    .rev()
                    .map(|i| {
                        let mut v = vec![0.0f32; dims];
                        v[i % dims] = 2.0;
                        json!({"object": "embedding", "index": i, "embedding": v})
                    })
                    .collect();
                let reply = json!({"object": "list", "model": "m", "data": data,
                                   "usage": {"prompt_tokens": 1, "total_tokens": 1}})
                .to_string();
                log.lock()
                    .unwrap()
                    .push((request_line.trim().to_string(), body));
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
            }
        });
        (url, seen)
    }

    #[tokio::test]
    async fn speaks_llama_server_embeddings_in_small_batches() {
        let (url, seen) = fake_server(8);
        let e = OpenAiEmbedder::new("vps", &url, "qwen3-embedding-0.6b", None, "s@4", 4)
            .with_query_instruction(Some("Q: "));
        let texts: Vec<String> = (0..40).map(|i| format!("chunk {i}")).collect();
        let v = e.embed(&texts).await.unwrap();
        assert_eq!(v.len(), 40);
        // Rows are put back in input order, truncated and normalised.
        assert_eq!(v[1], vec![0.0, 1.0, 0.0, 0.0]);
        assert_eq!(v[17], vec![0.0, 1.0, 0.0, 0.0]);
        let q = e.embed_query("where").await.unwrap();
        assert_eq!(q, vec![1.0, 0.0, 0.0, 0.0]);

        let seen = seen.lock().unwrap();
        let sizes: Vec<usize> = seen
            .iter()
            .map(|(_, b)| b["input"].as_array().unwrap().len())
            .collect();
        assert_eq!(sizes, vec![16, 16, 8, 1]);
        assert!(
            seen.iter()
                .all(|(line, _)| line == "POST /v1/embeddings HTTP/1.1")
        );
        assert_eq!(seen[0].1["encoding_format"], "float");
        assert_eq!(seen[0].1["input"][0], "chunk 0");
        // Documents go in bare; only queries get the instruction.
        assert_eq!(seen[3].1["input"][0], "Q: where");
    }
}
