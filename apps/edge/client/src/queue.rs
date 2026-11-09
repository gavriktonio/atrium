//! Captures made while the hub was unreachable, kept as one JSON file each
//! (`<client id>.json`) until they are sent. A capture the hub refuses for
//! good is renamed to `<client id>.failed.json` and left for inspection.
//! An offline draft the hub refuses is kept under `review/<suggestion
//! id>.json`, so reviewing the suggestion starts from the user's edits.

use std::io;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use lifehub_core::api::{AcceptResponse, WriteStatus};
use lifehub_core::capture::CapturePayload;
use lifehub_core::model::TaskDraft;
use lifehub_core::suggestion::Suggestion;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::HubClient;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuedCapture {
    /// Sent as the capture's client id, so a retry never makes a second
    /// suggestion.
    pub client_id: Uuid,
    pub capture: CapturePayload,
    /// The task as the user submitted it offline. `None` means "review
    /// later": the hub makes a suggestion and the user is notified.
    pub draft: Option<TaskDraft>,
    pub queued_at: DateTime<Utc>,
    #[serde(default)]
    pub attempts: u32,
    pub last_error: Option<String>,
}

/// An offline draft the hub refused, kept until its suggestion is reviewed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefusedDraft {
    pub draft: TaskDraft,
    pub error: String,
}

impl QueuedCapture {
    pub fn new(capture: CapturePayload, draft: Option<TaskDraft>) -> Self {
        Self {
            client_id: Uuid::new_v4(),
            capture,
            draft,
            queued_at: Utc::now(),
            attempts: 0,
            last_error: None,
        }
    }
}

pub struct Queue {
    dir: PathBuf,
}

impl Queue {
    pub fn open(dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(dir.join("review"))?;
        Ok(Self {
            dir: dir.to_owned(),
        })
    }

    fn path(&self, id: Uuid) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// Writes atomically (temporary file + rename).
    pub fn push(&self, q: &QueuedCapture) -> io::Result<()> {
        let tmp = self.dir.join(format!(".{}.tmp", q.client_id));
        std::fs::write(&tmp, serde_json::to_vec_pretty(q)?)?;
        std::fs::rename(&tmp, self.path(q.client_id))
    }

