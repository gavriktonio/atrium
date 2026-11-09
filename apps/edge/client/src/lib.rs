//! Everything the edge app does that is not UI or OS-specific, so it works
//! the same on macOS and Windows and is tested on any OS:
//!
//! - [`HubClient`]: the hub's `/v1` API.
//! - [`Queue`]: captures waiting for the hub, one JSON file each.
//! - [`flush`]: sends queued captures once the hub is reachable again.
//! - [`Settings`]: `edge.yaml`, and the cached form options.

mod hub;
mod queue;
mod settings;

pub use hub::{ClientError, HubClient};
pub use queue::{Flushed, Queue, QueuedCapture, RefusedDraft, flush};
pub use settings::{Settings, TEMPLATE, load_options, save_options};
