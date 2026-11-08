use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use lifehub_core::{Error, Result};

use crate::Embedder;

/// After an endpoint fails, skip it for this long.
const COOL_DOWN: Duration = Duration::from_secs(60);

/// Endpoints serving the same embedding space, tried in order. An endpoint
/// that fails is skipped for a minute so a sleeping Mac does not stall
/// every batch.
pub struct FallbackEmbedder {
    members: Vec<Arc<dyn Embedder>>,
    down_until: Mutex<Vec<Option<Instant>>>,
    space: String,
    dims: usize,
}

impl FallbackEmbedder {
    pub fn new(members: Vec<Arc<dyn Embedder>>) -> Result<Self> {
        let first = members
            .first()
            .ok_or_else(|| Error::Config("no embedders configured".into()))?;
        let (space, dims) = (first.space().to_string(), first.dimensions());
        if let Some(odd) = members
            .iter()
            .find(|m| m.space() != space || m.dimensions() != dims)
        {
            return Err(Error::Config(format!(
                "embedders must share one space: {space} vs {}",
                odd.space()
            )));
        }
        Ok(Self {
            down_until: Mutex::new(vec![None; members.len()]),
            members,
            space,
            dims,
        })
    }

    fn order(&self) -> Vec<usize> {
        let now = Instant::now();
        let down = self.down_until.lock().expect("lock");
        let (up, cooling): (Vec<usize>, Vec<usize>) =
            (0..self.members.len()).partition(|&i| down[i].is_none_or(|t| t <= now));
        // Cooling endpoints are a last resort, not excluded.
        up.into_iter().chain(cooling).collect()
    }

    fn mark(&self, i: usize, ok: bool) {
        self.down_until.lock().expect("lock")[i] = (!ok).then(|| Instant::now() + COOL_DOWN);
    }

    async fn run(&self, job: Job<'_>) -> Result<Vec<Vec<f32>>> {
        let mut errors = Vec::new();
        for i in self.order() {
            let member = &self.members[i];
            let res = match job {
                Job::Documents(texts) => member.embed(texts).await,
                Job::Query(text) => member.embed_query(text).await.map(|v| vec![v]),
            };
            match res {
                Ok(v) => {
                    self.mark(i, true);
                    return Ok(v);
                }
                Err(e) => {
                    tracing::warn!("embedder #{i} failed: {e}");
                    self.mark(i, false);
                    errors.push(e.to_string());
                }
            }
        }
        Err(Error::Unavailable(format!(
            "no embedder for {} answered: {}",
            self.space,
            errors.join("; ")
        )))
    }
}

#[derive(Clone, Copy)]
enum Job<'a> {
    Documents(&'a [String]),
    Query(&'a str),
}

#[async_trait]
impl Embedder for FallbackEmbedder {
    fn space(&self) -> &str {
        &self.space
    }

    fn dimensions(&self) -> usize {
        self.dims
    }

    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.run(Job::Documents(texts)).await
    }

    async fn embed_query(&self, text: &str) -> Result<Vec<f32>> {
        let mut v = self.run(Job::Query(text)).await?;
        Ok(v.pop().expect("one embedding"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embed::MockEmbedder;

    #[tokio::test]
    async fn falls_through_to_a_working_endpoint() {
        let down = Arc::new(MockEmbedder::new(8).failing());
        let up = Arc::new(MockEmbedder::new(8));
        let f = FallbackEmbedder::new(vec![down.clone(), up.clone()]).unwrap();
        let v = f.embed(&["hello".into()]).await.unwrap();
        assert_eq!(v[0].len(), 8);
        assert_eq!(down.calls(), 1);
        // The failed endpoint is cooling down: the next call goes straight to `up`.
        f.embed(&["again".into()]).await.unwrap();
        assert_eq!(down.calls(), 1);
        assert_eq!(up.calls(), 2);
    }

    #[test]
    fn rejects_mixed_spaces() {
        let a: Arc<dyn Embedder> = Arc::new(MockEmbedder::new(8));
        let b: Arc<dyn Embedder> = Arc::new(MockEmbedder::new(16));
        assert!(FallbackEmbedder::new(vec![a, b]).is_err());
    }
}
