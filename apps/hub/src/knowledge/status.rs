//! Each Knowledge sources row's status text (ADR 0040): how many pages
//! were indexed and when, or why the source cannot be read. Written
//! through the outbox (queue `knowledge:<account>`, action
//! [`STATUS_ACTION`]) and the audit log, only when the text changed and
//! only in writable accounts.

use std::collections::BTreeSet;
use std::time::Duration;

use atrium_store::audit::AuditRecord;
use atrium_store::outbox::{NewEntry, Retry};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::Knowledge;
use super::crawl::SourceSpec;
use super::source::NotionPages;
use super::state::SourceRow;
use crate::db;

pub const STATUS_ACTION: &str = "knowledge.source_status";
/// How long a claimed status write may take.
const LEASE: Duration = Duration::from_secs(60);
/// Notion keeps one rich text item to 2000 characters.
const MAX_STATUS: usize = 1900;

pub fn queue(account: &str) -> String {
    format!("knowledge:{account}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StatusWrite {
    page_id: String,
    property: String,
    text: String,
}

fn clip(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n {
        s.to_owned()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

/// The text a source's row should show.
pub fn status_text(spec: &SourceSpec, row: &SourceRow, documents: usize) -> String {
    let date = row
        .last_crawl
        .map(|t| t.format("%Y-%m-%d").to_string())
        .unwrap_or_default();
    let msg = row.message.as_deref().unwrap_or_default();
    let text = match row.state.as_str() {
        "disabled" => "Off: not indexed.".to_owned(),
        "problem" => format!("⚠ {msg}"),
        "unreadable" => "⚠ Atrium cannot read this page or database. In Notion, open it, \
                         ••• → Connections, and add Atrium's integration."
            .to_owned(),
        "failed" => format!(
            "⚠ Could not read it ({}). The last version stays searchable; Atrium tries again.",
            clip(msg, 200)
        ),
        _ => {
            let mut t = format!(
                "✓ {documents} {} indexed",
                if documents == 1 { "page" } else { "pages" }
            );
            if !date.is_empty() {
                t.push_str(&format!(" · {date}"));
            }
            if let Some(l) = &row.limit_hit {
                t.push_str(&format!(" · ⚠ {l}: split it into smaller sources"));
            }
            if let Some(w) = &spec.warning {
                t.push_str(&format!(" · ⚠ {w}"));
            }
            t
        }
    };
    clip(&text, MAX_STATUS)
}

impl Knowledge {
    /// Queues the status of every row whose text changed, then sends the
    /// queues. Returns how many were queued.
    pub(super) async fn write_statuses(
        &self,
        notion: &dyn NotionPages,
        specs: &[SourceSpec],
        rows: &[SourceRow],
    ) -> usize {
        let counts = self.ingest_kb.counts_by_source().await.unwrap_or_default();
        let mut queued = 0;
        let mut accounts = BTreeSet::new();
        for row in rows {
            let Some(spec) = specs.iter().find(|s| s.id == row.id) else {
                continue;
            };
            let Some(r) = &spec.row else { continue };
            let Some((property, current)) = &r.status else {
                continue;
            };
            let text = status_text(spec, row, counts.get(&spec.id).copied().unwrap_or(0));
            if text.trim() == current.trim() {
                continue;
            }
            if !notion.is_writable(&spec.account) {
                tracing::debug!(source = %spec.id, "kb: read-only account; source status not written");
                continue;
            }
            let write = StatusWrite {
                page_id: r.page_id.clone(),
                property: property.clone(),
                text,
            };
            let key = format!(
                "kb-status:{}:{}",
                r.page_id,
                Utc::now().timestamp_nanos_opt().unwrap_or_default()
            );
            let (outbox, q) = (self.outbox.clone(), queue(&spec.account));
            let Ok(payload) = serde_json::to_value(&write) else {
                continue;
            };
            // Entries are sent oldest first, so a newer text for the same
            // row lands last.
            let res = db::blocking(move || {
                outbox.enqueue(&NewEntry {
                    idempotency_key: &key,
                    connector: &q,
                    action: STATUS_ACTION,
                    payload: &payload,
                })
            })
            .await;
            match res {
                Ok(_) => {
                    queued += 1;
                    accounts.insert(spec.account.clone());
                }
                Err(e) => tracing::warn!(error = %e, "kb: cannot queue a source status"),
            }
        }
        for a in accounts {
            self.send_statuses(notion, &a).await;
        }
        queued
    }

    /// Sends the queued status writes of `account`, one claim at a time.
    pub(super) async fn send_statuses(&self, notion: &dyn NotionPages, account: &str) {
        let q = queue(account);
        loop {
            let (outbox, c) = (self.outbox.clone(), q.clone());
            let claimed = match db::blocking(move || outbox.claim(Some(&c), 1, LEASE)).await {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(error = %e, "kb: cannot claim a source status");
                    return;
                }
            };
            let Some(entry) = claimed.into_iter().next() else {
                return;
            };
            let claim = entry.claim();
            let outbox = self.outbox.clone();
            let w: StatusWrite = match serde_json::from_value(entry.payload.clone()) {
                Ok(w) => w,
                Err(e) => {
                    let msg = format!("bad payload: {e}");
                    let _ = db::blocking(move || outbox.fail(claim, &msg, Retry::Never)).await;
                    continue;
                }
            };
            let sent = if notion.is_writable(account) {
                notion
                    .set_text(account, &w.page_id, &w.property, &w.text)
                    .await
            } else {
                Err(anyhow::anyhow!("notion account is read-only"))
            };
            let (q2, action) = (q.clone(), entry.action.clone());
            match sent {
                Ok(()) => {
                    let detail = json!({ "property": w.property, "text": w.text });
                    let done = db::blocking(move || {
                        outbox.complete(
                            claim,
                            &AuditRecord {
                                connector: &q2,
                                action: &action,
                                target: Some(&w.page_id),
                                detail: Some(&detail),
                            },
                        )
                    })
                    .await;
                    if let Err(e) = done {
                        tracing::error!(error = %e, "kb: cannot complete a source status write");
                    }
                }
                Err(e) => {
                    let msg = format!("{e:#}");
                    tracing::warn!(outbox = claim.id(), error = %msg, "kb: source status not written; the next crawl writes it again");
                    let _ = db::blocking(move || outbox.fail(claim, &msg, Retry::Never)).await;
                }
            }
        }
    }
}
