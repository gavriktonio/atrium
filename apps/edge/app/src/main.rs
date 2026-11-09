//! Atrium edge app: a menu bar app with a capture hotkey, the suggestion
//! form and an offline queue (ADR 0005, ADR 0009).
//!
//! OS-specific capture lives in `atrium-capture`; the hub client, queue and
//! settings in `atrium-edge-client`. This crate is the Tauri shell: tray,
//! hotkey, `atrium://` links, the form window and notifications.

// No console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod debug;
mod flow;
mod link;
mod probe;
mod token;

use std::sync::Arc;
use std::time::Duration;

use atrium_capture::Platform;
use atrium_core::capture::CaptureMethod;
use atrium_edge_client::{HubClient, Settings};
use flow::{Edge, Paths};
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_deep_link::DeepLinkExt;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
use tracing_subscriber::EnvFilter;

/// A capture waits for the AI's guesses on the hub (up to 90 s there).
const HUB_TIMEOUT: Duration = Duration::from_secs(100);

/// The capture backend for this OS.
fn platform() -> Arc<dyn Platform> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(atrium_capture::macos::MacPlatform::new())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Arc::new(Unsupported)
    }
}

/// Until an OS has a backend, every capture is a blank form.
#[cfg(not(target_os = "macos"))]
struct Unsupported;

#[cfg(not(target_os = "macos"))]
impl Platform for Unsupported {
    fn frontmost(&self) -> atrium_capture::Frontmost {
        atrium_capture::Frontmost::default()
    }
    fn read_selection(&self) -> atrium_capture::Result<Option<atrium_capture::Selection>> {
        Ok(None)
    }
    fn copy_selection(&self) -> atrium_capture::Result<Option<String>> {
        Ok(None)
    }
}

fn edge(app: &AppHandle) -> Arc<Edge> {
    app.state::<Arc<Edge>>().inner().clone()
}

fn capture_now(app: &AppHandle) {
    let (app, edge) = (app.clone(), edge(app));
    tauri::async_runtime::spawn(flow::capture_selection(app, edge));
}

fn handle_link(app: &AppHandle, url: &str) {
    match link::parse(url) {
        Ok(link::Link::CaptureSelection) => capture_now(app),
        Ok(link::Link::CaptureText(front, sel)) => {
            let edge = edge(app);
            let payload =
                atrium_capture::payload(front, sel, CaptureMethod::UrlScheme, &edge.limits);
            tauri::async_runtime::spawn(flow::open_capture(app.clone(), edge, payload));
        }
        Ok(link::Link::Review) => {
            tauri::async_runtime::spawn(flow::review_pending(app.clone(), edge(app)));
        }
        Err(e) => tracing::warn!("ignored link: {e}"),
    }
}

/// Opens a file in its default app (the settings file in a text editor).
fn open_file(path: &std::path::Path) {
    #[cfg(target_os = "macos")]
    let res = std::process::Command::new("open")
        .args(["-t"])
        .arg(path)
        .spawn();
    #[cfg(windows)]
    let res = std::process::Command::new("notepad").arg(path).spawn();
    #[cfg(not(any(target_os = "macos", windows)))]
    let res = std::process::Command::new("xdg-open").arg(path).spawn();
    if let Err(e) = res {
        tracing::warn!(error = %e, path = %path.display(), "cannot open file");
    }
}

