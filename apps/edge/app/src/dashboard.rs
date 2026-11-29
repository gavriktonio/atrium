//! The dashboard window and its commands (ADR 0013). The logic is in
//! [`atrium_edge_client::Dashboard`]; this module turns it into Tauri
//! commands for the UI (`ui/app.html`) and forwards its changes as events:
//!
//! - `views:changed`: names of views with new data (`["today"]`).
//! - `write:settled`: a write is done, or failed for good.
//! - `connection:changed`: reachability, last sync, queued writes.
//! - `prefs:changed`: project and display settings were saved.
//!
//! `dash_view` answers from the cache at once and fetches in the background;
//! a changed view arrives as `views:changed`, and `dash_peek` reads it.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use atrium_core::api::{
    CreateMeetingRequest, CreateTaskRequest, FormOptions, HandoffJobState, MeetingBody,
    UpdateMeetingRequest, UpdateTaskRequest,
};
use atrium_core::inbox::{FeedbackRequest, InboxItem, PushNoteRequest, SkippedEmail, SkippedQuery};
use atrium_core::suggestion::Action;
use atrium_edge_client::views::EmailView;
use atrium_edge_client::{
    Connection, Dashboard, HubClient, Prefs, PrefsStore, Settings, Settled, SharedClient, Sink,
    TaskDetails, View, ViewKey,
};
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_opener::OpenerExt;
use uuid::Uuid;

pub const WINDOW: &str = "dashboard";

/// How long pairing waits for the hub.
const PAIR_TIMEOUT: Duration = Duration::from_secs(15);

/// The last screen a link asked an open window for, and when. A link that
/// starts the app (a tap on the Android widget) arrives while the page is
/// still loading and misses the `route` event; the page takes it with
/// `dash_take_route` when it starts.
static ASKED: Mutex<Option<(String, Instant)>> = Mutex::new(None);
/// How long a route stays for a page that starts.
const ASKED_FOR: Duration = Duration::from_secs(20);

/// What the dashboard commands share.
pub struct State {
    pub dash: Arc<Dashboard>,
    pub hub: Arc<SharedClient>,
    pub settings: PathBuf,
    pub data_dir: PathBuf,
    pub options: PathBuf,
    pub prefs: Arc<dyn PrefsStore>,
}

fn state(app: &AppHandle) -> tauri::State<'_, State> {
    app.state::<State>()
}

/// Forwards the dashboard's changes to the UI.
pub struct EventSink(pub AppHandle);

impl Sink for EventSink {
    fn views_changed(&self, keys: &[ViewKey]) {
        let names: Vec<String> = keys.iter().map(ViewKey::name).collect();
        let _ = self.0.emit("views:changed", names);
        #[cfg(any(target_os = "macos", target_os = "android"))]
        crate::widget::changed(&self.0);
    }

    fn write_settled(&self, settled: &Settled) {
        let _ = self.0.emit("write:settled", settled);
        #[cfg(any(target_os = "macos", target_os = "android"))]
        if !settled.ok {
            crate::widget::refused(&self.0, &settled.target);
        }
    }

    fn connection_changed(&self, connection: &Connection) {
        let _ = self.0.emit("connection:changed", connection);
        #[cfg(any(target_os = "macos", target_os = "android"))]
        crate::widget::changed(&self.0);
    }

    fn handoff_changed(&self, job: i64, machine: &str, state: HandoffJobState, task: &str) {
        #[cfg(desktop)]
        if state == HandoffJobState::Pending
            && let Some(r) = self.0.try_state::<Arc<crate::machine::Runner>>()
            && r.id == machine
        {
            r.wake();
        }
        let _ = self.0.emit(
            "handoff:changed",
            serde_json::json!({ "job": job, "machine": machine, "state": state, "task": task }),
        );
    }
}

/// Where the menu bar's Settings… opens the dashboard: Settings → Capture.
pub const SETTINGS_ROUTE: &str = "settings/capture";

/// Opens the dashboard window, or brings it to the front.
pub fn show(app: &AppHandle) {
    show_at(app, None);
}

