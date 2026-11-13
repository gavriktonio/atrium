//! The chat popup: capture → pick a model and a surface, add instructions →
//! a new conversation there. T3 threads start on this Mac with `t3 thread
//! start`, in the project `chat.t3.project`; Hermes (Discord) is not set up
//! yet, so the popup shows it disabled.
//!
//! The popup window renders [`ChatForm`]: it calls `get_chat` when it loads
//! and listens for the `chat` event after that.

use std::io::Write as _;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use atrium_core::capture::CapturePayload;
use atrium_edge_client::chat::{self, ChatModel, ChatRequest, Surface};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use uuid::Uuid;

use crate::flow::{self, Edge};

pub const CHAT_WINDOW: &str = "chat";

#[derive(Debug, Clone, Serialize)]
pub struct ChatForm {
    pub id: Uuid,
    pub capture: CapturePayload,
    pub models: Vec<ChatModel>,
    pub default_model: String,
    pub surfaces: Vec<SurfaceOption>,
    pub hotkey: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SurfaceOption {
    pub id: Surface,
    pub label: &'static str,
    pub available: bool,
}

/// The open popup's capture.
#[derive(Default)]
pub struct ChatState(Mutex<Option<ChatForm>>);

impl ChatState {
    fn get(&self) -> Option<ChatForm> {
        self.0.lock().expect("chat lock").clone()
    }

