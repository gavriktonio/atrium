//! The Atrium app (ADR 0005, 0009, 0013). On the desktop: a menu bar app
//! with a capture hotkey, the suggestion form, an offline queue, the chat
//! popup and the dashboard window. On Android: the dashboard.
//!
//! OS-specific capture lives in `atrium-capture`; the hub client, queues,
//! settings and the dashboard's logic in `atrium-edge-client`. This crate
//! is the Tauri shell: windows, commands, events, `atrium://` links, and on
//! the desktop the tray and hotkey.

#[cfg(desktop)]
mod chat;
mod dashboard;
#[cfg(desktop)]
mod debug;
#[cfg(desktop)]
mod desktop;
#[cfg(desktop)]
mod flow;
mod handoff;
mod link;
#[cfg(desktop)]
mod machine;
#[cfg(desktop)]
mod probe;
mod token;
#[cfg(any(target_os = "macos", target_os = "android"))]
mod widget;
#[cfg(desktop)]
mod workmail;

use std::sync::Arc;
use std::time::Duration;

use atrium_edge_client::{
    Dashboard, FilePrefs, HubClient, PrefsStore, Settings, SharedClient, Store, WriteQueue,
};
use tauri::{AppHandle, Manager};
use tauri_plugin_deep_link::DeepLinkExt;
use tracing_subscriber::EnvFilter;

/// A capture waits for the AI's guesses on the hub (up to 90 s there).
pub(crate) const HUB_TIMEOUT: Duration = Duration::from_secs(100);
pub(crate) const AGENT: &str = concat!("atrium-edge/", env!("CARGO_PKG_VERSION"));
/// In the data dir once Open at login was turned on the first time.
pub(crate) const OPEN_AT_LOGIN_MARKER: &str = "open-at-login-set";

#[cfg(mobile)]
fn dash(app: &AppHandle) -> Arc<Dashboard> {
    app.state::<dashboard::State>().dash.clone()
}

fn handle_link(app: &AppHandle, url: &str) {
    match link::parse(url) {
        Ok(link::Link::Open) => dashboard::show(app),
        Ok(link::Link::OpenAt(route)) => dashboard::show_at(app, Some(&route)),
        Ok(link::Link::Pair { hub, token }) => {
            dashboard::show(app);
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = dashboard::pair(&app, hub, token).await {
                    tracing::warn!("pairing failed: {e}");
                    use tauri::Emitter;
                    let _ = app.emit("pair:failed", e);
                }
            });
        }
        #[cfg(desktop)]
        Ok(link::Link::CaptureSelection) => desktop::capture_now(app),
        #[cfg(desktop)]
        Ok(link::Link::CaptureText(front, sel)) => {
            let edge = desktop::edge(app);
            let method = atrium_core::capture::CaptureMethod::UrlScheme;
            let payload = atrium_capture::payload(front, sel, method, &edge.limits());
            tauri::async_runtime::spawn(flow::open_capture(app.clone(), edge, payload));
        }
        #[cfg(desktop)]
        Ok(link::Link::ChatSelection) => desktop::chat_now(app),
        #[cfg(desktop)]
        Ok(link::Link::ChatText(front, sel)) => {
            let edge = desktop::edge(app);
            let method = atrium_core::capture::CaptureMethod::UrlScheme;
            let payload = atrium_capture::payload(front, sel, method, &edge.limits());
            chat::open(app, &edge, payload);
        }
        #[cfg(desktop)]
        Ok(link::Link::Review) => {
            tauri::async_runtime::spawn(flow::review_pending(app.clone(), desktop::edge(app)));
        }
        // No capture form on a phone: text handed over becomes a quick add.
        #[cfg(mobile)]
        Ok(link::Link::CaptureText(_, sel)) => {
            let d = dash(app);
            let id = d.quick_add(&sel.text, "atrium://capture");
            tauri::async_runtime::spawn(async move { d.send(id).await });
            dashboard::show(app);
        }
        #[cfg(mobile)]
        Ok(
            link::Link::CaptureSelection
            | link::Link::Review
            | link::Link::ChatSelection
            | link::Link::ChatText(..),
        ) => dashboard::show(app),
        Err(e) => tracing::warn!("ignored link: {e}"),
    }
}

/// Moves the settings and queue from before the rename to Atrium (bundle id
/// `dev.lifehub.edge`) into `dir`, unless `dir` already exists. Only for the
/// real app: a build with another identifier (a test build) leaves it alone.
/// The Open at login marker is dropped: it stood for the old app's login
/// item, so Atrium turns its own on.
fn adopt_legacy_dir(dir: &std::path::Path) {
    if dir.file_name().and_then(|n| n.to_str()) != Some("dev.atrium.edge") {
        return;
    }
    let Some(legacy) = dir.parent().map(|p| p.join("dev.lifehub.edge")) else {
        return;
    };
    if dir.exists() || !legacy.is_dir() {
        return;
    }
    match std::fs::rename(&legacy, dir) {
        Ok(()) => {
            tracing::info!("moved {} to {}", legacy.display(), dir.display());
            let _ = std::fs::remove_file(dir.join(OPEN_AT_LOGIN_MARKER));
        }
        Err(e) => tracing::warn!(error = %e, "cannot move {}", legacy.display()),
    }
}

