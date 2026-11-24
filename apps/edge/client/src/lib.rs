//! Everything the edge app does that is not UI or OS-specific, so it works
//! the same on macOS, Windows and Android and is tested on any OS:
//!
//! - [`HubClient`]: the hub's `/v1` API (from `atrium-client`, shared
//!   with the `atrium` CLI).
//! - [`Queue`]: captures waiting for the hub, one JSON file each.
//! - [`flush`]: sends queued captures once the hub is reachable again.
//! - [`Settings`]: `edge.yaml`, and the cached form options.
//! - [`chat`]: the "Start chat" popup's models, surfaces and first message.
//! - [`Dashboard`]: the dashboard's cached [`views`], its [`writes`] and
//!   the hub's live events.
//! - [`prefs`]: how projects are shown (aliases, icons, groups) and the
//!   dashboard's display settings. Archiving is on the hub.
//! - [`widget`]: what the Today widget shows, and its taps as writes.
//! - [`openwhispr`], [`applemail`]: the meeting-note and work-mail
//!   watchers' readers (read-only); `workmail` (feature `mail`) classifies
//!   work mail on the Mac and sends the items to the hub; `ollama_gate`
//!   (feature `mail`) lets other machines reach only Ollama's inference.

pub mod applemail;
pub mod chat;
mod dashboard;
pub mod handoff;
#[cfg(feature = "mail")]
pub mod ollama_gate;
pub mod openwhispr;
pub mod openwhispr_attendees;
pub mod prefs;
mod queue;
mod settings;
pub mod store;
pub mod views;
pub mod widget;
#[cfg(feature = "mail")]
pub mod workmail;
pub mod writes;

pub use atrium_client::{ClientError, HubClient};
pub use dashboard::{Connection, Dashboard, Settled, SharedClient, Sink, TaskDetails};
pub use prefs::{FilePrefs, Prefs, PrefsStore};
pub use queue::{Flushed, Queue, QueuedCapture, RefusedDraft, flush};
pub use settings::{
    OllamaGateSettings, Settings, TEMPLATE, load_options, save_hub_url, save_options,
};
pub use store::{Store, View};
pub use views::ViewKey;
pub use writes::WriteQueue;