fn build_tray(app: &AppHandle, hotkey: &str) -> tauri::Result<()> {
    let capture = MenuItem::with_id(
        app,
        "capture",
        format!("Capture selection ({hotkey})"),
        true,
        None::<&str>,
    )?;
    let review = MenuItem::with_id(app, "review", "Review pending…", true, None::<&str>)?;
    let send = MenuItem::with_id(app, "send", "Send queued captures", true, None::<&str>)?;
    let test = MenuItem::with_id(app, "test", "Test capture in an app…", true, None::<&str>)?;
    let login = CheckMenuItem::with_id(
        app,
        "login",
        "Open at login",
        true,
        app.autolaunch().is_enabled().unwrap_or(false),
        None::<&str>,
    )?;
    let settings = MenuItem::with_id(app, "settings", "Settings…", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Atrium", true, None::<&str>)?;
    let sep = || PredefinedMenuItem::separator(app);
    #[cfg(target_os = "macos")]
    let menu = {
        let access = MenuItem::with_id(
            app,
            "accessibility",
            "Accessibility permission…",
            true,
            None::<&str>,
        )?;
        Menu::with_items(
            app,
            &[
                &capture,
                &review,
                &sep()?,
                &send,
                &test,
                &sep()?,
                &login,
                &settings,
                &access,
                &sep()?,
                &quit,
            ],
        )?
    };
    #[cfg(not(target_os = "macos"))]
    let menu = Menu::with_items(
        app,
        &[
            &capture,
            &review,
            &sep()?,
            &send,
            &test,
            &sep()?,
            &login,
            &settings,
            &sep()?,
            &quit,
        ],
    )?;

    let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png"))?;
    TrayIconBuilder::with_id("main")
        .icon(icon)
        .icon_as_template(true)
        .tooltip("atrium")
        .menu(&menu)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "capture" => capture_now(app),
            "review" => {
                tauri::async_runtime::spawn(flow::review_pending(app.clone(), edge(app)));
            }
            "send" => {
                let (app, edge) = (app.clone(), edge(app));
                tauri::async_runtime::spawn(async move {
                    flow::flush_queue(&app, &edge, false).await;
                });
            }
            "test" => {
                tauri::async_runtime::spawn(probe::start(app.clone()));
            }
            "login" => {
                let auto = app.autolaunch();
                let on = auto.is_enabled().unwrap_or(false);
                let res = if on { auto.disable() } else { auto.enable() };
                if let Err(e) = res {
                    flow::notify(app, &format!("Cannot change Open at login: {e}"));
                }
            }
            "settings" => open_file(&edge(app).paths.settings),
            #[cfg(target_os = "macos")]
            "accessibility" => {
                if atrium_capture::macos::is_trusted(true) {
                    flow::notify(app, "Accessibility access is on.");
                }
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .build(app)?;
    Ok(())
}

/// Moves the settings and queue from before the rename to Atrium (bundle id
/// `dev.lifehub.edge`) into `dir`, unless `dir` already exists.
fn adopt_legacy_dir(dir: &std::path::Path) {
    let Some(legacy) = dir.parent().map(|p| p.join("dev.lifehub.edge")) else {
        return;
    };
    if dir.exists() || !legacy.is_dir() {
        return;
    }
    match std::fs::rename(&legacy, dir) {
        Ok(()) => tracing::info!("moved {} to {}", legacy.display(), dir.display()),
        Err(e) => tracing::warn!(error = %e, "cannot move {}", legacy.display()),
    }
}

fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "macos")]
    app.set_activation_policy(tauri::ActivationPolicy::Accessory);

    let config_dir = app.path().app_config_dir()?;
    let data_dir = app.path().app_data_dir()?;
    adopt_legacy_dir(&config_dir);
    if data_dir != config_dir {
        adopt_legacy_dir(&data_dir);
    }
    let paths = Paths {
        settings: config_dir.join("edge.yaml"),
        queue: data_dir.join("queue"),
        options: data_dir.join("form-options.json"),
    };
    let settings = match Settings::load_or_create(&paths.settings) {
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
    let client = match (&hub_url, token::load()) {
        (Some(url), Some(token)) => Some(HubClient::with_agent(
            url,
            &token,
            HUB_TIMEOUT,
            concat!("atrium-edge/", env!("CARGO_PKG_VERSION")),
        )),
        (Some(_), None) => {
            tracing::warn!(
                "no hub token (keychain {}/{} or ATRIUM_EDGE_TOKEN); captures will be queued",
                token::SERVICE,
                token::ACCOUNT
            );
            None
        }
        (None, _) => None,
    };
    let hotkey = settings.hotkey.clone();
    let edge = Arc::new(Edge::new(settings, paths, client, platform())?);
    app.manage(edge.clone());

    app.manage(probe::Reports::default());

    let handle = app.handle().clone();
    // Turn Open at login on once; after that the menu item decides.
    let marker = data_dir.join("open-at-login-set");
    if !marker.exists() {
        match handle.autolaunch().enable() {
            Ok(()) => {
                let _ = std::fs::write(&marker, b"");
            }
            Err(e) => tracing::warn!(error = %e, "cannot turn on Open at login"),
        }
    }
    build_tray(&handle, &hotkey)?;
    if let Err(e) = handle.global_shortcut().register(hotkey.as_str()) {
        tracing::error!(hotkey, error = %e, "cannot register the hotkey");
        flow::notify(
            &handle,
            &format!("Cannot use the hotkey {hotkey}: {e}. Change it in Settings."),
        );
    }

    #[cfg(target_os = "macos")]
    if !atrium_capture::macos::is_trusted(false) {
        // Shows macOS's prompt; captures fall back to the clipboard until allowed.
        atrium_capture::macos::is_trusted(true);
    }

    let links = handle.clone();
    handle.deep_link().on_open_url(move |event| {
        for url in event.urls() {
            handle_link(&links, url.as_str());
        }
    });
    if let Ok(Some(urls)) = handle.deep_link().get_current() {
        for url in urls {
            handle_link(&handle, url.as_str());
        }
    }

    flow::spawn_flush_loop(handle, edge);
    Ok(())
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    tauri::Builder::default()
        // First, so a second launch (e.g. a atrium:// link on Windows)
        // hands its arguments to the running app and exits.
        .plugin(tauri_plugin_single_instance::init(|_app, _argv, _cwd| {}))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state() == ShortcutState::Pressed {
                        capture_now(app);
                    }
                })
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            flow::get_form,
            flow::submit,
            flow::save_for_later,
            flow::dismiss,
            flow::close_form,
            probe::get_probes,
            probe::test_again,
            probe::clear_probes,
            debug::debug_context,
            debug::copy_probes,
        ])
        .setup(setup)
        .build(tauri::generate_context!())
        .expect("cannot start the Atrium edge app")
        // Stay in the menu bar when the form window is closed.
        .run(|_app, event| {
            if let tauri::RunEvent::ExitRequested { api, code, .. } = event
                && code.is_none()
            {
                api.prevent_exit();
            }
        });
}
