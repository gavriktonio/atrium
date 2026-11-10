//! The desktop-only parts: the menu bar (tray), the capture and chat
//! hotkeys, Open at login, the capture form and the dock icon while the
//! dashboard is open.

use std::sync::Arc;

use atrium_capture::Platform;
use atrium_edge_client::{Settings, SharedClient};
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, Wry};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};

use crate::chat::{self, ChatState};
use crate::flow::{self, Edge, Paths};
use crate::probe;

/// Passed when the app starts at login: it then stays in the menu bar.
/// Opened any other way, it shows the dashboard.
const AUTOSTART_ARG: &str = "--autostart";

/// The plugins only the desktop has. Single-instance comes first, so a
/// second launch (e.g. an atrium:// link on Windows) hands its arguments to
/// the running app and exits.
pub fn plugins(builder: tauri::Builder<Wry>) -> tauri::Builder<Wry> {
    builder
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            crate::dashboard::show(app);
        }))
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec![AUTOSTART_ARG]),
        ))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, shortcut, event| {
                    if event.state() != ShortcutState::Pressed {
                        return;
                    }
                    if is_chat_hotkey(app, shortcut) {
                        chat_now(app);
                    } else {
                        capture_now(app);
                    }
                })
                .build(),
        )
}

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

pub fn edge(app: &AppHandle) -> Arc<Edge> {
    app.state::<Arc<Edge>>().inner().clone()
}

pub fn capture_now(app: &AppHandle) {
    let (app, edge) = (app.clone(), edge(app));
    tauri::async_runtime::spawn(flow::capture_selection(app, edge));
}

pub fn chat_now(app: &AppHandle) {
    let (app, edge) = (app.clone(), edge(app));
    tauri::async_runtime::spawn(chat::capture_selection(app, edge));
}

fn is_chat_hotkey(app: &AppHandle, shortcut: &Shortcut) -> bool {
    app.try_state::<Arc<Edge>>().is_some_and(|edge| {
        edge.settings()
            .chat
            .hotkey
            .parse::<Shortcut>()
            .is_ok_and(|s| s == *shortcut)
    })
}

/// Shows the dock icon (and the app menu) while the dashboard is open; the
/// app is menu-bar-only otherwise.
pub fn dock(app: &AppHandle, visible: bool) {
    #[cfg(target_os = "macos")]
    {
        let policy = if visible {
            tauri::ActivationPolicy::Regular
        } else {
            tauri::ActivationPolicy::Accessory
        };
        if let Err(e) = app.set_activation_policy(policy) {
            tracing::warn!(error = %e, "cannot change the dock icon");
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (app, visible);
}

/// The menu bar menu; the capture and chat items name their hotkeys.
fn tray_menu(app: &AppHandle, hotkey: &str, chat_hotkey: &str) -> tauri::Result<Menu<Wry>> {
    let open = MenuItem::with_id(app, "open", "Open Atrium", true, None::<&str>)?;
    let capture = MenuItem::with_id(
        app,
        "capture",
        format!("Capture selection ({hotkey})"),
        true,
        None::<&str>,
    )?;
    let chat = MenuItem::with_id(
        app,
        "chat",
        format!("Start chat with selection ({chat_hotkey})"),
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
    Menu::with_items(
        app,
        &[
            &open,
            &sep()?,
            &capture,
            &chat,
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
    )
}

fn build_tray(app: &AppHandle, hotkey: &str, chat_hotkey: &str) -> tauri::Result<()> {
    let menu = tray_menu(app, hotkey, chat_hotkey)?;
    let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/tray.png"))?;
    TrayIconBuilder::with_id("main")
        .icon(icon)
        .icon_as_template(true)
        .tooltip("atrium")
        .menu(&menu)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => crate::dashboard::show(app),
            "capture" => capture_now(app),
            "chat" => chat_now(app),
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
            "settings" => crate::dashboard::show_at(app, Some(crate::dashboard::SETTINGS_ROUTE)),
            "quit" => app.exit(0),
            _ => {}
        })
        .build(app)?;
    Ok(())
}

/// Takes settings saved in the dashboard: the capture and chat hotkeys are
/// registered again (the old ones come back if a new one is taken), the
/// menu names them, and the next capture or chat uses the rest.
pub fn apply_settings(app: &AppHandle, new: &Settings) -> Result<(), String> {
    let edge = edge(app);
    let old = edge.settings();
    let keys = |s: &Settings| [s.hotkey.clone(), s.chat.hotkey.clone()];
    let (was, now) = (keys(&old), keys(new));
    for k in &now {
        k.parse::<Shortcut>()
            .map_err(|e| format!("{k:?} is not a hotkey Atrium can use: {e}"))?;
    }
    if was != now {
        let shortcuts = app.global_shortcut();
        for k in &was {
            let _ = shortcuts.unregister(k.as_str());
        }
        let mut taken = None;
        for k in &now {
            if let Err(e) = shortcuts.register(k.as_str()) {
                taken = Some(format!("{k} is taken by another app or the system: {e}"));
                break;
            }
        }
        if let Some(e) = taken {
            for k in &now {
                let _ = shortcuts.unregister(k.as_str());
            }
            for k in &was {
                let _ = shortcuts.register(k.as_str());
            }
            return Err(e);
        }
        if let Some(tray) = app.tray_by_id("main") {
            match tray_menu(app, &new.hotkey, &new.chat.hotkey) {
                Ok(menu) => {
                    let _ = tray.set_menu(Some(menu));
                }
                Err(e) => tracing::warn!(error = %e, "cannot rebuild the menu bar menu"),
            }
        }
    }
    edge.set_settings(new.clone());
    Ok(())
}

/// Whether Atrium may read other apps' text (macOS Accessibility). With
/// `ask`, macOS shows its prompt and System Settings opens at the list.
/// None where there is no such permission.
pub fn accessibility(ask: bool) -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        let on = atrium_capture::macos::is_trusted(ask);
        if ask && !on {
            let pane =
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
            if let Err(e) = std::process::Command::new("open").arg(pane).spawn() {
                tracing::warn!(error = %e, "cannot open System Settings");
            }
        }
        Some(on)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = ask;
        None
    }
}