/// Opens the dashboard on a screen (`route`, as `screen/tab`): an open
/// window gets a `route` event, a new one starts there (the URL's hash).
pub fn show_at(app: &AppHandle, route: Option<&str>) {
    if let Some(w) = app.get_webview_window(WINDOW) {
        let _ = w.show();
        let _ = w.set_focus();
        if let Some(r) = route {
            let _ = w.emit("route", r);
            *ASKED.lock().expect("route lock") = Some((r.to_owned(), Instant::now()));
        }
        #[cfg(desktop)]
        crate::desktop::dock(app, true);
        return;
    }
    let page = match route {
        Some(r) => format!("app.html#{r}"),
        None => "app.html".into(),
    };
    let builder = WebviewWindowBuilder::new(app, WINDOW, WebviewUrl::App(page.into()));
    #[cfg(desktop)]
    let builder = builder
        .title("Atrium")
        .inner_size(1120.0, 740.0)
        .min_inner_size(380.0, 520.0)
        .center()
        .focused(true);
    match builder.build() {
        #[cfg(desktop)]
        Ok(w) => {
            crate::desktop::dock(app, true);
            let handle = w.clone();
            // Closing hides the window: the app stays in the menu bar and
            // reopens the dashboard instantly.
            w.on_window_event(move |e| {
                if let tauri::WindowEvent::CloseRequested { api, .. } = e {
                    api.prevent_close();
                    let _ = handle.hide();
                    crate::desktop::dock(handle.app_handle(), false);
                }
            });
        }
        #[cfg(mobile)]
        Ok(_) => {}
        Err(e) => tracing::error!(error = %e, "cannot open the dashboard window"),
    }
}

fn key(name: &str) -> Result<ViewKey, String> {
    ViewKey::parse(name).ok_or_else(|| format!("unknown view {name:?}"))
}

/// A view from the cache; a fresh copy follows as `views:changed`.
#[tauri::command(rename_all = "snake_case")]
pub fn dash_view(app: AppHandle, view: String) -> Result<View, String> {
    let key = key(&view)?;
    let dash = state(&app).dash.clone();
    let cached = dash.view(&key);
    tauri::async_runtime::spawn(async move {
        let _ = dash.refresh(&key).await;
    });
    Ok(cached)
}

/// A view from the cache only, after `views:changed`.
#[tauri::command(rename_all = "snake_case")]
pub fn dash_peek(app: AppHandle, view: String) -> Result<View, String> {
    Ok(state(&app).dash.view(&key(&view)?))
}

/// Fetches a view now (pull to refresh) and answers with it.
#[tauri::command(rename_all = "snake_case")]
pub async fn dash_refresh(app: AppHandle, view: String) -> Result<View, String> {
    let key = key(&view)?;
    let dash = state(&app).dash.clone();
    dash.refresh(&key).await?;
    Ok(dash.view(&key))
}

fn send(app: &AppHandle, id: Uuid) -> Uuid {
    let dash = state(app).dash.clone();
    tauri::async_runtime::spawn(async move { dash.send(id).await });
    id
}

/// Shows a write at once and sends it after `hold_ms`, unless
/// `dash_cancel` takes it back first (an Undo the hub has no inverse for).
fn send_later(app: &AppHandle, id: Uuid, hold_ms: Option<u64>) -> Uuid {
    let Some(ms) = hold_ms else {
        return send(app, id);
    };
    let dash = state(app).dash.clone();
    dash.hold(id);
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(ms.min(60_000))).await;
        if dash.release(id) {
            dash.send(id).await;
        }
    });
    id
}

/// Takes back a held write before it is sent; false when it went already.
#[tauri::command(rename_all = "snake_case")]
pub fn dash_cancel(app: AppHandle, id: Uuid) -> bool {
    state(&app).dash.cancel(id)
}

#[tauri::command(rename_all = "snake_case")]
pub fn dash_create_task(app: AppHandle, request: CreateTaskRequest) -> Result<Uuid, String> {
    if request.title.trim().is_empty() {
        return Err("give the task a title".into());
    }
    // A subtask goes in its parent's database, with its parent's project.
    if request.database.is_none() && request.project.is_none() && request.parent.is_none() {
        return Err("choose a project for the task".into());
    }
    let id = state(&app).dash.create_task(request);
    Ok(send(&app, id))
}

#[tauri::command(rename_all = "snake_case")]
pub fn dash_update_task(app: AppHandle, task_ref: String, change: UpdateTaskRequest) -> Uuid {
    let id = state(&app).dash.update_task(task_ref, change);
    send(&app, id)
}

/// Deletes a task, held for `hold_ms` so that Undo can take it back.
#[tauri::command(rename_all = "snake_case")]
pub fn dash_delete_task(app: AppHandle, task_ref: String, hold_ms: Option<u64>) -> Uuid {
    let id = state(&app).dash.delete_task(task_ref);
    send_later(&app, id, hold_ms)
}

