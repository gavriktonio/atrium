//! The dashboard's writes: what the user changed, how it is sent, and the
//! queue that keeps it while the hub is unreachable (one JSON file per
//! write in `queue/writes/`, sent in order). A write the hub refuses for
//! good is renamed to `<id>.failed.json` and left for inspection, as
//! [`crate::Queue`] does with captures.
//!
//! Every write is safe to retry: task and calendar writes carry an
//! idempotency key, captures their client id, and accepting an inbox item
//! is keyed by the item on the hub.

use std::io;
use std::path::{Path, PathBuf};

use atrium_core::api::{
    CreateMeetingRequest, CreateTaskRequest, DeleteTaskQuery, MeetingWriteResult,
    UpdateMeetingRequest, UpdateProjectRequest, UpdateTaskRequest, WriteStatus,
};
use atrium_core::capture::CapturePayload;
use atrium_core::inbox::{AcceptItemRequest, FeedbackRequest, SnoozeRequest};
use atrium_core::model::TaskDraft;
use atrium_core::suggestion::Action;
use chrono::{DateTime, FixedOffset, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{ClientError, HubClient};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Write {
    /// `tasks.update`; `change.idempotency_key` is always set.
    UpdateTask {
        task_ref: String,
        change: UpdateTaskRequest,
    },
    /// `tasks.create`; `request.idempotency_key` is always set.
    CreateTask { request: CreateTaskRequest },
    /// `tasks.delete`: the task goes to Notion's trash.
    DeleteTask {
        task_ref: String,
        idempotency_key: String,
    },
    /// `suggestions.accept`, from before inbox items (kept so a write
    /// queued then is still sent).
    Accept { suggestion: Uuid, draft: TaskDraft },
    /// `inbox.accept`: the item's action as the user edited it, or its own.
    AcceptItem { item: Uuid, action: Option<Action> },
    /// `inbox.dismiss` (any inbox item; named for the suggestions it began
    /// with).
    Dismiss { suggestion: Uuid },
    /// `inbox.feedback`: why the user turned an item down (ADR 0034).
    Feedback {
        item: Uuid,
        feedback: FeedbackRequest,
    },
    /// `inbox.snooze`: hidden until `until`; none brings it back.
    Snooze {
        item: Uuid,
        until: Option<DateTime<FixedOffset>>,
    },
    /// `captures.create` (quick add): the hub guesses the fields and the
    /// result shows up in the Inbox.
    Capture {
        client_id: Uuid,
        capture: CapturePayload,
    },
    /// `meetings.create`; `request.idempotency_key` is always set.
    CreateMeeting { request: CreateMeetingRequest },
    /// `meetings.update`; `change.idempotency_key` is always set.
    UpdateMeeting {
        meeting_ref: String,
        change: UpdateMeetingRequest,
    },
    /// `meetings.delete`
    DeleteMeeting {
        meeting_ref: String,
        idempotency_key: String,
    },
    /// `projects.update`: archive or restore a project on the hub, for
    /// every device. Setting the same value again changes nothing.
    UpdateProject {
        project: String,
        change: UpdateProjectRequest,
    },
}

/// The placeholder ref of an entry being created with `key`.
pub fn new_meeting_ref(key: &str) -> String {
    format!("new:{key}")
}

/// The placeholder ref of a task being created with `key`.
pub fn new_task_ref(key: &str) -> String {
    format!("new:{key}")
}

impl Write {
    /// A calendar write.
    pub fn is_meeting(&self) -> bool {
        matches!(
            self,
            Self::CreateMeeting { .. } | Self::UpdateMeeting { .. } | Self::DeleteMeeting { .. }
        )
    }

    /// The inbox item it decides, if any.
    pub fn inbox_item(&self) -> Option<Uuid> {
        match self {
            Self::Accept { suggestion, .. } | Self::Dismiss { suggestion } => Some(*suggestion),
            Self::AcceptItem { item, .. } | Self::Snooze { item, .. } => Some(*item),
            _ => None,
        }
    }

    /// What the write is about: a task or entry ref, an inbox item id or a
    /// project id.
    pub fn target(&self) -> String {
        match self {
            Self::UpdateTask { task_ref, .. } | Self::DeleteTask { task_ref, .. } => {
                task_ref.clone()
            }
            Self::CreateTask { request } => {
                new_task_ref(request.idempotency_key.as_deref().unwrap_or_default())
            }
            Self::Accept { suggestion, .. } | Self::Dismiss { suggestion } => {
                suggestion.to_string()
            }
            Self::AcceptItem { item, .. }
            | Self::Snooze { item, .. }
            | Self::Feedback { item, .. } => item.to_string(),
            Self::Capture { client_id, .. } => client_id.to_string(),
            Self::CreateMeeting { request } => {
                new_meeting_ref(request.idempotency_key.as_deref().unwrap_or_default())
            }
            Self::UpdateMeeting { meeting_ref, .. } | Self::DeleteMeeting { meeting_ref, .. } => {
                meeting_ref.clone()
            }
            Self::UpdateProject { project, .. } => project.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuedWrite {
    pub id: Uuid,
    pub write: Write,
    pub queued_at: DateTime<Utc>,
    #[serde(default)]
    pub attempts: u32,
    pub last_error: Option<String>,
}

impl QueuedWrite {
    pub fn new(id: Uuid, write: Write) -> Self {
        Self {
            id,
            write,
            queued_at: Utc::now(),
            attempts: 0,
            last_error: None,
        }
    }
}

/// How sending a write ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Written (to Notion, or the suggestion is updated on the hub).
    Done {
        /// The task as written, for a task update or create.
        task: Option<Box<atrium_core::api::TaskItem>>,
        /// What a create made: the new task's or entry's ref.
        created: Option<String>,
    },
    /// The hub took it and keeps retrying the external write; it says when
    /// it is done with `write.finished` for this outbox entry.
    HubQueued { outbox_id: Option<i64> },
    /// Refused for good, with the hub's reason.
    Failed(String),
    /// The hub is unreachable (or answered 5xx): send it again later.
    Retry(String),
}

impl Outcome {
    fn from_status(status: WriteStatus, error: Option<String>, outbox_id: Option<i64>) -> Self {
        match status {
            WriteStatus::Sent => Self::Done {
                task: None,
                created: None,
            },
            WriteStatus::Queued => Self::HubQueued { outbox_id },
            WriteStatus::Failed => Self::Failed(error.unwrap_or_else(|| "the write failed".into())),
        }
    }

    fn from_error(e: ClientError) -> Self {
        if e.is_rejected() {
            Self::Failed(e.to_string())
        } else {
            Self::Retry(e.to_string())
        }
    }
}

/// Sends one write.
pub async fn send(client: &HubClient, write: &Write) -> Outcome {
    match write {
        Write::UpdateTask { task_ref, change } => {
            match client.update_task(task_ref, change).await {
                Ok(res) => match Outcome::from_status(res.status, res.error, Some(res.outbox_id)) {
                    Outcome::Done { .. } => Outcome::Done {
                        task: res.task.map(Box::new),
                        created: None,
                    },
                    other => other,
                },
                Err(e) => Outcome::from_error(e),
            }
        }
        Write::CreateTask { request } => match client.create_task(request).await {
            Ok(res) => match Outcome::from_status(res.status, res.error, Some(res.outbox_id)) {
                Outcome::Done { .. } => Outcome::Done {
                    created: res.task.as_ref().map(|t| t.task_ref.clone()),
                    task: res.task.map(Box::new),
                },
                other => other,
            },
            Err(e) => Outcome::from_error(e),
        },
        Write::DeleteTask {
            task_ref,
            idempotency_key,
        } => {
            let q = DeleteTaskQuery {
                idempotency_key: Some(idempotency_key.clone()),
                expect_title: None,
            };
            match client.delete_task(task_ref, &q).await {
                Ok(res) => Outcome::from_status(res.status, res.error, Some(res.outbox_id)),
                Err(e) => Outcome::from_error(e),
            }
        }
        Write::Accept { suggestion, draft } => match client.accept(*suggestion, draft).await {
            Ok(res) => Outcome::from_status(res.status, res.error, None),
            Err(e) => Outcome::from_error(e),
        },
        Write::AcceptItem { item, action } => {
            let req = AcceptItemRequest {
                action: action.clone(),
            };
            match client.accept_item(*item, &req).await {
                Ok(d) => Outcome::from_status(d.write.status, d.write.error, d.outbox_id),
                Err(e) => Outcome::from_error(e),
            }
        }
        Write::Dismiss { suggestion } => match client.dismiss_item(*suggestion).await {
            Ok(_) => Outcome::Done {
                task: None,
                created: None,
            },
            Err(e) => Outcome::from_error(e),
        },
        Write::Feedback { item, feedback } => match client.feedback_item(*item, feedback).await {
            Ok(_) => Outcome::Done {
                task: None,
                created: None,
            },
            Err(e) => Outcome::from_error(e),
        },
        Write::Snooze { item, until } => {
            match client
                .snooze_item(*item, &SnoozeRequest { until: *until })
                .await
            {
                Ok(_) => Outcome::Done {
                    task: None,
                    created: None,
                },
                Err(e) => Outcome::from_error(e),
            }
        }
        Write::Capture { client_id, capture } => match client.capture(*client_id, capture).await {
            Ok(_) => Outcome::Done {
                task: None,
                created: None,
            },
            Err(e) => Outcome::from_error(e),
        },
        Write::CreateMeeting { request } => meeting(client.create_meeting(request).await),
        Write::UpdateMeeting {
            meeting_ref,
            change,
        } => meeting(client.update_meeting(meeting_ref, change).await),
        Write::DeleteMeeting {
            meeting_ref,
            idempotency_key,
        } => meeting(
            client
                .delete_meeting(meeting_ref, Some(idempotency_key))
                .await,
        ),
        Write::UpdateProject { project, change } => {
            match client.update_project(project, change).await {
                Ok(_) => Outcome::Done {
                    task: None,
                    created: None,
                },
                Err(e) => Outcome::from_error(e),
            }
        }
    }
}

fn meeting(res: Result<MeetingWriteResult, ClientError>) -> Outcome {
    match res {
        Ok(r) => match Outcome::from_status(r.status, r.error, Some(r.outbox_id)) {
            Outcome::Done { .. } => Outcome::Done {
                task: None,
                created: r.meeting.map(|m| m.meeting_ref),
            },
            other => other,
        },
        Err(e) => Outcome::from_error(e),
    }
}

pub struct WriteQueue {
    dir: PathBuf,
}

impl WriteQueue {
    pub fn open(dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        Ok(Self {
            dir: dir.to_owned(),
        })
    }

    fn path(&self, id: Uuid) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// Writes atomically (temporary file + rename).
    pub fn push(&self, w: &QueuedWrite) -> io::Result<()> {
        let tmp = self.dir.join(format!(".{}.tmp", w.id));
        std::fs::write(&tmp, serde_json::to_vec_pretty(w)?)?;
        std::fs::rename(&tmp, self.path(w.id))
    }

    pub fn remove(&self, id: Uuid) -> io::Result<()> {
        match std::fs::remove_file(self.path(id)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Keeps a refused write as `<id>.failed.json`.
    pub fn set_aside(&self, w: &QueuedWrite) -> io::Result<()> {
        self.push(w)?;
        std::fs::rename(
            self.path(w.id),
            self.dir.join(format!("{}.failed.json", w.id)),
        )
    }

    /// Queued writes, oldest first. Unreadable files are skipped.
    pub fn list(&self) -> Vec<QueuedWrite> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut out: Vec<QueuedWrite> = entries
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
                    Ok(w) => Some(w),
                    Err(e) => {
                        tracing::warn!(path = %p.display(), error = %e, "unreadable queued write");
                        None
                    }
                }
            })
            .collect();
        out.sort_by_key(|w| w.queued_at);
        out
    }

    pub fn len(&self) -> usize {
        self.list().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn update(key: &str) -> Write {
        Write::UpdateTask {
            task_ref: "notion:personal:d1:p1".into(),
            change: UpdateTaskRequest {
                status: Some(atrium_core::model::TaskStatus::Done),
                idempotency_key: Some(key.into()),
                ..UpdateTaskRequest::default()
            },
        }
    }

    #[test]
    fn queue_keeps_order_and_sets_aside() {
        let dir = tempfile::tempdir().unwrap();
        let q = WriteQueue::open(dir.path()).unwrap();
        let mut first = QueuedWrite::new(Uuid::new_v4(), update("a"));
        first.queued_at -= chrono::Duration::seconds(5);
        let second = QueuedWrite::new(Uuid::new_v4(), update("b"));
        q.push(&second).unwrap();
        q.push(&first).unwrap();
        assert_eq!(q.list()[0].id, first.id);
        q.set_aside(&first).unwrap();
        assert_eq!(q.len(), 1);
        assert!(
            dir.path()
                .join(format!("{}.failed.json", first.id))
                .exists()
        );
        q.remove(second.id).unwrap();
        q.remove(second.id).unwrap();
        assert!(q.is_empty());
    }

    #[tokio::test]
    async fn outcomes_follow_the_hubs_answer() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/v1/tasks/notion:personal:d1:p1"))
            .and(body_partial_json(json!({ "idempotency_key": "sent" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({ "status": "sent", "outbox_id": 1, "task": crate::views::tests::task("notion:personal:d1:p1", None, None) }),
            ))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(body_partial_json(json!({ "idempotency_key": "queued" })))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ "status": "queued", "outbox_id": 7 })),
            )
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(body_partial_json(json!({ "idempotency_key": "refused" })))
            .respond_with(ResponseTemplate::new(409).set_body_json(json!({ "error": "read-only" })))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(body_partial_json(json!({ "idempotency_key": "down" })))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let client = HubClient::new(&server.uri(), "t", Duration::from_secs(5));
        assert!(matches!(
            send(&client, &update("sent")).await,
            Outcome::Done { task: Some(_), .. }
        ));
        assert_eq!(
            send(&client, &update("queued")).await,
            Outcome::HubQueued { outbox_id: Some(7) }
        );
        assert!(
            matches!(send(&client, &update("refused")).await, Outcome::Failed(m) if m.contains("read-only"))
        );
        assert!(matches!(
            send(&client, &update("down")).await,
            Outcome::Retry(_)
        ));
    }

    #[tokio::test]
    async fn a_create_answers_with_the_new_tasks_ref() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/tasks"))
            .and(body_partial_json(json!({ "title": "Buy chalk", "idempotency_key": "k" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({ "status": "sent", "outbox_id": 2, "task": crate::views::tests::task("notion:personal:d1:new", None, None) }),
            ))
            .mount(&server)
            .await;
        let client = HubClient::new(&server.uri(), "t", Duration::from_secs(5));
        let write = Write::CreateTask {
            request: CreateTaskRequest {
                title: "Buy chalk".into(),
                project: Some("home".into()),
                idempotency_key: Some("k".into()),
                ..CreateTaskRequest::default()
            },
        };
        assert_eq!(write.target(), "new:k");
        match send(&client, &write).await {
            Outcome::Done { created, task } => {
                assert_eq!(created.as_deref(), Some("notion:personal:d1:new"));
                assert!(task.is_some());
            }
            other => panic!("{other:?}"),
        }
    }
}