/// The dashboard over the views cached and the writes queued in the app's
/// data folder.
pub(crate) fn open_dashboard(
    data_dir: &std::path::Path,
    hub: Arc<SharedClient>,
    sink: Arc<dyn atrium_edge_client::Sink>,
) -> std::io::Result<Dashboard> {
    Ok(Dashboard::new(
        hub,
        Store::open(&data_dir.join("cache"))?,
        WriteQueue::open(&data_dir.join("queue").join("writes"))?,
        std::env::consts::OS,
        sink,
    ))
}

fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let config_dir = app.path().app_config_dir()?;
    let data_dir = app.path().app_data_dir()?;
    adopt_legacy_dir(&config_dir);
    if data_dir != config_dir {
        adopt_legacy_dir(&data_dir);
    }
    let settings_path = config_dir.join("edge.yaml");
    let options_path = data_dir.join("form-options.json");
    let settings = match Settings::load_or_create(&settings_path) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("settings: {e}; using defaults");
            Settings::default()
        }
    };
    // For development against a local hub, without editing edge.yaml.
    let hub_url = std::env::var("ATRIUM_EDGE_HUB_URL")
        .ok()
        .filter(|u| !u.is_empty())
        .or_else(|| settings.hub_url.clone());
    let client = match (&hub_url, token::load(&data_dir)) {
        (Some(url), Some(token)) => Some(HubClient::with_agent(url, &token, HUB_TIMEOUT, AGENT)),
        (Some(_), None) => {
            tracing::warn!(
                "no hub token (keychain {}/{}, {} in {}, or ATRIUM_EDGE_TOKEN); pair this device",
                token::SERVICE,
                token::ACCOUNT,
                token::FILE,
                data_dir.display()
            );
            None
        }
        (None, _) => None,
    };
    let hub = Arc::new(SharedClient::new(
        hub_url.filter(|_| client.is_some()),
        client,
    ));

    let dash = Arc::new(open_dashboard(
        &data_dir,
        hub.clone(),
        Arc::new(dashboard::EventSink(app.handle().clone())),
    )?);
    let prefs: Arc<dyn PrefsStore> = Arc::new(FilePrefs::new(data_dir.join("prefs.json")));
    // Projects archived on this device before the hub kept archiving: each
    // is queued on disk for the hub before it is cleared here.
    match atrium_edge_client::prefs::take_archived(prefs.as_ref(), |id| {
        dash.queue_archive(id.clone()).map(|_| ())
    }) {
        Ok(0) => {}
        Ok(_) => {
            let dash = dash.clone();
            tauri::async_runtime::spawn(async move { dash.flush().await });
        }
        Err(e) => tracing::warn!(error = %e, "cannot move archived projects to the hub"),
    }
    app.manage(dashboard::State {
        dash: dash.clone(),
        hub: hub.clone(),
        settings: settings_path.clone(),
        data_dir: data_dir.clone(),
        options: options_path.clone(),
        prefs,
    });
    tauri::async_runtime::spawn(dash.run_live());
    #[cfg(any(target_os = "macos", target_os = "android"))]
    widget::setup(app.handle(), &data_dir);
    #[cfg(desktop)]
    machine::setup(app.handle(), &data_dir);
    // OpenWhispr's meeting notes into the Inbox, where it is installed.
    #[cfg(desktop)]
    if let Ok(home) = app.path().home_dir() {
        tauri::async_runtime::spawn(atrium_edge_client::openwhispr::run(
            hub.clone(),
            settings_path.clone(),
            data_dir.clone(),
            home,
        ));
    }
    // Work mail from Apple Mail, classified on this Mac.
    #[cfg(desktop)]
    workmail::setup(
        app.handle(),
        hub.clone(),
        settings_path.clone(),
        data_dir.clone(),
    );
    // Other machines reach this machine's Ollama only through the gate.
    #[cfg(desktop)]
    tauri::async_runtime::spawn(atrium_edge_client::ollama_gate::run(
        settings.ollama_gate.clone(),
    ));

    #[cfg(desktop)]
    {
        let paths = flow::Paths {
            queue: data_dir.join("queue"),
            options: options_path,
        };
        desktop::setup(app, settings, paths, hub)?;
    }
    #[cfg(mobile)]
    {
        let _ = settings;
        dashboard::show(app.handle());
    }

    let handle = app.handle().clone();
    let links = handle.clone();
    handle.deep_link().on_open_url(move |event| {
        // Handled on a later turn of the event loop: macOS calls this inside
        // its open-URL event, where opening the dashboard window deadlocks
        // the app (the widget's links open it). On the main thread
        // `run_on_main_thread` would run at once, so it is sent from a task.
        let urls: Vec<String> = event.urls().iter().map(|u| u.to_string()).collect();
        let app = links.clone();
        tauri::async_runtime::spawn(async move {
            let main = app.clone();
            let _ = app.run_on_main_thread(move || {
                for url in &urls {
                    handle_link(&main, url);
                }
            });
        });
    });
    if let Ok(Some(urls)) = handle.deep_link().get_current() {
        for url in urls {
            handle_link(&handle, url.as_str());
        }
    }
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .try_init();

    let builder = tauri::Builder::default();
    #[cfg(desktop)]
    let builder = desktop::plugins(builder).invoke_handler(tauri::generate_handler![
        flow::get_form,
        flow::submit,
        flow::save_for_later,
        flow::dismiss,
        flow::close_form,
        chat::get_chat,
        chat::start_chat,
        chat::close_chat,
        probe::get_probes,
        probe::test_again,
        probe::clear_probes,
        debug::debug_context,
        debug::copy_probes,
        dashboard::dash_view,
        dashboard::dash_peek,
        dashboard::dash_refresh,
        dashboard::dash_update_task,
        dashboard::dash_create_task,
        dashboard::dash_delete_task,
        dashboard::dash_cancel,
        dashboard::dash_prefs,
        dashboard::dash_save_prefs,
        dashboard::dash_archive_project,
        dashboard::dash_settings,
        dashboard::dash_save_settings,
        dashboard::dash_accessibility,
        dashboard::dash_create_meeting,
        dashboard::dash_update_meeting,
        dashboard::dash_delete_meeting,
        dashboard::dash_accept,
        dashboard::dash_dismiss,
        dashboard::dash_feedback,
        dashboard::dash_email,
        dashboard::dash_snooze,
        dashboard::dash_skipped,
        dashboard::dash_promote,
        dashboard::dash_push_note,
        dashboard::dash_quick_add,
        dashboard::dash_connection,
        dashboard::dash_form_options,
        dashboard::dash_task_details,
        dashboard::dash_meeting_body,
        dashboard::dash_info,
        dashboard::dash_take_route,
        dashboard::dash_pair,
        dashboard::dash_open_url,
        handoff::dash_handoff,
        handoff::dash_handoff_item,
        handoff::dash_handoff_machines,
        handoff::dash_handoff_job,
        handoff::dash_set_project_repo,
        workmail::dash_work_mail,
        workmail::dash_full_disk_access,
    ]);
    #[cfg(mobile)]
    let builder = builder.invoke_handler(tauri::generate_handler![
        dashboard::dash_view,
        dashboard::dash_peek,
        dashboard::dash_refresh,
        dashboard::dash_update_task,
        dashboard::dash_create_task,
        dashboard::dash_delete_task,
        dashboard::dash_cancel,
        dashboard::dash_prefs,
        dashboard::dash_save_prefs,
        dashboard::dash_archive_project,
        dashboard::dash_settings,
        dashboard::dash_save_settings,
        dashboard::dash_accessibility,
        dashboard::dash_create_meeting,
        dashboard::dash_update_meeting,
        dashboard::dash_delete_meeting,
        dashboard::dash_accept,
        dashboard::dash_dismiss,
        dashboard::dash_feedback,
        dashboard::dash_email,
        dashboard::dash_snooze,
        dashboard::dash_skipped,
        dashboard::dash_promote,
        dashboard::dash_push_note,
        dashboard::dash_quick_add,
        dashboard::dash_connection,
        dashboard::dash_form_options,
        dashboard::dash_task_details,
        dashboard::dash_meeting_body,
        dashboard::dash_info,
        dashboard::dash_take_route,
        dashboard::dash_pair,
        dashboard::dash_open_url,
        handoff::dash_handoff,
        handoff::dash_handoff_item,
        handoff::dash_handoff_machines,
        handoff::dash_handoff_job,
        handoff::dash_set_project_repo,
    ]);

    builder
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .setup(setup)
        .build(tauri::generate_context!())
        .expect("cannot start the Atrium app")
        .run(|app, event| match event {
            // On the desktop, stay in the menu bar when the windows close.
            #[cfg(desktop)]
            tauri::RunEvent::ExitRequested { api, code, .. } if code.is_none() => {
                api.prevent_exit();
            }
            // Clicking the app in the Dock or Finder while it runs.
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen { .. } => dashboard::show(app),
            // Phones close the event stream in the background.
            tauri::RunEvent::Resumed => {
                if let Some(s) = app.try_state::<dashboard::State>() {
                    s.dash.resumed();
                }
            }
            _ => {}
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adopting_the_legacy_dir_keeps_settings_and_drops_the_login_marker() {
        let base = std::env::temp_dir().join(format!("atrium-adopt-{}", std::process::id()));
        let legacy = base.join("dev.lifehub.edge");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("edge.yaml"), "hotkey: Ctrl+Alt+T\n").unwrap();
        std::fs::write(legacy.join(OPEN_AT_LOGIN_MARKER), "").unwrap();

        let dir = base.join("dev.atrium.edge");
        adopt_legacy_dir(&dir);
        let adopted = dir.join("edge.yaml").exists();
        let marker = dir.join(OPEN_AT_LOGIN_MARKER).exists();
        std::fs::remove_dir_all(&base).unwrap();
        assert!(adopted && !legacy.exists());
        assert!(!marker, "the old app's login marker was kept");
    }
}