#[tauri::command(rename_all = "snake_case")]
pub fn dash_create_meeting(app: AppHandle, request: CreateMeetingRequest) -> Result<Uuid, String> {
    if request.title.trim().is_empty() {
        return Err("give the entry a title".into());
    }
    let id = state(&app).dash.create_meeting(request);
    Ok(send(&app, id))
}

#[tauri::command(rename_all = "snake_case")]
pub fn dash_update_meeting(
    app: AppHandle,
    meeting_ref: String,
    change: UpdateMeetingRequest,
) -> Uuid {
    let id = state(&app).dash.update_meeting(meeting_ref, change);
    send(&app, id)
}

#[tauri::command(rename_all = "snake_case")]
pub fn dash_delete_meeting(app: AppHandle, meeting_ref: String) -> Uuid {
    let id = state(&app).dash.delete_meeting(meeting_ref);
    send(&app, id)
}

/// Accepts an inbox item (ADR 0030), with the user's edits to its action.
#[tauri::command(rename_all = "snake_case")]
pub fn dash_accept(
    app: AppHandle,
    item: Uuid,
    action: Option<Action>,
    hold_ms: Option<u64>,
) -> Uuid {
    let id = state(&app).dash.accept(item, action);
    send_later(&app, id, hold_ms)
}

#[tauri::command(rename_all = "snake_case")]
pub fn dash_dismiss(app: AppHandle, item: Uuid, hold_ms: Option<u64>) -> Uuid {
    let id = state(&app).dash.dismiss(item);
    send_later(&app, id, hold_ms)
}

/// Says why the user turned an item down (ADR 0034); sent at once.
#[tauri::command(rename_all = "snake_case")]
pub fn dash_feedback(app: AppHandle, item: Uuid, feedback: FeedbackRequest) -> Uuid {
    let id = state(&app).dash.feedback(item, feedback);
    send_later(&app, id, None)
}

/// Snoozes an inbox item until `until`, or brings it back (none).
#[tauri::command(rename_all = "snake_case")]
pub fn dash_snooze(
    app: AppHandle,
    item: Uuid,
    until: Option<DateTime<FixedOffset>>,
    hold_ms: Option<u64>,
) -> Uuid {
    let id = state(&app).dash.snooze(item, until);
    send_later(&app, id, hold_ms)
}

/// The Skipped log for the last `days` days, read from the hub now.
#[tauri::command(rename_all = "snake_case")]
pub async fn dash_skipped(app: AppHandle, days: i64) -> Result<Vec<SkippedEmail>, String> {
    let client = state(&app).hub.get().ok_or("Not paired with a hub.")?;
    let q = SkippedQuery {
        days: Some(days),
        limit: None,
    };
    client.skipped(&q).await.map_err(|e| e.to_string())
}

/// Makes an inbox item from a skipped email, and shows it in the Inbox.
#[tauri::command(rename_all = "snake_case")]
pub async fn dash_promote(app: AppHandle, id: i64) -> Result<InboxItem, String> {
    let s = state(&app);
    let client = s.hub.get().ok_or("Not paired with a hub.")?;
    let item = client
        .promote_skipped(id)
        .await
        .map_err(|e| e.to_string())?;
    s.dash.refresh_inbox().await;
    Ok(item)
}

/// Pushes a meeting note's summary to Notion: to the entry it matched,
/// another one, or a new entry (`request.create`).
#[tauri::command(rename_all = "snake_case")]
pub async fn dash_push_note(
    app: AppHandle,
    item: Uuid,
    request: PushNoteRequest,
) -> Result<InboxItem, String> {
    let s = state(&app);
    let client = s.hub.get().ok_or("Not paired with a hub.")?;
    let done = client
        .push_note(item, &request)
        .await
        .map_err(|e| e.to_string())?;
    s.dash.refresh_inbox().await;
    Ok(done)
}

#[tauri::command(rename_all = "snake_case")]
pub fn dash_quick_add(app: AppHandle, text: String) -> Result<Uuid, String> {
    if text.trim().is_empty() {
        return Err("type what the task is about".into());
    }
    let id = state(&app).dash.quick_add(&text, "Atrium");
    Ok(send(&app, id))
}

#[tauri::command(rename_all = "snake_case")]
pub fn dash_connection(app: AppHandle) -> Connection {
    state(&app).dash.connection()
}