    fn set(&self, app: &AppHandle, form: Option<ChatForm>) {
        *self.0.lock().expect("chat lock") = form.clone();
        let _ = app.emit_to(CHAT_WINDOW, "chat", form);
    }
}

fn state(app: &AppHandle) -> &ChatState {
    app.state::<ChatState>().inner()
}

fn edge(app: &AppHandle) -> Arc<Edge> {
    app.state::<Arc<Edge>>().inner().clone()
}

fn show(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(CHAT_WINDOW) {
        let _ = w.center();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let built = WebviewWindowBuilder::new(app, CHAT_WINDOW, WebviewUrl::App("chat.html".into()))
        .title("Start chat · Atrium")
        .inner_size(560.0, 560.0)
        .min_inner_size(420.0, 420.0)
        .always_on_top(true)
        .skip_taskbar(true)
        .center()
        .focused(true)
        .build();
    match built {
        Ok(w) => {
            let handle = w.clone();
            // Closing hides the window, so the next chat opens instantly.
            w.on_window_event(move |e| {
                if let tauri::WindowEvent::CloseRequested { api, .. } = e {
                    api.prevent_close();
                    let _ = handle.hide();
                }
            });
        }
        Err(e) => tracing::error!(error = %e, "cannot open the chat window"),
    }
}

fn hide(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(CHAT_WINDOW) {
        let _ = w.hide();
    }
}

/// Reads the selection from the frontmost app, then opens the popup.
pub async fn capture_selection(app: AppHandle, edge: Arc<Edge>) {
    if let Some(payload) = flow::read_capture(&edge).await {
        open(&app, &edge, payload);
    }
}

/// Opens the popup for a capture.
pub fn open(app: &AppHandle, edge: &Edge, capture: CapturePayload) {
    let settings = edge.settings().chat;
    let form = ChatForm {
        id: Uuid::new_v4(),
        capture,
        models: settings.models.clone(),
        default_model: settings.default_label().to_owned(),
        surfaces: Surface::ALL
            .iter()
            .map(|&s| SurfaceOption {
                id: s,
                label: s.label(),
                available: s.available(),
            })
            .collect(),
        hotkey: settings.hotkey.clone(),
    };
    state(app).set(app, Some(form));
    show(app);
}

/// `t3 thread start --json`'s answer.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Started {
    thread_id: String,
}

/// `t3 thread show --json`'s answer, the part read here.
#[derive(Debug, Deserialize)]
struct Shown {
    thread: ShownThread,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShownThread {
    link: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    provider_instance_id: Option<String>,
    #[serde(default)]
    model: Option<String>,
}

/// A started thread, as `t3 thread show` reports it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ThreadShown {
    /// Opens the thread in T3.
    pub link: String,
    /// `failed` when T3 could not even prepare its workspace.
    pub status: Option<String>,
    /// The provider instance and model slug it runs on.
    pub provider: Option<String>,
    pub model: Option<String>,
}

/// A thread's link, status and model (`t3 thread show`). Blocking.
pub(crate) fn thread_shown(command: &str, thread: &str) -> Result<ThreadShown, String> {
    let out = crate::machine::command(command)
        .args(["thread", "show", thread, "--messages", "0", "--json"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run {command}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "t3 thread show: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let shown: Shown = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("unexpected answer from t3 thread show: {e}"))?;
    let t = shown.thread;
    let link = t
        .link
        .filter(|l| l.starts_with("https://"))
        .ok_or("t3 has no link for the thread")?;
    Ok(ThreadShown {
        link,
        status: t.status,
        provider: t.provider_instance_id,
        model: t.model,
    })
}

/// Starts a T3 thread and returns its id. Blocking: run it off the main
/// thread.
pub(crate) fn start_t3(command: &str, args: &[String], message: &str) -> Result<String, String> {
    let mut child = crate::machine::command(command)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {command}: {e}. Is T3 Code installed?"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(message.as_bytes())
            .map_err(|e| format!("cannot send the message to t3: {e}"))?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = err.trim();
        return Err(if err.is_empty() {
            format!("t3 failed ({})", out.status)
        } else {
            format!("t3: {err}")
        });
    }
    let started: Started = serde_json::from_slice(&out.stdout).map_err(|e| {
        format!(
            "unexpected answer from t3 ({e}): {}",
            String::from_utf8_lossy(&out.stdout).trim()
        )
    })?;
    Ok(started.thread_id)
}

#[tauri::command]
pub fn get_chat(app: AppHandle) -> Option<ChatForm> {
    state(&app).get()
}

/// Starts the conversation. Errors are shown in the popup, which stays open.
#[tauri::command]
pub async fn start_chat(app: AppHandle, request: ChatRequest) -> Result<(), String> {
    let form = state(&app)
        .get()
        .ok_or("there is no capture to chat about")?;
    let edge = edge(&app);
    let settings = edge.settings().chat;
    let model = settings
        .model(&request.model)
        .ok_or_else(|| format!("unknown model {:?}", request.model))?
        .clone();
    if !request.surface.available() {
        return Err(format!(
            "{} is not set up yet. Choose T3.",
            request.surface.label()
        ));
    }
    let home = app.path().home_dir().map_err(|e| e.to_string())?;
    let command = chat::expand_home(&settings.t3.command, &home);
    let project = chat::expand_home(&settings.t3.project, &home);
    if !std::path::Path::new(&project).is_dir() {
        return Err(format!(
            "{project} does not exist: create it and add it to T3 (t3 project add {project}), \
             or choose another T3 project in Settings → Capture"
        ));
    }
    let title = chat::title(&form.capture, &request.instructions);
    let message = chat::first_message(&form.capture, &request.instructions);
    let args = chat::t3_start_args(&project, &model, request.t3_tools, &title);
    let lite = model.provider_for(request.t3_tools) != model.provider;
    let cmd = command.clone();
    let thread = tauri::async_runtime::spawn_blocking(move || start_t3(&cmd, &args, &message))
        .await
        .map_err(|e| e.to_string())??;
    tracing::info!(thread, model = model.label, lite, "chat started in T3");

    state(&app).set(&app, None);
    hide(&app);
    // Brings T3 to the front on the chats project, where the new thread is
    // at the top. There is no link to one thread.
    if let Err(e) = Command::new(&command).args(["app", &project]).spawn() {
        tracing::warn!(error = %e, "cannot open T3");
    }
    flow::notify(
        &app,
        &format!(
            "Chat started in T3 with {}{}: {title}",
            model.label,
            if lite { " (no T3 tools)" } else { "" }
        ),
    );
    Ok(())
}

/// Hides the popup (Esc, Cancel) and drops the capture.
#[tauri::command]
pub fn close_chat(app: AppHandle) {
    state(&app).set(&app, None);
    hide(&app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_t3s_answer() {
        let s: Started = serde_json::from_str(
            r#"{"threadId":"mcp:c4e7","runId":"run:1","status":"running","reply":null}"#,
        )
        .unwrap();
        assert_eq!(s.thread_id, "mcp:c4e7");
    }

    #[cfg(unix)]
    #[test]
    fn reads_a_threads_link() {
        let fake = |json: &str| {
            let dir = std::env::temp_dir().join(format!("atrium-t3-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("t3");
            std::fs::write(&path, format!("#!/bin/sh\nprintf '%s' '{json}'\n")).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path.display().to_string()
        };
        let t3 = fake(
            r#"{"thread":{"threadId":"a","link":"https://app.t3.codes/threads/e/a","providerInstanceId":"claudeAgent","model":"claude-opus-5-5"},"messages":[]}"#,
        );
        let shown = thread_shown(&t3, "a").unwrap();
        assert_eq!(shown.link, "https://app.t3.codes/threads/e/a");
        assert_eq!(shown.provider.as_deref(), Some("claudeAgent"));
        assert_eq!(shown.model.as_deref(), Some("claude-opus-5-5"));
        let t3 = fake(r#"{"thread":{"threadId":"a","link":null}}"#);
        assert!(thread_shown(&t3, "a").is_err());
    }

    /// A stand-in `t3` that answers with the message it read on stdin.
    #[cfg(unix)]
    #[test]
    fn sends_the_message_on_stdin_and_reports_failures() {
        let sh = |script: &str| vec!["-c".to_owned(), script.to_owned()];
        let echo = r#"printf '{"threadId":"%s"}' "$(cat)""#;
        assert_eq!(start_t3("sh", &sh(echo), "hello").unwrap(), "hello");
        let err = start_t3("sh", &sh("echo 'no such project' >&2; exit 1"), "").unwrap_err();
        assert_eq!(err, "t3: no such project");
        assert!(start_t3("sh", &sh("echo nope"), "").is_err());
        assert!(start_t3("/no/such/t3", &[], "").is_err());
    }
}
