//! Prints the Today widget's snapshot (ADR 0027) built from an app data
//! folder's cache and preferences, as the app would write it to
//! `widget/today.json`. For working on the widget's look without the app:
//!
//! ```sh
//! cargo run -p atrium-edge-client --example widget -- \
//!   ~/Library/Application\ Support/dev.atrium.edge > /tmp/today.json
//! ```
//!
//! It only reads the folder. The snapshot holds real task titles: keep it
//! out of the repository.

use std::path::PathBuf;
use std::sync::Arc;

use atrium_edge_client::views::ViewKey;
use atrium_edge_client::widget::{Input, Widget};
use atrium_edge_client::{
    Connection, Dashboard, FilePrefs, PrefsStore, Settled, SharedClient, Sink, Store, WriteQueue,
};

struct Quiet;

impl Sink for Quiet {
    fn views_changed(&self, _: &[ViewKey]) {}
    fn write_settled(&self, _: &Settled) {}
    fn connection_changed(&self, _: &Connection) {}
}

fn main() -> std::io::Result<()> {
    let Some(dir) = std::env::args().nth(1).map(PathBuf::from) else {
        eprintln!("usage: widget <app data folder>");
        std::process::exit(2);
    };
    let dash = Dashboard::new(
        Arc::new(SharedClient::default()),
        Store::open(&dir.join("cache"))?,
        WriteQueue::open(&dir.join("queue").join("writes"))?,
        "example",
        Arc::new(Quiet),
    );
    let prefs = FilePrefs::new(dir.join("prefs.json")).load();
    let connection = Connection {
        configured: true,
        ..Connection::default()
    };
    let input = Input::from_dashboard(&dash, prefs, &connection);
    let widget = Widget::new(std::env::temp_dir().join("atrium-widget-example"));
    let snapshot = widget.snapshot(&input, chrono::Utc::now());
    println!("{}", serde_json::to_string_pretty(&snapshot)?);
    Ok(())
}
