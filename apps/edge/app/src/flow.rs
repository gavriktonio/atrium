//! The capture flow: capture → form (shown at once) → suggestion from the
//! hub → Submit, Dismiss or Save for later. When the hub is unreachable the
//! form still works from the cached options, and Submit queues the task.
//!
//! The form window renders [`Form`]: it calls `get_form` when it loads and
//! listens for the `form` event after that.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use atrium_capture::{Limits, Platform};
use atrium_core::api::{FormOptions, WriteStatus};
use atrium_core::capture::CapturePayload;
use atrium_core::model::{TaskDraft, TaskStatus};
use atrium_core::suggestion::{Action, Origin, Suggestion};
use atrium_edge_client::{HubClient, Queue, QueuedCapture, Settings, SharedClient};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_notification::NotificationExt;
use uuid::Uuid;

pub const FORM_WINDOW: &str = "capture";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Waiting for the hub's guesses.
    Guessing,
    /// The suggestion is in (or guessing failed): ready to submit.
    Ready,
    /// The hub is unreachable: Submit queues the task.
    Offline,
}

#[derive(Debug, Clone, Serialize)]
pub struct Form {
    /// The capture's client id (also the queue file name).
    pub id: Uuid,
    pub capture: CapturePayload,
    pub options: Option<FormOptions>,
    pub suggestion: Option<Suggestion>,
    pub phase: Phase,
    /// Why there are no guesses, or why the hub is unreachable.
    pub note: Option<String>,
    pub hotkey: String,
    /// Opened from "Review pending", not from a new capture.
    pub review: bool,
    /// Why the hub refused this draft, which the user submitted offline;
    /// the suggestion then carries the user's draft, not the guesses.
    pub refused: Option<String>,
}

/// How a submit ended, for the form's last message.
#[derive(Debug, Clone, Serialize)]
pub struct Submitted {
    pub status: SubmitStatus,
    pub url: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubmitStatus {
    /// Created in Notion.
    Sent,
    /// Accepted by the hub, which keeps retrying the write.
    Queued,
    /// Kept on this machine until the hub is reachable.
    SavedOffline,
}

pub struct Paths {
    pub queue: PathBuf,
    pub options: PathBuf,
}

pub struct Edge {
    /// `edge.yaml` as read at start, or as last saved in Settings.
    settings: RwLock<Settings>,
    pub paths: Paths,
    /// Shared with the dashboard; pairing replaces the client.
    pub hub: Arc<SharedClient>,
    pub queue: Queue,
    pub platform: Arc<dyn Platform>,
    form: Mutex<Option<Form>>,
}

impl Edge {
    pub fn new(
        settings: Settings,
        paths: Paths,
        hub: Arc<SharedClient>,
        platform: Arc<dyn Platform>,
    ) -> std::io::Result<Self> {
        let queue = Queue::open(&paths.queue)?;
        Ok(Self {
            settings: RwLock::new(settings),
            paths,
            hub,
            queue,
            platform,
            form: Mutex::new(None),
        })
    }

    pub fn settings(&self) -> Settings {
        self.settings.read().expect("settings lock").clone()
    }

    /// Takes settings saved in Settings; the next capture uses them.
    pub fn set_settings(&self, settings: Settings) {
        *self.settings.write().expect("settings lock") = settings;
    }

    /// How much text a capture reads.
    pub fn limits(&self) -> Limits {
        let s = self.settings.read().expect("settings lock");
        Limits {
            selection: s.selection_chars,
            before: s.context_chars,
            after: s.context_chars,
        }
    }

    pub fn client(&self) -> Option<HubClient> {
        self.hub.get()
    }

    fn cached_options(&self) -> Option<FormOptions> {
        atrium_edge_client::load_options(&self.paths.options)
    }

    pub fn form(&self) -> Option<Form> {
        self.form.lock().expect("form lock").clone()
    }

