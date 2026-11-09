//! "Test capture…" in the menu bar: wait a few seconds while the user
//! switches to an app and selects text, run the capture probe on it and show
//! the report. Results collect in one window so several apps can be tested
//! and copied together: the rows for docs/capture-probe.md and what the
//! model gets for each capture ([`crate::debug`]).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use lifehub_capture::Limits;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

use crate::flow::Edge;

pub const PROBE_WINDOW: &str = "probe";
const COUNTDOWN: Duration = Duration::from_secs(5);

#[cfg(target_os = "macos")]
pub type Report = lifehub_capture::macos::probe::Report;

#[cfg(not(target_os = "macos"))]
#[derive(Debug, Clone, serde::Serialize)]
pub struct Report {
    pub app: String,
    pub text: String,
    pub row: String,
    pub payload: Option<lifehub_core::capture::CapturePayload>,
}

/// This session's reports, newest last.
#[derive(Default)]
pub struct Reports(Mutex<Vec<Report>>);

impl Reports {
    pub fn list(&self) -> Vec<Report> {
        self.0.lock().expect("reports lock").clone()
    }
}

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(PROBE_WINDOW) {
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let built = WebviewWindowBuilder::new(app, PROBE_WINDOW, WebviewUrl::App("probe.html".into()))
        .title("Test capture · lifehub")
        .inner_size(720.0, 640.0)
        .min_inner_size(480.0, 360.0)
        .center()
        .focused(true)
        .build();
    if let Err(e) = built {
        tracing::error!(error = %e, "cannot open the test window");
    }
}

fn hide_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(PROBE_WINDOW) {
        let _ = w.hide();
    }
}

#[cfg(target_os = "macos")]
fn probe_now(limits: Limits) -> Report {
    use lifehub_capture::macos::MacPlatform;
    use lifehub_capture::macos::probe::{ProbeOptions, run};
    run(
        &MacPlatform::new(),
        ProbeOptions {
            attributes: false,
            clipboard: true,
            tree: true,
            limits,
        },
    )
}

#[cfg(not(target_os = "macos"))]
fn probe_now(_: Limits) -> Report {
    Report {
        app: "?".into(),
        text: "No capture backend for this OS yet.".into(),
        row: String::new(),
        payload: None,
    }
}

/// Hides the test window (so it is not the app being tested), counts down,
/// then probes the frontmost app.
pub async fn start(app: AppHandle) {
    hide_window(&app);
    crate::flow::notify(
        &app,
        "Switch to the app and select a sentence in a longer text. Reading in 5 seconds…",
    );
    tokio::time::sleep(COUNTDOWN).await;
    // The edge app's own limits, so the payload is what a capture sends.
    let limits = app.state::<Arc<Edge>>().limits;
    let report = match tauri::async_runtime::spawn_blocking(move || probe_now(limits)).await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "probe failed");
            return;
        }
    };
    let all = {
        let reports = app.state::<Reports>();
        let mut list = reports.0.lock().expect("reports lock");
        list.push(report);
        list.clone()
    };
    show_window(&app);
    let _ = app.emit_to(PROBE_WINDOW, "probe", all);
}

#[tauri::command]
pub fn get_probes(app: AppHandle) -> Vec<Report> {
    app.state::<Reports>().list()
}

#[tauri::command]
pub fn test_again(app: AppHandle) {
    tauri::async_runtime::spawn(start(app));
}

#[tauri::command]
pub fn clear_probes(app: AppHandle) {
    app.state::<Reports>()
        .0
        .lock()
        .expect("reports lock")
        .clear();
    let _ = app.emit_to(PROBE_WINDOW, "probe", Vec::<Report>::new());
}
