//! Idempotency keys for task creation: which keys already created a page,
//! and which have a create in flight whose outcome is unknown.
//!
//! The hub backs [`IdempotencyStore`] with SQLite so the record survives
//! restarts. [`MemoryIdempotencyStore`] is the in-process default.

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use lifehub_core::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum KeyState {
    /// A create was sent at `started_at` and its outcome is unknown (it
    /// timed out or failed with a server error after being sent).
    Pending { started_at: DateTime<Utc> },
    /// The key created this page.
    Committed { page_id: String },
}

/// Durable key → page records. Keys are scoped by the connector as
/// `notion:<account>/<data_source_id>/<idempotency key>`.
#[async_trait]
pub trait IdempotencyStore: Send + Sync {
    async fn get(&self, scoped_key: &str) -> Result<Option<KeyState>>;
    async fn put(&self, scoped_key: &str, state: KeyState) -> Result<()>;
    async fn remove(&self, scoped_key: &str) -> Result<()>;
}

/// Keeps records in memory; they are lost when the process exits.
#[derive(Debug, Default)]
pub struct MemoryIdempotencyStore {
    records: Mutex<HashMap<String, KeyState>>,
}

#[async_trait]
impl IdempotencyStore for MemoryIdempotencyStore {
    async fn get(&self, scoped_key: &str) -> Result<Option<KeyState>> {
        Ok(self
            .records
            .lock()
            .expect("idempotency store")
            .get(scoped_key)
            .cloned())
    }

    async fn put(&self, scoped_key: &str, state: KeyState) -> Result<()> {
        self.records
            .lock()
            .expect("idempotency store")
            .insert(scoped_key.to_owned(), state);
        Ok(())
    }

    async fn remove(&self, scoped_key: &str) -> Result<()> {
        self.records
            .lock()
            .expect("idempotency store")
            .remove(scoped_key);
        Ok(())
    }
}
