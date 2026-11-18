//! Shared contracts for atrium: the canonical model, connector traits,
//! mapping file format, capture payloads, suggestions and inbox items, the HTTP API's
//! request and response types, and config.
//!
//! Every other crate depends on this one; this crate depends on no
//! connector. Changes here affect every track, so keep them additive.

pub mod api;
pub mod capture;
pub mod config;
pub mod connector;
pub mod context;
pub mod error;
pub mod inbox;
pub mod knowledge;
pub mod mapping;
pub mod model;
pub mod suggestion;

pub use error::{Error, Result};
