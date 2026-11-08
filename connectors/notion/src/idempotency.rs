//! Idempotency keys for task creation: which keys already created a page,
//! and which have a create in flight whose outcome is unknown.
//!
//! The full idempotency guarantee needs a **durable** store: the hub backs
//! [`IdempotencyStore`] with SQLite so records survive restarts.
//! [`MemoryIdempotencyStore`] is the in-process default and forgets
//! everything on restart. Without a record, the connector can only find an
//! earlier page by its key property, or by the body marker on pages with
//! the original title created in the last `dedupe_window_days`.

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
    /// An operator gave up on this create; the key must not create anything.
    Abandoned,
}

/// How an operator settles a key left `Pending` by an ambiguous create
/// (see `NotionConnector::resolve_pending`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// The earlier create did not land: allow the next attempt to create.
    Recreate,
    /// Give up: later attempts with this key fail without writing.
    Abandon,
    /// The earlier create landed as this page.
    Committed(String),
}

/// Durable key → page records. Keys are scoped by the connector as
/// `notion:<account>/<data_source_id>/<idempotency key>`.
///
/// **One connector instance per store.** Creates and [`resolve_pending`]
/// calls for a key are serialized by a lock inside the connector instance,
/// not by the store. Two instances sharing a store (or two processes sharing
/// its database) can race: one could resolve a key as `Recreate` while the
/// other's create is in flight. The hub therefore builds exactly one
/// `NotionConnector` per account and shares it.
///
/// [`resolve_pending`]: crate::NotionConnector::resolve_pending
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