/// What the task pane shows beyond the cached task, read from the hub now.
#[tauri::command(rename_all = "snake_case")]
pub async fn dash_task_details(app: AppHandle, task_ref: String) -> TaskDetails {
    let dash = state(&app).dash.clone();
    dash.task_details(&task_ref).await
}

/// A Notion calendar entry's page body, from the hub now.
#[tauri::command(rename_all = "snake_case")]
pub async fn dash_meeting_body(app: AppHandle, meeting_ref: String) -> Result<MeetingBody, String> {
    let dash = state(&app).dash.clone();
    dash.meeting_body(&meeting_ref).await
}

/// How projects are shown and the dashboard's display settings.
#[tauri::command(rename_all = "snake_case")]
pub fn dash_prefs(app: AppHandle) -> Prefs {
    state(&app).prefs.load()
}

#[tauri::command(rename_all = "snake_case")]
pub fn dash_save_prefs(app: AppHandle, prefs: Prefs) -> Result<Prefs, String> {
    let saved = state(&app).prefs.save(prefs).map_err(|e| e.to_string())?;
    let _ = app.emit("prefs:changed", &saved);
    #[cfg(any(target_os = "macos", target_os = "android"))]
    crate::widget::changed(&app);
    Ok(saved)
}

/// Archives or restores a project on the hub, for every device. The
/// Projects view shows it at once; `write:settled` follows.
#[tauri::command(rename_all = "snake_case")]
pub fn dash_archive_project(app: AppHandle, project: String, archived: bool) -> Uuid {
    let id = state(&app).dash.archive_project(project, archived);
    send(&app, id)
}

/// Projects, databases and people for editing a suggestion: the cached
/// copy (shared with the capture form), refreshed from the hub when it can.
#[tauri::command(rename_all = "snake_case")]
pub async fn dash_form_options(app: AppHandle) -> Option<FormOptions> {
    let (hub, path) = {
        let s = state(&app);
        (s.hub.clone(), s.options.clone())
    };
    if let Some(client) = hub.get()
        && let Ok(o) = client.form_options().await
    {
        if let Err(e) = atrium_edge_client::save_options(&path, &o) {
            tracing::warn!(error = %e, "cannot cache the form options");
        }
        return Some(o);
    }
    atrium_edge_client::load_options(&path)
}

/// What the UI needs to know about the app it runs in.
#[derive(Serialize)]
pub struct AppInfo {
    /// `macos`, `windows`, `android`, …
    pub os: &'static str,
    pub version: &'static str,
    /// The capture hotkey, on the desktop.
    pub hotkey: Option<String>,
}

/// A screen a link asked for in the last moments, which a page that is
/// only now starting may have missed (see [`ASKED`]). Taken once.
#[tauri::command(rename_all = "snake_case")]
pub fn dash_take_route() -> Option<String> {
    ASKED
        .lock()
        .expect("route lock")
        .take()
        .filter(|(_, at)| at.elapsed() < ASKED_FOR)
        .map(|(r, _)| r)
}

#[tauri::command(rename_all = "snake_case")]
pub fn dash_info(app: AppHandle) -> AppInfo {
    let hotkey = Settings::load_or_create(&state(&app).settings)
        .ok()
        .filter(|_| cfg!(desktop))
        .map(|s| s.hotkey);
    AppInfo {
        os: std::env::consts::OS,
        version: env!("CARGO_PKG_VERSION"),
        hotkey,
    }
}

/// `edge.yaml` for the Settings screen.
#[derive(Serialize)]
pub struct SettingsInfo {
    pub settings: Settings,
    /// Where the file is.
    pub file: String,
    /// Whether the capture hotkey may read other apps' text (macOS
    /// Accessibility); None where the OS has no such permission.
    pub accessibility: Option<bool>,
    /// This device captures (the desktop): the hotkeys and chat apply.
    pub capture: bool,
}

fn settings_info(app: &AppHandle, settings: Settings) -> SettingsInfo {
    #[cfg(desktop)]
    let accessibility = crate::desktop::accessibility(false);
    #[cfg(mobile)]
    let accessibility = None;
    SettingsInfo {
        settings,
        file: state(app).settings.display().to_string(),
        accessibility,
        capture: cfg!(desktop),
    }
}

#[tauri::command(rename_all = "snake_case")]
pub fn dash_settings(app: AppHandle) -> Result<SettingsInfo, String> {
    let settings = Settings::load_or_create(&state(&app).settings)?;
    Ok(settings_info(&app, settings))
}