    pub fn remove(&self, id: Uuid) -> io::Result<()> {
        match std::fs::remove_file(self.path(id)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    fn set_aside(&self, id: Uuid) -> io::Result<()> {
        std::fs::rename(self.path(id), self.dir.join(format!("{id}.failed.json")))
    }

    fn refused_path(&self, suggestion: Uuid) -> PathBuf {
        self.dir.join("review").join(format!("{suggestion}.json"))
    }

    /// Keeps a refused offline draft for when its suggestion is reviewed.
    pub fn keep_refused(&self, suggestion: Uuid, refused: &RefusedDraft) -> io::Result<()> {
        let tmp = self.dir.join("review").join(format!(".{suggestion}.tmp"));
        std::fs::write(&tmp, serde_json::to_vec_pretty(refused)?)?;
        std::fs::rename(&tmp, self.refused_path(suggestion))
    }

    /// The user's refused offline draft for a suggestion, if any.
    pub fn refused(&self, suggestion: Uuid) -> Option<RefusedDraft> {
        let bytes = std::fs::read(self.refused_path(suggestion)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn forget_refused(&self, suggestion: Uuid) -> io::Result<()> {
        match std::fs::remove_file(self.refused_path(suggestion)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Queued captures, oldest first. Unreadable files are skipped.
    pub fn list(&self) -> Vec<QueuedCapture> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut out: Vec<QueuedCapture> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".json") && !n.ends_with(".failed.json"))
            })
            .filter_map(|p| {
                let read = std::fs::read(&p).map_err(|e| e.to_string());
                match read.and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string())) {
                    Ok(q) => Some(q),
                    Err(e) => {
                        tracing::warn!(path = %p.display(), error = %e, "unreadable queued capture");
                        None
                    }
                }
            })
            .collect();
        out.sort_by_key(|q| q.queued_at);
        out
    }

    pub fn len(&self) -> usize {
        self.list().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// What [`flush`] did.
#[derive(Debug, Default)]
pub struct Flushed {
    /// Submitted offline and now accepted (sent, or queued on the hub).
    pub sent: Vec<(QueuedCapture, AcceptResponse)>,
    /// Suggestions waiting for the user: "review later" captures, and drafts
    /// the hub would not accept as they were (e.g. a database that is no
    /// longer writable; the user's draft is kept, see [`Queue::refused`]).
    pub to_review: Vec<Suggestion>,
    /// Why each capture refused for good, or whose write failed, was set
    /// aside.
    pub failed: Vec<String>,
    /// Still queued because the hub became unreachable again.
    pub remaining: usize,
}

impl Flushed {
    pub fn is_empty(&self) -> bool {
        self.sent.is_empty() && self.to_review.is_empty() && self.failed.is_empty()
    }
}

/// Sends queued captures in order, stopping at the first sign that the hub
/// is unreachable.
pub async fn flush(client: &HubClient, queue: &Queue) -> Flushed {
    let mut out = Flushed::default();
    let items = queue.list();
    let total = items.len();
    for (i, mut q) in items.into_iter().enumerate() {
        let res = match client.capture(q.client_id, &q.capture).await {
            Ok(res) => res,
            Err(e) if e.is_rejected() => {
                tracing::warn!(id = %q.client_id, error = %e, "queued capture refused; set aside");
                q.last_error = Some(e.to_string());
                let _ = queue.push(&q).and_then(|()| queue.set_aside(q.client_id));
                out.failed.push(e.to_string());
                continue;
            }
            Err(e) => {
                q.attempts += 1;
                q.last_error = Some(e.to_string());
                let _ = queue.push(&q);
                out.remaining = total - i;
                return out;
            }
        };
        match &q.draft {
            None => out.to_review.push(res.suggestion),
            Some(draft) => match client.accept(res.suggestion.id, draft).await {
                Ok(accepted) if accepted.status == WriteStatus::Failed => {
                    // The suggestion is accepted, so it will not come back
                    // for review: keep the draft and say why.
                    let error = accepted.error.unwrap_or_else(|| "the write failed".into());
                    tracing::warn!(id = %q.client_id, %error, "queued task not written; set aside");
                    q.last_error = Some(error.clone());
                    let _ = queue.push(&q).and_then(|()| queue.set_aside(q.client_id));
                    out.failed.push(error);
                    continue;
                }
                Ok(accepted) => {
                    let _ = queue.remove(q.client_id);
                    out.sent.push((q, accepted));
                    continue;
                }
                Err(e) if e.is_rejected() => {
                    tracing::warn!(id = %q.client_id, error = %e, "queued draft refused; left for review");
                    let refused = RefusedDraft {
                        draft: draft.clone(),
                        error: e.to_string(),
                    };
                    if let Err(e) = queue.keep_refused(res.suggestion.id, &refused) {
                        // Without the draft saved, keep the queue file.
                        tracing::warn!(id = %q.client_id, error = %e, "cannot keep the refused draft");
                        q.last_error = Some(refused.error);
                        let _ = queue.push(&q).and_then(|()| queue.set_aside(q.client_id));
                        out.failed.push(e.to_string());
                        continue;
                    }
                    out.to_review.push(res.suggestion);
                }
                // Unreachable, or a server error: try again later.
                Err(e) => {
                    q.attempts += 1;
                    q.last_error = Some(e.to_string());
                    let _ = queue.push(&q);
                    out.remaining = total - i;
                    return out;
                }
            },
        }
        let _ = queue.remove(q.client_id);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lifehub_core::capture::CaptureMethod;
    use lifehub_core::suggestion::{Action, Origin, SuggestionStatus};
    use serde_json::json;
    use std::time::Duration;
    use wiremock::matchers::{method, path, path_regex};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn capture(text: &str) -> CapturePayload {
        CapturePayload {
            selection: text.into(),
            context_before: None,
            context_after: None,
            app_name: None,
            bundle_id: None,
            window_title: None,
            url: None,
            method: CaptureMethod::Clipboard,
            captured_at: Utc::now(),
        }
    }

    fn suggestion() -> Suggestion {
        Suggestion {
            id: Uuid::new_v4(),
            action: Action::CreateTask(TaskDraft::default()),
            origin: Origin::Capture(capture("x")),
            guesses: vec![],
            status: SuggestionStatus::Pending,
            created_at: Utc::now(),
        }
    }

    #[test]
    fn queue_round_trips_in_order_and_skips_junk() {
        let dir = tempfile::tempdir().unwrap();
        let q = Queue::open(dir.path()).unwrap();
        let mut a = QueuedCapture::new(capture("a"), None);
        a.queued_at -= chrono::Duration::seconds(5);
        let b = QueuedCapture::new(capture("b"), None);
        q.push(&b).unwrap();
        q.push(&a).unwrap();
        std::fs::write(dir.path().join("junk.json"), "{").unwrap();
        let list = q.list();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].capture.selection, "a");
        q.remove(a.client_id).unwrap();
        q.remove(a.client_id).unwrap();
        assert_eq!(q.len(), 1);
    }

    #[tokio::test]
    async fn unreachable_hub_keeps_everything_queued() {
        let dir = tempfile::tempdir().unwrap();
        let q = Queue::open(dir.path()).unwrap();
        q.push(&QueuedCapture::new(capture("a"), None)).unwrap();
        // Nothing listens on port 9 (discard) on loopback.
        let client = HubClient::new("http://127.0.0.1:9", "t", Duration::from_secs(2));
        let out = flush(&client, &q).await;
        assert_eq!(out.remaining, 1);
        assert_eq!(q.list()[0].attempts, 1);
    }

    #[tokio::test]
    async fn flush_accepts_drafts_and_hands_back_reviews() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/captures"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "suggestion": suggestion(), "guess_error": null })),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path_regex("^/v1/suggestions/.*/accept$"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    json!({ "status": "sent", "url": "https://n/1", "error": null }),
                ),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let q = Queue::open(dir.path()).unwrap();
        let draft = TaskDraft {
            title: "t".into(),
            ..TaskDraft::default()
        };
        q.push(&QueuedCapture::new(capture("submitted"), Some(draft)))
            .unwrap();
        q.push(&QueuedCapture::new(capture("later"), None)).unwrap();
        let client = HubClient::new(&server.uri(), "t", Duration::from_secs(5));
        let out = flush(&client, &q).await;
        assert_eq!(out.sent.len(), 1);
        assert_eq!(out.to_review.len(), 1);
        assert_eq!(out.remaining, 0);
        assert!(q.is_empty());
    }

    #[tokio::test]
    async fn refused_captures_are_set_aside() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/captures"))
            .respond_with(ResponseTemplate::new(413).set_body_json(json!({ "error": "too big" })))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let q = Queue::open(dir.path()).unwrap();
        let item = QueuedCapture::new(capture("x"), None);
        q.push(&item).unwrap();
        let client = HubClient::new(&server.uri(), "t", Duration::from_secs(5));
        let out = flush(&client, &q).await;
        assert_eq!(out.failed.len(), 1);
        assert!(q.is_empty());
        assert!(
            dir.path()
                .join(format!("{}.failed.json", item.client_id))
                .exists()
        );
    }

    async fn hub_answering_accept(accept: ResponseTemplate) -> (MockServer, Suggestion) {
        let server = MockServer::start().await;
        let s = suggestion();
        Mock::given(method("POST"))
            .and(path("/v1/captures"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "suggestion": s, "guess_error": null })),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path_regex("^/v1/suggestions/.*/accept$"))
            .respond_with(accept)
            .mount(&server)
            .await;
        (server, s)
    }

    fn queued_draft(q: &Queue) -> QueuedCapture {
        let draft = TaskDraft {
            title: "my edited title".into(),
            ..TaskDraft::default()
        };
        let item = QueuedCapture::new(capture("x"), Some(draft));
        q.push(&item).unwrap();
        item
    }

    #[tokio::test]
    async fn a_refused_draft_is_kept_for_review() {
        let (server, s) = hub_answering_accept(
            ResponseTemplate::new(409).set_body_json(json!({ "error": "read-only" })),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let q = Queue::open(dir.path()).unwrap();
        queued_draft(&q);
        let client = HubClient::new(&server.uri(), "t", Duration::from_secs(5));
        let out = flush(&client, &q).await;
        assert_eq!(out.to_review.len(), 1);
        assert!(q.is_empty());
        let kept = q.refused(s.id).unwrap();
        assert_eq!(kept.draft.title, "my edited title");
        assert!(kept.error.contains("read-only"), "{}", kept.error);
        q.forget_refused(s.id).unwrap();
        assert!(q.refused(s.id).is_none());
    }

    #[tokio::test]
    async fn a_server_error_on_accept_keeps_the_draft_queued() {
        let (server, _) = hub_answering_accept(
            ResponseTemplate::new(500).set_body_json(json!({ "error": "boom" })),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let q = Queue::open(dir.path()).unwrap();
        queued_draft(&q);
        let client = HubClient::new(&server.uri(), "t", Duration::from_secs(5));
        let out = flush(&client, &q).await;
        assert_eq!(out.remaining, 1);
        assert!(out.to_review.is_empty());
        assert_eq!(q.list()[0].attempts, 1);
    }

    #[tokio::test]
    async fn a_failed_write_is_reported_and_set_aside() {
        let (server, _) =
            hub_answering_accept(ResponseTemplate::new(200).set_body_json(
                json!({ "status": "failed", "url": null, "error": "notion said no" }),
            ))
            .await;
        let dir = tempfile::tempdir().unwrap();
        let q = Queue::open(dir.path()).unwrap();
        let item = queued_draft(&q);
        let client = HubClient::new(&server.uri(), "t", Duration::from_secs(5));
        let out = flush(&client, &q).await;
        assert!(out.sent.is_empty());
        assert_eq!(out.failed, vec!["notion said no".to_string()]);
        assert!(q.is_empty());
        assert!(
            dir.path()
                .join(format!("{}.failed.json", item.client_id))
                .exists()
        );
    }
}
