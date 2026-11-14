//! Google connectors. Calendar (ADR 0016): service account auth, a small
//! Calendar v3 client, and the mapping between Google events and canonical
//! [`atrium_core::model::Event`]s, including the projection of Notion
//! entries into an Atrium-owned calendar. Gmail (M8): read-only, as the
//! user through OAuth, with Pub/Sub pull for new mail.
//!
//! - [`auth`]: the service account key and its short-lived access tokens.
//! - [`client`]: list, get, insert, update, patch and delete events.
//! - [`convert`]: Google event JSON ↔ canonical events, projection bodies.
//! - [`oauth`]: signing in as the user, and access tokens from a refresh token.
//! - [`gmail`]: profile, watch, history, messages, and the Pub/Sub pull.
//!
//! Writes are only ever issued by the hub's outbox, which also writes the
//! audit log. Gmail is never written to.

pub mod auth;
pub mod client;
pub mod convert;
pub mod gmail;
pub mod oauth;

pub use auth::{ServiceAccountKey, TokenSource};
pub use client::{CalendarClient, GoogleError};

/// The `connector` of every Google [`atrium_core::model::SourceRef`].
pub const CONNECTOR_ID: &str = "google";