/// Saves `edge.yaml` and applies it at once: the hotkeys, what a capture
/// reads, the chat popup, and a new hub address with the same token.
#[tauri::command(rename_all = "snake_case")]
pub fn dash_save_settings(app: AppHandle, settings: Settings) -> Result<SettingsInfo, String> {
    settings.validate()?;
    let path = state(&app).settings.clone();
    let old = Settings::load_or_create(&path).unwrap_or_default();
    #[cfg(desktop)]
    crate::desktop::apply_settings(&app, &settings)?;
    if let Err(e) = settings.save(&path) {
        #[cfg(desktop)]
        let _ = crate::desktop::apply_settings(&app, &old);
        return Err(e);
    }
    let s = state(&app);
    if settings.hub_url != old.hub_url
        && let Some(url) = settings.hub_url.clone()
    {
        match crate::token::load(&s.data_dir) {
            Some(token) => {
                s.hub.set(
                    url.clone(),
                    HubClient::with_agent(&url, &token, crate::HUB_TIMEOUT, crate::AGENT),
                );
                s.dash.reconnect();
            }
            None => tracing::warn!("no hub token: pair this device to use {url}"),
        }
    }
    Ok(settings_info(&app, settings))
}

/// The Accessibility permission; with `ask`, macOS's prompt and System
/// Settings at the list.
#[tauri::command(rename_all = "snake_case")]
pub fn dash_accessibility(ask: bool) -> Option<bool> {
    #[cfg(desktop)]
    return crate::desktop::accessibility(ask);
    #[cfg(mobile)]
    {
        let _ = ask;
        None
    }
}

/// Connects to a hub from a pairing link (`atrium://pair?hub=…&token=…`).
#[tauri::command(rename_all = "snake_case")]
pub async fn dash_pair(app: AppHandle, link: String) -> Result<Connection, String> {
    match crate::link::parse(link.trim())? {
        crate::link::Link::Pair { hub, token } => pair(&app, hub, token).await,
        _ => Err("that is not a pairing link (atrium://pair?hub=…&token=…)".into()),
    }
}

/// Checks the hub and the token, then stores both and reconnects.
pub async fn pair(app: &AppHandle, hub: String, token: String) -> Result<Connection, String> {
    let client = HubClient::with_agent(&hub, &token, PAIR_TIMEOUT, crate::AGENT);
    client.today().await.map_err(|e| {
        if e.is_unreachable() {
            format!("{e}. Is Tailscale on, and is the address right?")
        } else {
            format!("{e}. Create a new token with `atrium-hub token create … --qr`.")
        }
    })?;
    let s = state(app);
    crate::token::save(&s.data_dir, &token)?;
    atrium_edge_client::save_hub_url(&s.settings, &hub)?;
    s.hub.set(
        hub.clone(),
        HubClient::with_agent(&hub, &token, crate::HUB_TIMEOUT, crate::AGENT),
    );
    s.dash.reconnect();
    tracing::info!(hub, "paired");
    Ok(s.dash.connection())
}

/// An inbox item's email in full, for "Where it came from": work mail's
/// from Apple Mail on this Mac, Gmail's from the hub (`messages.get`).
/// `title` picks the item's own passage to highlight; `excerpt` is the
/// one the item carries.
#[tauri::command(rename_all = "snake_case")]
pub async fn dash_email(
    app: AppHandle,
    account: String,
    message_id: String,
    title: String,
    excerpt: Option<String>,
) -> Result<EmailView, String> {
    #[cfg(desktop)]
    if let Some(v) = crate::workmail::email_view(&app, &account, &message_id, &title)? {
        return Ok(v);
    }
    let _ = &title;
    let client = state(&app).hub.get().ok_or("Not paired with a hub.")?;
    let m = client
        .message(&format!("gmail:{account}:{message_id}"))
        .await
        .map_err(|e| e.to_string())?;
    Ok(EmailView::from_message(m, excerpt))
}

/// Opens a link: a Notion page in the browser or the Notion app, or on
/// the Mac an Apple Mail message (`message:`).
#[tauri::command(rename_all = "snake_case")]
pub fn dash_open_url(app: AppHandle, url: String) -> Result<(), String> {
    let mail = cfg!(target_os = "macos") && url.starts_with("message:");
    if !url.starts_with("https://") && !mail {
        return Err(format!("not opening {url:?}: only https and Mail links"));
    }
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| e.to_string())
}