/// The desktop part of setup: the capture flow, tray, hotkey and login item.
pub fn setup(
    app: &mut tauri::App,
    settings: Settings,
    paths: Paths,
    hub: Arc<SharedClient>,
) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "macos")]
    app.set_activation_policy(tauri::ActivationPolicy::Accessory);

    let data_dir = app.path().app_data_dir()?;
    let hotkey = settings.hotkey.clone();
    let chat_hotkey = settings.chat.hotkey.clone();
    let edge = Arc::new(Edge::new(settings, paths, hub, platform())?);
    app.manage(edge.clone());
    app.manage(ChatState::default());
    app.manage(probe::Reports::default());

    let handle = app.handle().clone();
    // Turn Open at login on once; after that the menu item decides.
    let marker = data_dir.join(crate::OPEN_AT_LOGIN_MARKER);
    if !marker.exists() {
        match handle.autolaunch().enable() {
            Ok(()) => {
                let _ = std::fs::write(&marker, b"");
            }
            Err(e) => tracing::warn!(error = %e, "cannot turn on Open at login"),
        }
    } else if handle.autolaunch().is_enabled().unwrap_or(false) {
        // Rewrites a login item from before AUTOSTART_ARG existed.
        let _ = handle.autolaunch().enable();
    }
    if !std::env::args().any(|a| a == AUTOSTART_ARG) {
        crate::dashboard::show(&handle);
    }
    build_tray(&handle, &hotkey, &chat_hotkey)?;
    for hotkey in [&hotkey, &chat_hotkey] {
        if let Err(e) = handle.global_shortcut().register(hotkey.as_str()) {
            tracing::error!(hotkey, error = %e, "cannot register the hotkey");
            flow::notify(
                &handle,
                &format!("Cannot use the hotkey {hotkey}: {e}. Change it in Settings."),
            );
        }
    }

    #[cfg(target_os = "macos")]
    if !atrium_capture::macos::is_trusted(false) {
        // Shows macOS's prompt; captures fall back to the clipboard until allowed.
        atrium_capture::macos::is_trusted(true);
    }

    flow::spawn_flush_loop(handle, edge);
    Ok(())
}
