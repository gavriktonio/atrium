//! Hand a task off to an agent in T3 (ADR 0023, 0025), from the dashboard's
//! Hand off popup, on any device. The popup picks a machine (an Atrium app
//! with T3, listed on the hub) and where on it the agent works. On that
//! machine itself the app starts the thread at once; for another one it
//! asks the hub, and that machine's app starts it ([`crate::machine`]).
//! Either way the thread is recorded on the hub, so every device can open
//! it, and the task is set in progress. The agent asks before marking it
//! done.

use std::collections::BTreeMap;

use atrium_core::api::{
    HandoffJob, HandoffJobRequest, HandoffMachine, ProjectRepo, UpdateProjectRequest,
};
use atrium_edge_client::handoff::{HandoffStarted, StartHandoff, StartItemHandoff};
use serde::Serialize;
use tauri::{AppHandle, Manager};

use crate::dashboard::State;

/// What the popup offers: the machines, and which one this is.
#[derive(Debug, Serialize)]
pub struct Machines {
    /// This machine's id, on a desktop.
    pub this: Option<String>,
    /// Online ones first, then by when they were last used; this machine
    /// as it is now.
    pub machines: Vec<HandoffMachine>,
    /// The repository of the task's project, from the hub.
    pub repo: Option<ProjectRepo>,
    /// Every project's repository, by project id.
    pub repos: BTreeMap<String, ProjectRepo>,
    /// Why the hub's list is missing (offline, an older hub).
    pub error: Option<String>,
}

/// The machines a task can be handed off to, and its project's repository.
#[tauri::command]
pub async fn dash_handoff_machines(app: AppHandle, project: Option<String>) -> Machines {
    let s = app.state::<State>();
    let (listed, repos) = match s.hub.get() {
        Some(c) => {
            let (m, p) = tokio::join!(c.handoff_machines(), c.projects());
            let repos: BTreeMap<String, ProjectRepo> = p
                .map(|p| {
                    p.projects
                        .into_iter()
                        .filter_map(|x| x.repo.map(|r| (x.id, r)))
                        .collect()
                })
                .unwrap_or_default();
            (m.map(|r| r.machines), repos)
        }
        None => (Ok(Vec::new()), BTreeMap::new()),
    };
    let repo = project.and_then(|p| repos.get(&p).cloned());
    let (mut machines, error) = match listed {
        Ok(m) => (m, None),
        Err(e) => (Vec::new(), Some(e.to_string())),
    };
    #[cfg(desktop)]
    let this = {
        let runner = crate::machine::runner(&app);
        let me = runner.current(&app).await;
        machines.retain(|m| m.id != me.id);
        machines.insert(0, me);
        Some(runner.id.clone())
    };
    #[cfg(mobile)]
    let this = None;
    Machines {
        this,
        machines,
        repo,
        repos,
        error,
    }
}

/// Sets the repository a project's hand-offs run in, on the hub (`""`
/// clears it).
#[tauri::command]
pub async fn dash_set_project_repo(
    app: AppHandle,
    project: String,
    repo: String,
    base: Option<String>,
) -> Result<(), String> {
    let s = app.state::<State>();
    let client = s.hub.get().ok_or("Not paired with a hub.")?;
    let req = UpdateProjectRequest {
        repo: Some(repo),
        base,
        ..UpdateProjectRequest::default()
    };
    client
        .update_project(&project, &req)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Starts the hand-off here, or asks the hub for another machine. Errors
/// before the thread starts are shown in the popup, which stays open.
#[tauri::command(rename_all = "snake_case")]
pub async fn dash_handoff(app: AppHandle, request: StartHandoff) -> Result<HandoffStarted, String> {
    #[cfg(desktop)]
    {
        let runner = crate::machine::runner(&app);
        if request.machine.as_ref().is_none_or(|m| *m == runner.id) {
            return crate::machine::start_here(&app, &request).await;
        }
    }
    let machine = request
        .machine
        .clone()
        .ok_or("Choose a machine to start it on.")?;
    let s = app.state::<State>();
    let client = s
        .hub
        .get()
        .ok_or("Not paired with a hub: pair this device first.")?;
    let job = client
        .request_handoff(
            &request.task_ref,
            &HandoffJobRequest {
                machine,
                model: request.model.clone(),
                mode: request.mode,
                note: request.note.clone(),
                repo: request.repo.clone(),
                t3_tools: request.t3_tools,
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok(HandoffStarted {
        link: None,
        job: Some(job.id),
        machine: Some(job.machine_label),
        branch: None,
        warning: None,
    })
}

/// Hands an inbox item off (ADR 0030): here, or by asking the hub for
/// another machine. The item leaves the Inbox once the thread has started.
#[tauri::command(rename_all = "snake_case")]
pub async fn dash_handoff_item(
    app: AppHandle,
    request: StartItemHandoff,
) -> Result<HandoffStarted, String> {
    #[cfg(desktop)]
    {
        let runner = crate::machine::runner(&app);
        if request.machine.as_ref().is_none_or(|m| *m == runner.id) {
            return crate::machine::start_item(&app, &request, true)
                .await
                .map(|(s, _)| s);
        }
    }
    let machine = request
        .machine
        .clone()
        .ok_or("Choose a machine to start it on.")?;
    let s = app.state::<State>();
    let client = s
        .hub
        .get()
        .ok_or("Not paired with a hub: pair this device first.")?;
    let job = client
        .request_item_handoff(
            request.item,
            &HandoffJobRequest {
                machine,
                model: request.model.clone(),
                mode: Default::default(),
                note: request.comment.clone(),
                repo: None,
                t3_tools: request.t3_tools,
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok(HandoffStarted {
        link: None,
        job: Some(job.id),
        machine: Some(job.machine_label),
        branch: None,
        warning: None,
    })
}

/// One job, for the toast once the other machine has answered.
#[tauri::command]
pub async fn dash_handoff_job(app: AppHandle, id: i64) -> Result<HandoffJob, String> {
    let s = app.state::<State>();
    let client = s.hub.get().ok_or("Not paired with a hub.")?;
    client.handoff_job(id).await.map_err(|e| e.to_string())
}
