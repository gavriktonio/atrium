//! Google Calendar connector (ADR 0016): service account auth, a small
//! Calendar v3 client, and the mapping between Google events and canonical
//! [`atrium_core::model::Event`]s, including the projection of Notion
//! entries into an Atrium-owned calendar.
//!
//! - [`auth`]: the service account key and its short-lived access tokens.
//! - [`client`]: list, get, insert, update, patch and delete events.
//! - [`convert`]: Google event JSON ↔ canonical events, projection bodies.
//!
//! Writes are only ever issued by the hub's outbox, which also writes the
//! audit log.

pub mod auth;
pub mod client;
pub mod convert;

pub use auth::{ServiceAccountKey, TokenSource};
pub use client::{CalendarClient, GoogleError};

/// The `connector` of every Google [`atrium_core::model::SourceRef`].
pub const CONNECTOR_ID: &str = "google";
