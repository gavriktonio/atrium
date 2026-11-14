//! Work mail from Apple Mail (M8, ADR 0033), desktop only: starts the
//! watcher (`atrium_edge_client::workmail`) and answers the Settings
//! screen: what it is doing, which Mail accounts there are, and Full Disk
//! Access.

use std::path::PathBuf;
use std::sync::Arc;

use atrium_edge_client::SharedClient;
use atrium_edge_client::applemail::{self, MailAccount};
use atrium_edge_client::workmail::{SharedStatus, WorkMailStatus};
use serde::Serialize;
use tauri::{AppHandle, Manager};

/// The watcher's status, kept for the Settings command.
pub struct State {
    status: SharedStatus,
    home: PathBuf,
}

/// Starts the watcher; it does nothing until Settings turns it on.
pub fn setup(app: &AppHandle, hub: Arc<SharedClient>, settings: PathBuf, data_dir: PathBuf) {
    let Ok(home) = app.path().home_dir() else {
        return;
    };
    let status = SharedStatus::default();
    app.manage(State {
        status: status.clone(),
        home: home.clone(),
    });
    tauri::async_runtime::spawn(atrium_edge_client::workmail::run(
        hub, settings, data_dir, home, status,
    ));
}

#[derive(Serialize)]
pub struct WorkMailInfo {
    pub status: WorkMailStatus,
    /// Whether the app may read Apple Mail's store (Full Disk Access).
    pub access: bool,
    /// Mail's accounts, once it may read them.
    pub accounts: Vec<MailAccount>,
}

#[tauri::command(rename_all = "snake_case")]
pub fn dash_work_mail(app: AppHandle) -> Result<WorkMailInfo, String> {
    let s = app.state::<State>();
    let status = s.status.lock().map_err(|e| e.to_string())?.clone();
    let (access, accounts) = match applemail::store_dir(&s.home) {
        Ok(dir) => (
            true,
            applemail::accounts(&s.home, &dir)
                .unwrap_or_default()
                .into_iter()
                .filter(|a| a.kind != "local")
                .collect(),
        ),
        Err(_) => (false, Vec::new()),
    };
    Ok(WorkMailInfo {
        status,
        access,
        accounts,
    })
}

/// Opens System Settings at Full Disk Access; macOS has no prompt for it.
#[tauri::command(rename_all = "snake_case")]
pub fn dash_full_disk_access() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    std::process::Command::new("open")
        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles")
        .spawn()
        .map_err(|e| format!("cannot open System Settings: {e}"))?;
    Ok(())
}