    fn set_form(&self, app: &AppHandle, form: Option<Form>) {
        *self.form.lock().expect("form lock") = form.clone();
        let _ = app.emit_to(FORM_WINDOW, "form", form);
    }

    /// Changes the form, unless the user has moved on to another capture.
    fn update(&self, app: &AppHandle, id: Uuid, change: impl FnOnce(&mut Form)) {
        let form = {
            let mut guard = self.form.lock().expect("form lock");
            match guard.as_mut() {
                Some(f) if f.id == id => {
                    change(f);
                    Some(f.clone())
                }
                _ => None,
            }
        };
        if let Some(f) = form {
            let _ = app.emit_to(FORM_WINDOW, "form", Some(f));
        }
    }
}

pub fn notify(app: &AppHandle, body: &str) {
    if let Err(e) = app
        .notification()
        .builder()
        .title("atrium")
        .body(body)
        .show()
    {
        tracing::warn!(error = %e, "cannot show a notification");
    }
}

pub fn show_form(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(FORM_WINDOW) {
        let _ = w.center();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let built = WebviewWindowBuilder::new(app, FORM_WINDOW, WebviewUrl::App("index.html".into()))
        .title("New task · Atrium")
        .inner_size(560.0, 700.0)
        .min_inner_size(420.0, 480.0)
        .always_on_top(true)
        .skip_taskbar(true)
        .center()
        .focused(true)
        .build();
    match built {
        Ok(w) => {
            let handle = w.clone();
            // Closing hides the window, so the next capture opens instantly.
            w.on_window_event(move |e| {
                if let tauri::WindowEvent::CloseRequested { api, .. } = e {
                    api.prevent_close();
                    let _ = handle.hide();
                }
            });
        }
        Err(e) => tracing::error!(error = %e, "cannot open the form window"),
    }
}

fn hide_form(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(FORM_WINDOW) {
        let _ = w.hide();
    }
}

/// Reads the selection from the frontmost app, off the main thread.
pub async fn read_capture(edge: &Edge) -> Option<CapturePayload> {
    let platform = edge.platform.clone();
    let limits = edge.limits();
    tauri::async_runtime::spawn_blocking(move || {
        atrium_capture::capture(platform.as_ref(), &limits)
    })
    .await
    .inspect_err(|e| tracing::error!(error = %e, "capture task failed"))
    .ok()
}

/// Reads the selection from the frontmost app, then opens the form.
pub async fn capture_selection(app: AppHandle, edge: Arc<Edge>) {
    if let Some(payload) = read_capture(&edge).await {
        open_capture(app, edge, payload).await;
    }
}

/// Shows the form for a capture at once, then asks the hub for guesses.
pub async fn open_capture(app: AppHandle, edge: Arc<Edge>, capture: CapturePayload) {
    let id = Uuid::new_v4();
    let offline = edge.client().is_none();
    edge.set_form(
        &app,
        Some(Form {
            id,
            capture: capture.clone(),
            options: edge.cached_options(),
            suggestion: None,
            phase: if offline {
                Phase::Offline
            } else {
                Phase::Guessing
            },
            note: offline.then(|| "Not paired with a hub (Settings → Connection)".to_owned()),
            hotkey: edge.settings().hotkey,
            review: false,
            refused: None,
        }),
    );
    show_form(&app);
    let Some(client) = edge.client() else {
        return;
    };

    // The options come back fast; the guesses can take many seconds. Show
    // each as soon as it arrives.
    let options = async {
        let Ok(o) = client.form_options().await else {
            return;
        };
        if let Err(e) = atrium_edge_client::save_options(&edge.paths.options, &o) {
            tracing::warn!(error = %e, "cannot cache the form options");
        }
        edge.update(&app, id, |f| f.options = Some(o));
    };
    let created = async {
        let created = client.capture(id, &capture).await;
        edge.update(&app, id, |f| match created {
            Ok(res) => {
                f.suggestion = Some(res.suggestion);
                f.note = res.guess_error;
                f.phase = Phase::Ready;
            }
            Err(e) => {
                tracing::warn!(error = %e, "capture not sent");
                f.note = Some(e.to_string());
                f.phase = Phase::Offline;
            }
        });
    };
    tokio::join!(options, created);
}

/// Opens the newest pending suggestion from the hub.
pub async fn review_pending(app: AppHandle, edge: Arc<Edge>) {
    let Some(client) = edge.client() else {
        notify(&app, "Set hub_url and the hub token to review suggestions.");
        return;
    };
    let pending = match client.pending().await {
        Ok(p) => p,
        Err(e) => {
            notify(&app, &format!("Cannot reach the hub: {e}"));
            return;
        }
    };
    let Some(mut suggestion) = pending.into_iter().next() else {
        notify(&app, "Nothing to review.");
        return;
    };
    let Origin::Capture(capture) = suggestion.origin.clone() else {
        notify(
            &app,
            "The next suggestion did not come from a capture; review it in the dashboard.",
        );
        return;
    };
    // A draft submitted offline that the hub refused: start from it.
    let refused = edge.queue.refused(suggestion.id).map(|r| {
        suggestion.action = Action::CreateTask(r.draft);
        r.error
    });
    let options = client
        .form_options()
        .await
        .ok()
        .or_else(|| edge.cached_options());
    edge.set_form(
        &app,
        Some(Form {
            id: Uuid::new_v4(),
            capture,
            options,
            suggestion: Some(suggestion),
            phase: Phase::Ready,
            note: None,
            hotkey: edge.settings().hotkey,
            review: true,
            refused,
        }),
    );
    show_form(&app);
}

/// Sends queued captures; tells the user what happened.
pub async fn flush_queue(app: &AppHandle, edge: &Edge, quiet: bool) {
    let Some(client) = edge.client() else {
        return;
    };
    if edge.queue.is_empty() {
        if !quiet {
            notify(app, "Nothing is queued.");
        }
        return;
    }
    let out = atrium_edge_client::flush(&client, &edge.queue).await;
    let mut parts = Vec::new();
    if !out.sent.is_empty() {
        parts.push(format!("{} queued task(s) sent", out.sent.len()));
    }
    if !out.to_review.is_empty() {
        parts.push(format!(
            "{} capture(s) ready to review (menu bar → Review pending)",
            out.to_review.len()
        ));
    }
    if let Some(first) = out.failed.first() {
        parts.push(format!(
            "{} not sent ({first}); kept in the queue folder as .failed.json",
            out.failed.len()
        ));
    }
    if out.remaining > 0 && !quiet {
        parts.push(format!(
            "{} still waiting: the hub is unreachable",
            out.remaining
        ));
    }
    if !parts.is_empty() {
        notify(app, &parts.join(". "));
    }
}

pub fn spawn_flush_loop(app: AppHandle, edge: Arc<Edge>) {
    tauri::async_runtime::spawn(async move {
        loop {
            flush_queue(&app, &edge, true).await;
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
}

fn edge(app: &AppHandle) -> Arc<Edge> {
    app.state::<Arc<Edge>>().inner().clone()
}

#[tauri::command]
pub fn get_form(app: AppHandle) -> Option<Form> {
    edge(&app).form()
}

/// Submits the form. Errors are the hub's refusals (e.g. a missing
/// database), shown in the form so the user can fix them.
#[tauri::command]
pub async fn submit(app: AppHandle, mut draft: TaskDraft) -> Result<Submitted, String> {
    // The form has no status field: a captured task is a new to-do.
    if draft.status.is_none() && draft.status_option.is_none() {
        draft.status = Some(TaskStatus::Todo);
    }
    let edge = edge(&app);
    let form = edge.form().ok_or("there is no capture to submit")?;
    let save_offline = |why: String| -> Result<Submitted, String> {
        let mut queued = QueuedCapture::new(form.capture.clone(), Some(draft.clone()));
        queued.client_id = form.id;
        edge.queue.push(&queued).map_err(|e| e.to_string())?;
        Ok(Submitted {
            status: SubmitStatus::SavedOffline,
            url: None,
            error: Some(why),
        })
    };
    let out = match (&edge.client(), &form.suggestion) {
        (Some(client), Some(s)) => match accept_on_hub(client, s, &draft, form.review).await? {
            Some(out) => out,
            None => save_offline("the hub is unreachable".into())?,
        },
        _ => save_offline("the hub is unreachable".into())?,
    };
    if form.review
        && let Some(s) = &form.suggestion
        && let Err(e) = edge.queue.forget_refused(s.id)
    {
        tracing::warn!(error = %e, "cannot remove a refused draft");
    }
    edge.set_form(&app, None);
    hide_form(&app);
    let message = match out.status {
        SubmitStatus::Sent => format!("Task created: {}", draft.title),
        SubmitStatus::Queued => format!("Task queued on the hub: {}", draft.title),
        SubmitStatus::SavedOffline => {
            // The hub may be back already; don't wait for the next round.
            let (app, edge) = (app.clone(), edge.clone());
            tauri::async_runtime::spawn(async move { flush_queue(&app, &edge, true).await });
            format!("Saved offline, will send later: {}", draft.title)
        }
    };
    notify(&app, &message);
    Ok(out)
}

/// Accepts a suggestion on the hub. `Ok(None)` means the hub is unreachable
/// and the caller should save the task offline.
async fn accept_on_hub(
    client: &HubClient,
    suggestion: &Suggestion,
    draft: &TaskDraft,
    review: bool,
) -> Result<Option<Submitted>, String> {
    let out = match client.accept(suggestion.id, draft).await {
        Ok(res) => match res.status {
            WriteStatus::Sent => Submitted {
                status: SubmitStatus::Sent,
                url: res.url,
                error: None,
            },
            WriteStatus::Queued => Submitted {
                status: SubmitStatus::Queued,
                url: None,
                error: res.error,
            },
            WriteStatus::Failed => {
                return Err(res.error.unwrap_or_else(|| "the write failed".into()));
            }
        },
        // A reviewed suggestion already lives on the hub: queueing it here
        // would make a second one.
        Err(e) if e.is_unreachable() && review => {
            return Err(format!(
                "{e}. The suggestion stays pending; try again later."
            ));
        }
        Err(e) if e.is_unreachable() => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    Ok(Some(out))
}

/// Keeps the capture for later: on the hub as a pending suggestion, or in
/// the local queue when offline.
#[tauri::command]
pub async fn save_for_later(app: AppHandle) -> Result<(), String> {
    let edge = edge(&app);
    if let Some(form) = edge.form()
        && form.suggestion.is_none()
    {
        let mut queued = QueuedCapture::new(form.capture, None);
        queued.client_id = form.id;
        edge.queue.push(&queued).map_err(|e| e.to_string())?;
    }
    edge.set_form(&app, None);
    hide_form(&app);
    Ok(())
}

#[tauri::command]
pub async fn dismiss(app: AppHandle) -> Result<(), String> {
    let edge = edge(&app);
    if let (Some(client), Some(form)) = (edge.client(), edge.form())
        && let Some(s) = &form.suggestion
    {
        match client.dismiss(s.id).await {
            Ok(_) => {
                let _ = edge.queue.forget_refused(s.id);
            }
            Err(e) => tracing::warn!(error = %e, "dismiss not sent; the suggestion stays pending"),
        }
    }
    edge.set_form(&app, None);
    hide_form(&app);
    Ok(())
}

/// Hides the form and keeps the suggestion pending (Esc).
#[tauri::command]
pub fn close_form(app: AppHandle) {
    hide_form(&app);
}
