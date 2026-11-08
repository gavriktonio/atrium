use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use lifehub_core::{Error, Result};
use serde_json::Value;

use crate::{JsonRequest, LlmProvider};

type Responder = Box<dyn Fn(&JsonRequest) -> Result<Value> + Send + Sync>;

/// Test provider: answers with a closure and counts calls.
pub struct MockProvider {
    name: String,
    local: bool,
    available: bool,
    responder: Responder,
    calls: AtomicUsize,
    last: Mutex<Option<JsonRequest>>,
}

impl MockProvider {
    pub fn new(
        name: &str,
        responder: impl Fn(&JsonRequest) -> Result<Value> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: name.to_string(),
            local: false,
            available: true,
            responder: Box::new(responder),
            calls: AtomicUsize::new(0),
            last: Mutex::new(None),
        }
    }

    pub fn fixed(name: &str, answer: Value) -> Self {
        Self::new(name, move |_| Ok(answer.clone()))
    }

    pub fn failing(name: &str) -> Self {
        Self::new(name, |_| Err(Error::connector("mock", "boom")))
    }

    pub fn local(mut self) -> Self {
        self.local = true;
        self
    }

    pub fn unavailable(mut self) -> Self {
        self.available = false;
        self
    }

    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    pub fn last_request(&self) -> Option<JsonRequest> {
        self.last.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmProvider for MockProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn is_local(&self) -> bool {
        self.local
    }

    async fn available(&self) -> bool {
        self.available
    }

    async fn complete_json(&self, req: &JsonRequest) -> Result<Value> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.last.lock().unwrap() = Some(req.clone());
        (self.responder)(req)
    }
}
