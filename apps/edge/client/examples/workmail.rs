//! Classifies recent work mail from Apple Mail as the watcher would, on the
//! Mac's Ollama, without sending anything to the hub. Prints labels, who
//! decided and item kinds only, never a subject or a body.
//!
//! ```sh
//! cargo run -p atrium-edge-client --features mail --example workmail -- <account> [days]
//! ```

use std::path::PathBuf;
use std::time::Instant;

use atrium_ai::email::{Classifier, Context, Models};
use atrium_edge_client::applemail::{self, WorkMailSettings};
use atrium_edge_client::workmail::email_of;

#[tokio::main]
async fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let account = args.first().ok_or("workmail <account> [days]")?;
    let days: i64 = args.get(1).and_then(|d| d.parse().ok()).unwrap_or(3);
    let home = PathBuf::from(std::env::var("HOME").map_err(|e| e.to_string())?);
    let dir = applemail::store_dir(&home)?;
    let since = chrono::Utc::now() - chrono::Duration::days(days);
    let (mail, _) = applemail::read_new(&dir, account, 0, since, 200)?;
    let s = WorkMailSettings::default();
    let classifier = Classifier::new(Models::new(&s.ollama_url, None, None, None));
    let ctx = Context::default();
    let (mut items, mut skipped) = (0, 0);
    for m in &mail {
        let start = Instant::now();
        let d = classifier
            .classify(&email_of(m, &s.mailbox), &ctx, None)
            .await
            .map_err(|e| e.to_string())?;
        let kinds: Vec<String> = d.items.iter().map(|i| format!("{:?}", i.kind)).collect();
        println!(
            "{:>5}  {:<13} by {:<9} {:>4.1}s  {}",
            m.rowid,
            d.leaf.as_str(),
            d.by.as_str(),
            start.elapsed().as_secs_f32(),
            kinds.join(", ")
        );
        if d.actionable {
            items += d.items.len();
        } else {
            skipped += 1;
        }
    }
    println!("{} emails: {items} items, {skipped} skipped", mail.len());
    Ok(())
}
