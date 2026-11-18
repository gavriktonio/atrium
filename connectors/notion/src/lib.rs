//! Notion connector (API 2025-09-03, data sources): project discovery, task
//! read/write through mapping files, incremental sync.
//!
//! - [`client`]: thin typed REST client, one per integration token.
//! - [`schema`]: data source introspection.
//! - [`engine`]: applies a mapping file in both directions.
//! - [`discovery`]: project pages → databases → data sources, classified.
//! - [`connector`]: the `atrium_core` connector traits.
//! - [`draft`]: mapping YAML skeletons for the mapping wizard.
//! - [`content`]: page blocks as Markdown for the knowledge base.
//! - [`idempotency`]: key → page records for idempotent creates.
//! - [`knowledge`]: links to ids and readable properties, for the knowledge base.
//!
//! Owned by track M1.

pub mod api;
pub mod body;
pub mod client;
pub mod connections;
pub mod connector;
pub mod content;
pub mod discovery;
pub mod draft;
pub mod engine;
pub mod idempotency;
pub mod knowledge;
pub mod recurrence;
pub mod schema;
pub mod series;

pub use client::{NotionClient, NotionError};
pub use connector::{NotionConnector, NotionOptions};
pub use engine::{Directory, TaskMapper};
