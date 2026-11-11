//! Hand a task off to an agent in T3 (ADR 0023), from the dashboard's Hand
//! off popup. The app reads the task and its body from the hub, starts a
//! T3 thread (in a new worktree when the task's project has a target),
//! records the thread on the hub so every device can open it, and sets the
//! task to in progress. The agent asks before marking it done.

use std::process::Command;

use atrium_core::api::{HandoffRequest, UpdateTaskRequest};
use atrium_core::model::TaskStatus;
use atrium_edge_client::Settings;
use atrium_edge_client::chat::expand_home;
use atrium_edge_client::handoff::{self, HandoffStarted, StartHandoff, Workspace};
use tauri::{AppHandle, Manager};

use crate::chat::{start_t3, thread_link};
use crate::dashboard::State;

/// Starts the hand-off. Errors before the thread starts are shown in the
/// popup, which stays open; once it has started, later failures come back
/// as a warning.
#[tauri::command(rename_all = "snake_case")]
pub async fn dash_handoff(app: AppHandle, request: StartHandoff) -> Result<HandoffStarted, String> {
    let s = app.state::<State>();
    let settings = Settings::load_or_create(&s.settings)?;
    let model = settings
        .chat
        .model(&request.model)
        .ok_or_else(|| format!("unknown model {:?}", request.model))?
        .clone();
    let client = s
        .hub
        .get()
        .ok_or("Not paired with a hub: pair this device first.")?;
    let (task, body) = tokio::join!(
        client.get_task(&request.task_ref),
        client.task_body(&request.task_ref)
    );
    let task = task.map_err(|e| format!("cannot read the task: {e}"))?;
    let body = body.map_err(|e| format!("cannot read the task's notes: {e}"))?;

    let home = app.path().home_dir().map_err(|e| e.to_string())?;
    let command = expand_home(&settings.chat.t3.command, &home);
    let target = settings.handoff.target(task.project.as_deref());
    let folder = expand_home(target.map_or(&settings.chat.t3.project, |t| &t.path), &home);
    if !std::path::Path::new(&folder).is_dir() {
        return Err(format!(
            "{folder} does not exist: change it in Settings → Capture and keys → Hand off to T3"
        ));
    }
    // Names already in use: the repository's task branches (also from a
    // hand-off the hub never recorded) and the last recorded one.
    let mut taken = match target {
        Some(_) => {
            let f = folder.clone();
            tauri::async_runtime::spawn_blocking(move || task_branches(&f))
                .await
                .unwrap_or_default()
        }
        None => Vec::new(),
    };
    taken.extend(task.thread.as_ref().and_then(|t| t.branch.clone()));
    let taken: Vec<&str> = taken.iter().map(String::as_str).collect();
    let branch = target.map(|_| handoff::branch(&task, &taken));
    let base = target.map(|t| t.base.as_str());
    let worktree = base.zip(branch.as_deref());
    let project = request
        .project_name
        .clone()
        .or_else(|| task.project.clone())
        .unwrap_or_else(|| "no project".into());
    let message = handoff::first_message(
        &task,
        &project,
        Some(&body),
        request.mode,
        &Workspace {
            branch: worktree.map(|(b, br)| (br, b)),
        },
        &request.note,
    );
    let title = handoff::title(&task);
    let args = handoff::t3_start_args(&folder, &model, request.t3_tools, &title, worktree);
    let cmd = command.clone();
    let thread = tauri::async_runtime::spawn_blocking(move || start_t3(&cmd, &args, &message))
        .await
        .map_err(|e| e.to_string())??;
    tracing::info!(
        thread,
        task = request.task_ref,
        model = model.label,
        "task handed off to T3"
    );

    let mut warnings = Vec::new();
    let (cmd, id) = (command.clone(), thread.clone());
    let link = match tauri::async_runtime::spawn_blocking(move || thread_link(&cmd, &id)).await {
        Ok(Ok(link)) => Some(link),
        Ok(Err(e)) => {
            warnings.push(e);
            None
        }
        Err(e) => {
            warnings.push(e.to_string());
            None
        }
    };
    if let Some(link) = &link {
        let record = HandoffRequest {
            thread_id: thread.clone(),
            link: link.clone(),
            model: Some(model.label.clone()),
            branch: branch.clone(),
        };
        match client.handoff_task(&request.task_ref, &record).await {
            Ok(item) => s.dash.show_task(&item),
            Err(e) => warnings.push(format!("the hub did not record the thread: {e}")),
        }
    }
    if task.writable && task.status != Some(TaskStatus::InProgress) {
        let change = UpdateTaskRequest {
            status: Some(TaskStatus::InProgress),
            ..UpdateTaskRequest::default()
        };
        let id = s.dash.update_task(request.task_ref.clone(), change);
        let dash = s.dash.clone();
        tauri::async_runtime::spawn(async move { dash.send(id).await });
    }
    // Brings T3 forward on the project the thread is in.
    if let Err(e) = Command::new(&command).args(["app", &folder]).spawn() {
        tracing::warn!(error = %e, "cannot open T3");
    }
    Ok(HandoffStarted {
        link,
        branch,
        warning: (!warnings.is_empty()).then(|| warnings.join("; ")),
    })
}

/// The repository's local `task/…` branches; none when it can't be read
/// (then `t3` reports a clash).
fn task_branches(folder: &str) -> Vec<String> {
    let out = Command::new("git")
        .args([
            "-C",
            folder,
            "for-each-ref",
            "--format=%(refname:short)",
            "refs/heads/task/",
        ])
        .output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .lines()
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}
