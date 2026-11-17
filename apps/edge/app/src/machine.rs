//! This desktop as a hand-off machine (ADR 0025). Every minute it tells the
//! hub what it can run: the models from `chat.models`, the repositories
//! under `handoff.roots` that are T3 projects, and when someone last used
//! it. It runs the jobs other devices ask of it, and the popup's hand-offs
//! for itself: it reads the task, starts the T3 thread (in a new worktree
//! when it runs in a repository), records the thread on the hub and sets
//! the task in progress.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use atrium_core::api::{
    FinishHandoffJob, HandoffJob, HandoffMachine, HandoffModel, HandoffPlace, HandoffRequest,
    MachineReport, ProjectInfo, UpdateProjectRequest, UpdateTaskRequest,
};
use atrium_core::inbox::InboxHandoffRequest;
use atrium_core::model::TaskStatus;
use atrium_edge_client::Settings;
use atrium_edge_client::chat::expand_home;
use atrium_edge_client::handoff::{
    self, HandoffStarted, HandoffTarget, StartHandoff, StartItemHandoff, Workspace, place_for,
    repo_key,
};
use chrono::{DateTime, Utc};
use tauri::{AppHandle, Manager};
use tokio::sync::Notify;

use crate::chat::{start_t3, thread_shown};
use crate::dashboard::State;

/// How often the machine reports itself and looks for jobs.
const REPORT_EVERY: Duration = Duration::from_secs(60);
/// How often the repositories are looked for again.
const SCAN_EVERY: Duration = Duration::from_secs(600);
/// Input in the last this long counts as someone using the machine.
const ACTIVE_WITHIN: Duration = Duration::from_secs(120);
/// The file in the data dir with this machine's id.
const ID_FILE: &str = "machine-id";

pub struct Runner {
    pub id: String,
    wake: Notify,
    places: Mutex<Option<(Instant, Vec<HandoffPlace>)>>,
    /// When someone last used the machine, as seen at the last report.
    active_at: Mutex<Option<DateTime<Utc>>>,
    /// Projects handed their folder from `handoff.targets` (once a run).
    adopted: Mutex<BTreeSet<String>>,
}

pub fn runner(app: &AppHandle) -> Arc<Runner> {
    app.state::<Arc<Runner>>().inner().clone()
}

/// Git variables that point git at another repository. A git hook (or
/// anything git spawned) sets some of them; inherited, they would make our
/// git calls, and the git that `t3` runs, act on that repository instead of
/// the folder named.
const GIT_REPO_VARS: [&str; 9] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_PREFIX",
    "GIT_CEILING_DIRECTORIES",
    "GIT_NAMESPACE",
];

/// A command that opens no console window on Windows and drops
/// [`GIT_REPO_VARS`].
pub(crate) fn command(program: &str) -> Command {
    let mut c = Command::new(program);
    for var in GIT_REPO_VARS {
        c.env_remove(var);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

/// Makes the runner and starts its loop.
pub fn setup(app: &AppHandle, data_dir: &Path) {
    let runner = Arc::new(Runner {
        id: machine_id(data_dir),
        wake: Notify::new(),
        places: Mutex::new(None),
        active_at: Mutex::new(None),
        adopted: Mutex::new(BTreeSet::new()),
    });
    app.manage(runner.clone());
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            runner.tick(&app).await;
            tokio::select! {
                () = tokio::time::sleep(REPORT_EVERY) => {}
                () = runner.wake.notified() => {}
            }
        }
    });
}

/// This machine's id: made up once, kept in the data dir.
fn machine_id(data_dir: &Path) -> String {
    let path = data_dir.join(ID_FILE);
    if let Ok(id) = std::fs::read_to_string(&path) {
        let id = id.trim();
        if !id.is_empty() {
            return id.to_owned();
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    if let Err(e) = std::fs::write(&path, &id) {
        tracing::warn!(error = %e, "cannot keep the machine id");
    }
    id
}

/// The machine's name as people know it.
fn label() -> String {
    #[cfg(target_os = "macos")]
    if let Ok(o) = command("scutil").args(["--get", "ComputerName"]).output()
        && o.status.success()
    {
        let name = String::from_utf8_lossy(&o.stdout).trim().to_owned();
        if !name.is_empty() {
            return name;
        }
    }
    for var in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(v) = std::env::var(var)
            && !v.trim().is_empty()
        {
            return v.trim().to_owned();
        }
    }
    "this machine".into()
}

/// How long since the last keyboard or mouse input, when the OS says.
#[cfg_attr(windows, allow(unsafe_code))] // two Win32 calls; each block says why it is sound
fn idle() -> Option<Duration> {
    #[cfg(target_os = "macos")]
    {
        let o = command("ioreg")
            .args(["-c", "IOHIDSystem", "-d", "4"])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&o.stdout);
        let line = text.lines().find(|l| l.contains("\"HIDIdleTime\""))?;
        let ns: u64 = line.rsplit('=').next()?.trim().parse().ok()?;
        Some(Duration::from_nanos(ns))
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::GetTickCount;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
        let mut info = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        // SAFETY: `info` is a valid LASTINPUTINFO with its size set.
        if unsafe { GetLastInputInfo(&mut info) } == 0 {
            return None;
        }
        // SAFETY: no arguments.
        let now = unsafe { GetTickCount() };
        Some(Duration::from_millis(u64::from(
            now.wrapping_sub(info.dwTime),
        )))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    None
}

impl Runner {
    /// One round: report to the hub, then run what waits for this machine.
    async fn tick(&self, app: &AppHandle) {
        let s = app.state::<State>();
        let Some(client) = s.hub.get() else {
            return;
        };
        let me = self.current(app).await;
        let report = MachineReport {
            label: me.label.clone(),
            os: me.os.clone(),
            models: me.models.clone(),
            places: me.places.clone(),
            active_at: me.active_at,
        };
        if let Err(e) = client.report_machine(&self.id, &report).await {
            tracing::debug!(error = %e, "cannot report this machine to the hub");
            return;
        }
        self.adopt_targets(app, &me.places).await;
        let jobs = match client.pending_handoffs(&self.id).await {
            Ok(j) => j.jobs,
            Err(e) => {
                tracing::debug!(error = %e, "cannot read hand-off jobs");
                return;
            }
        };
        for job in jobs {
            self.run_job(app, job).await;
        }
    }

    /// The hub announced a job for this machine.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// This machine as it is now: models, repositories, last use.
    pub async fn current(&self, app: &AppHandle) -> HandoffMachine {
        let settings = settings(app);
        let places = self.places(app, &settings).await;
        let now = Utc::now();
        let active = tauri::async_runtime::spawn_blocking(idle)
            .await
            .ok()
            .flatten()
            .filter(|d| *d <= ACTIVE_WITHIN)
            .map(|d| now - chrono::Duration::from_std(d).unwrap_or_default());
        let active_at = {
            let mut last = self.active_at.lock().expect("active_at");
            if active.is_some() {
                *last = active;
            }
            *last
        };
        HandoffMachine {
            id: self.id.clone(),
            label: label(),
            os: std::env::consts::OS.into(),
            models: settings
                .chat
                .models
                .iter()
                .map(|m| HandoffModel {
                    label: m.label.clone(),
                    lite: m.lite_provider.is_some(),
                })
                .collect(),
            places,
            seen_at: now,
            active_at,
            online: true,
        }
    }

    /// The repositories here that are T3 projects, looked for again every
    /// ten minutes.
    async fn places(&self, app: &AppHandle, settings: &Settings) -> Vec<HandoffPlace> {
        if let Some((at, places)) = &*self.places.lock().expect("places")
            && at.elapsed() < SCAN_EVERY
        {
            return places.clone();
        }
        let Ok(home) = app.path().home_dir() else {
            return Vec::new();
        };
        let t3 = expand_home(&settings.chat.t3.command, &home);
        let roots: Vec<String> = settings
            .handoff
            .roots
            .iter()
            .map(|r| expand_home(r, &home))
            .collect();
        let targets: Vec<String> = settings
            .handoff
            .targets
            .iter()
            .map(|t| expand_home(&t.path, &home))
            .collect();
        let places = tauri::async_runtime::spawn_blocking(move || scan(&roots, &targets, &t3))
            .await
            .unwrap_or_default();
        tracing::info!(count = places.len(), "repositories for hand-offs");
        *self.places.lock().expect("places") = Some((Instant::now(), places.clone()));
        places
    }

    /// Projects with a folder in `handoff.targets` and no repository on the
    /// hub get the folder's (the settings before ADR 0025).
    async fn adopt_targets(&self, app: &AppHandle, places: &[HandoffPlace]) {
        let settings = settings(app);
        let s = app.state::<State>();
        let Some(client) = s.hub.get() else {
            return;
        };
        let pending: Vec<&HandoffTarget> = {
            let done = self.adopted.lock().expect("adopted");
            settings
                .handoff
                .targets
                .iter()
                .filter(|t| !done.contains(&t.project))
                .collect()
        };
        if pending.is_empty() {
            return;
        }
        let Ok(projects) = client.projects().await else {
            return;
        };
        let home = app.path().home_dir().unwrap_or_default();
        for t in pending {
            self.adopted
                .lock()
                .expect("adopted")
                .insert(t.project.clone());
            let Some(p) = projects.projects.iter().find(|p| p.id == t.project) else {
                continue;
            };
            if p.repo.is_some() {
                continue;
            }
            let path = expand_home(&t.path, &home);
            let Some(place) = places.iter().find(|x| same_path(&x.path, &path)) else {
                continue;
            };
            let req = UpdateProjectRequest {
                repo: Some(place.repo.clone()),
                base: Some(t.base.clone()),
                ..UpdateProjectRequest::default()
            };
            match client.update_project(&t.project, &req).await {
                Ok(_) => tracing::info!(
                    project = t.project,
                    repo = place.repo,
                    "project repository set from handoff.targets"
                ),
                Err(e) => {
                    tracing::warn!(project = t.project, error = %e, "cannot set the project's repository")
                }
            }
        }
    }

    /// Claims a job, starts it, and tells the hub how it went.
    async fn run_job(&self, app: &AppHandle, job: HandoffJob) {
        let s = app.state::<State>();
        let Some(client) = s.hub.get() else {
            return;
        };
        if let Err(e) = client.claim_handoff(job.id).await {
            tracing::info!(job = job.id, error = %e, "hand-off job taken or gone");
            return;
        }
        tracing::info!(
            job = job.id,
            task = job.task_ref,
            by = job.requested_by,
            "running a hand-off job"
        );
        if let Some(item) = job.item {
            let request = StartItemHandoff {
                item,
                model: job.model.clone(),
                comment: job.note.clone(),
                t3_tools: job.t3_tools,
                machine: Some(self.id.clone()),
            };
            let finish = finished(start_item(app, &request, false).await);
            if let Err(e) = client.finish_handoff(job.id, &finish).await {
                tracing::warn!(job = job.id, error = %e, "cannot report the hand-off job");
            }
            return;
        }
        let request = StartHandoff {
            task_ref: job.task_ref.clone(),
            model: job.model.clone(),
            mode: job.mode,
            note: job.note.clone(),
            t3_tools: job.t3_tools,
            project_name: None,
            machine: Some(self.id.clone()),
            repo: job.repo.clone(),
        };
        let finish = finished(start(app, &request, false).await);
        if let Err(e) = client.finish_handoff(job.id, &finish).await {
            tracing::warn!(job = job.id, error = %e, "cannot report the hand-off job");
        }
    }
}

/// How a job went, for the hub: the thread, or why there is none.
fn finished(r: Result<(HandoffStarted, Option<HandoffRequest>), String>) -> FinishHandoffJob {
    match r {
        Ok((started, Some(thread))) => FinishHandoffJob {
            thread: Some(thread),
            error: None,
            warning: started.warning,
        },
        Ok((started, None)) => FinishHandoffJob {
            error: Some(
                started
                    .warning
                    .unwrap_or_else(|| "t3 started the thread but gave no link for it".into()),
            ),
            ..FinishHandoffJob::default()
        },
        Err(e) => FinishHandoffJob {
            error: Some(e),
            ..FinishHandoffJob::default()
        },
    }
}

/// Hands an inbox item off here (ADR 0030): a T3 thread in No project
/// with the item and the user's comment, recorded on the hub (unless
/// `record` is false: a job records it when it finishes). The item leaves
/// the Inbox.
pub async fn start_item(
    app: &AppHandle,
    request: &StartItemHandoff,
    record: bool,
) -> Result<(HandoffStarted, Option<HandoffRequest>), String> {
    let s = app.state::<State>();
    let settings = Settings::load_or_create(&s.settings)?;
    let model = settings
        .chat
        .model(&request.model)
        .ok_or_else(|| format!("{} has no model {:?}", label(), request.model))?
        .clone();
    let client = s
        .hub
        .get()
        .ok_or("Not paired with a hub: pair this device first.")?;
    let item = client
        .inbox_item(request.item)
        .await
        .map_err(|e| format!("cannot read the item: {e}"))?;
    let home = app.path().home_dir().map_err(|e| e.to_string())?;
    let command_path = expand_home(&settings.chat.t3.command, &home);
    let folder = expand_home(&settings.handoff.no_project, &home);
    if !Path::new(&folder).is_dir() {
        return Err(format!(
            "{folder} does not exist on {}: change it in Settings → Capture and keys → Hand off to T3",
            label()
        ));
    }
    let message = handoff::item_message(&item, &request.comment);
    let title = handoff::item_title(&item);
    let t3_default = settings.chat.is_t3_default(&model, request.t3_tools);
    let args = handoff::t3_start_args(&folder, &model, request.t3_tools, t3_default, &title, None);
    let cmd = command_path.clone();
    let thread = tauri::async_runtime::spawn_blocking(move || start_t3(&cmd, &args, &message))
        .await
        .map_err(|e| e.to_string())??;
    tracing::info!(thread, item = %request.item, model = model.label, "inbox item handed off to T3");

    let mut warnings = Vec::new();
    let (cmd, id) = (command_path, thread.clone());
    let link = match tauri::async_runtime::spawn_blocking(move || {
        std::thread::sleep(Duration::from_secs(2));
        thread_shown(&cmd, &id)
    })
    .await
    {
        Ok(Ok(shown)) => Some(shown.link),
        Ok(Err(e)) => {
            warnings.push(e);
            None
        }
        Err(e) => {
            warnings.push(e.to_string());
            None
        }
    };
    let recorded = link.as_ref().map(|link| HandoffRequest {
        thread_id: thread.clone(),
        link: link.clone(),
        model: Some(model.label.clone()),
        branch: None,
        machine: Some(label()),
    });
    if record {
        let req = InboxHandoffRequest {
            comment: request.comment.clone(),
            thread_id: Some(thread.clone()),
            link: link.clone(),
            machine: Some(label()),
            model: Some(model.label.clone()),
        };
        match client.handoff_item(request.item, &req).await {
            Ok(_) => s.dash.handed_off(request.item).await,
            Err(e) => warnings.push(format!("the hub did not record the hand-off: {e}")),
        }
    }
    Ok((
        HandoffStarted {
            link,
            job: None,
            machine: None,
            branch: None,
            warning: (!warnings.is_empty()).then(|| warnings.join("; ")),
        },
        recorded,
    ))
}

fn settings(app: &AppHandle) -> Settings {
    let s = app.state::<State>();
    Settings::load_or_create(&s.settings).unwrap_or_default()
}

fn same_path(a: &str, b: &str) -> bool {
    let norm = |p: &str| {
        let p = p.replace('\\', "/");
        let p = p.trim_end_matches('/').to_owned();
        if cfg!(windows) {
            p.to_ascii_lowercase()
        } else {
            p
        }
    };
    norm(a) == norm(b)
}

/// The git repositories one and two levels under `roots`, and `extra`
/// folders, that are T3 projects; one place per remote. Blocking.
fn scan(roots: &[String], extra: &[String], t3: &str) -> Vec<HandoffPlace> {
    let mut folders: Vec<PathBuf> = extra.iter().map(PathBuf::from).collect();
    let children = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .map(|r| {
                r.filter_map(Result::ok)
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .filter(|p| {
                        !p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with('.'))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    for root in roots {
        let root = Path::new(root);
        for child in children(root) {
            if child.join(".git").exists() {
                folders.push(child);
            } else {
                folders.extend(
                    children(&child)
                        .into_iter()
                        .filter(|g| g.join(".git").exists()),
                );
            }
        }
    }
    let mut seen = BTreeSet::new();
    let mut places = Vec::new();
    for folder in folders {
        let mut path = folder.display().to_string();
        if cfg!(windows) {
            path = path.replace('/', "\\");
        }
        if !seen.insert(path.clone()) || !folder.join(".git").exists() {
            continue;
        }
        let repos = remotes(&path);
        if repos.is_empty() || !is_t3_project(t3, &path) {
            continue;
        }
        places.extend(repos.into_iter().map(|repo| HandoffPlace {
            repo,
            path: path.clone(),
        }));
    }
    places
}

/// The repository keys of a folder's remotes.
fn remotes(folder: &str) -> BTreeSet<String> {
    let Ok(o) = command("git").args(["-C", folder, "remote", "-v"]).output() else {
        return BTreeSet::new();
    };
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter_map(|l| l.split_whitespace().nth(1))
        .filter_map(repo_key)
        .collect()
}

/// Whether T3 knows the folder as a project (`t3 thread list` answers).
fn is_t3_project(t3: &str, folder: &str) -> bool {
    command(t3)
        .args(["thread", "list", "--project", folder, "--json"])
        .stdin(std::process::Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success())
}

/// The popup's hand-off on this machine.
pub async fn start_here(app: &AppHandle, request: &StartHandoff) -> Result<HandoffStarted, String> {
    start(app, request, true).await.map(|(s, _)| s)
}

/// Starts a hand-off here: reads the task, starts the T3 thread, records it
/// on the hub (unless `record` is false: a job records it when it
/// finishes) and sets the task in progress. Answers what to show and the
/// thread as recorded.
async fn start(
    app: &AppHandle,
    request: &StartHandoff,
    record: bool,
) -> Result<(HandoffStarted, Option<HandoffRequest>), String> {
    let s = app.state::<State>();
    let settings = Settings::load_or_create(&s.settings)?;
    let model = settings
        .chat
        .model(&request.model)
        .ok_or_else(|| format!("{} has no model {:?}", label(), request.model))?
        .clone();
    let client = s
        .hub
        .get()
        .ok_or("Not paired with a hub: pair this device first.")?;
    let (task, body, projects) = tokio::join!(
        client.get_task(&request.task_ref),
        client.task_body(&request.task_ref),
        client.projects()
    );
    let task = task.map_err(|e| format!("cannot read the task: {e}"))?;
    let body = body.map_err(|e| format!("cannot read the task's notes: {e}"))?;
    let project: Option<ProjectInfo> = projects.ok().and_then(|p| {
        p.projects
            .into_iter()
            .find(|x| Some(&x.id) == task.project.as_ref())
    });

    let home = app.path().home_dir().map_err(|e| e.to_string())?;
    let command_path = expand_home(&settings.chat.t3.command, &home);
    let runner = runner(app);
    // Where: the repository's folder here (a `handoff.targets` folder for
    // the task's project wins), or No project.
    let place = match &request.repo {
        Some(repo) => {
            let places = runner.places(app, &settings).await;
            let target = settings.handoff.target(task.project.as_deref());
            let folder = target
                .map(|t| expand_home(&t.path, &home))
                .filter(|p| {
                    places
                        .iter()
                        .any(|x| &x.repo == repo && same_path(&x.path, p))
                })
                .or_else(|| place_for(&places, repo).map(|x| x.path.clone()))
                .ok_or_else(|| format!("{} has no T3 project for {repo}", label()))?;
            let base = project
                .as_ref()
                .and_then(|p| p.repo.as_ref())
                .filter(|r| &r.repo == repo)
                .map(|r| r.base.clone())
                .or_else(|| target.map(|t| t.base.clone()))
                .unwrap_or_else(|| "main".into());
            let f = folder.clone();
            let base = tauri::async_runtime::spawn_blocking(move || local_base(&f, &base))
                .await
                .map_err(|e| e.to_string())?;
            Some((folder, base))
        }
        None => None,
    };
    let folder = place.as_ref().map_or_else(
        || expand_home(&settings.handoff.no_project, &home),
        |(f, _)| f.clone(),
    );
    if !Path::new(&folder).is_dir() {
        return Err(format!(
            "{folder} does not exist on {}: change it in Settings → Capture and keys → Hand off to T3",
            label()
        ));
    }
    // Names already in use: the repository's task branches (also from a
    // hand-off the hub never recorded) and the last recorded one.
    let mut taken = match &place {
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
    let branch = place.as_ref().map(|_| handoff::branch(&task, &taken));
    let worktree = place
        .as_ref()
        .map(|(_, b)| b.as_str())
        .zip(branch.as_deref());
    let project_name = request
        .project_name
        .clone()
        .or_else(|| project.as_ref().map(|p| p.name.clone()))
        .or_else(|| task.project.clone())
        .unwrap_or_else(|| "no project".into());
    let message = handoff::first_message(
        &task,
        &project_name,
        Some(&body),
        request.mode,
        &Workspace {
            branch: worktree.map(|(b, br)| (br, b)),
        },
        &request.note,
    );
    let title = handoff::title(&task);
    // T3's default model starts without naming it, so the effort set in T3
    // applies; the check below catches a T3 default that is another model.
    let t3_default = settings.chat.is_t3_default(&model, request.t3_tools);
    let args = handoff::t3_start_args(
        &folder,
        &model,
        request.t3_tools,
        t3_default,
        &title,
        worktree,
    );
    let cmd = command_path.clone();
    let thread = tauri::async_runtime::spawn_blocking(move || start_t3(&cmd, &args, &message))
        .await
        .map_err(|e| e.to_string())??;
    tracing::info!(
        thread,
        task = request.task_ref,
        model = model.label,
        t3_default,
        "task handed off to T3"
    );

    let mut warnings = Vec::new();
    let (cmd, id) = (command_path.clone(), thread.clone());
    let mut recorded_model = model.label.clone();
    let link = match tauri::async_runtime::spawn_blocking(move || {
        // T3 prepares the workspace right after it answers.
        std::thread::sleep(Duration::from_secs(2));
        thread_shown(&cmd, &id)
    })
    .await
    {
        Ok(Ok(shown)) => {
            if shown.status.as_deref() == Some("failed") {
                warnings.push(format!(
                    "T3 could not prepare the thread on {} (open it to see why)",
                    label()
                ));
            }
            if t3_default
                && let (Some(provider), Some(slug)) = (&shown.provider, &shown.model)
                && (provider != &model.provider || slug != &model.model)
            {
                warnings.push(format!(
                    "T3's default model on {} is {provider}/{slug}, not {}, so the thread runs on it: change T3's default model, or chat.t3.default_model in edge.yaml",
                    label(),
                    model.label
                ));
                recorded_model = slug.clone();
            }
            Some(shown.link)
        }
        Ok(Err(e)) => {
            warnings.push(e);
            None
        }
        Err(e) => {
            warnings.push(e.to_string());
            None
        }
    };
    let recorded = link.as_ref().map(|link| HandoffRequest {
        thread_id: thread.clone(),
        link: link.clone(),
        model: Some(recorded_model),
        branch: branch.clone(),
        machine: Some(label()),
    });
    if record && let Some(r) = &recorded {
        match client.handoff_task(&request.task_ref, r).await {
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
    Ok((
        HandoffStarted {
            link,
            job: None,
            machine: None,
            branch,
            warning: (!warnings.is_empty()).then(|| warnings.join("; ")),
        },
        recorded,
    ))
}

/// `base` as this repository has it: the branch itself, else
/// `origin/<base>` (a clone made on another branch has no local `main`).
/// Blocking.
fn local_base(folder: &str, base: &str) -> String {
    let has = |r: &str| {
        command("git")
            .args(["-C", folder, "rev-parse", "--verify", "--quiet"])
            .arg(format!("{r}^{{commit}}"))
            .stdin(std::process::Stdio::null())
            .output()
            .is_ok_and(|o| o.status.success())
    };
    let remote = format!("origin/{base}");
    if !has(base) && has(&remote) {
        remote
    } else {
        base.to_owned()
    }
}

/// The repository's local `task/…` branches; none when it can't be read
/// (then `t3` reports a clash).
fn task_branches(folder: &str) -> Vec<String> {
    let out = command("git")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_compare_without_trailing_slashes() {
        assert!(same_path("/a/b/", "/a/b"));
        assert!(!same_path("/a/b", "/a/c"));
    }

    #[test]
    fn commands_drop_the_git_variables_a_hook_sets() {
        let c = command("git");
        let removed: Vec<_> = c
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        for var in GIT_REPO_VARS {
            assert!(removed.iter().any(|r| r == var), "{var} is kept");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_base_branch_falls_back_to_origin() {
        let dir = std::env::temp_dir().join(format!("atrium-base-{}", uuid::Uuid::new_v4()));
        let run = |d: &Path, args: &[&str]| {
            command("git").args(args).current_dir(d).output().unwrap();
        };
        let (origin, clone) = (dir.join("origin"), dir.join("clone"));
        std::fs::create_dir_all(&origin).unwrap();
        run(&origin, &["init", "-q", "-b", "main"]);
        run(
            &origin,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@e",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
        );
        run(&origin, &["branch", "other"]);
        run(
            &dir,
            &["clone", "-q", "--branch", "other", "origin", "clone"],
        );
        let c = clone.display().to_string();
        assert_eq!(local_base(&c, "other"), "other");
        assert_eq!(local_base(&c, "main"), "origin/main");
        assert_eq!(local_base(&c, "nope"), "nope");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn finds_repositories_two_levels_down_that_t3_knows() {
        let dir = std::env::temp_dir().join(format!("atrium-scan-{}", uuid::Uuid::new_v4()));
        let git = |p: &Path, remote: &str| {
            std::fs::create_dir_all(p).unwrap();
            command("git")
                .args(["init", "-q"])
                .current_dir(p)
                .status()
                .unwrap();
            command("git")
                .args(["remote", "add", "origin", remote])
                .current_dir(p)
                .status()
                .unwrap();
        };
        git(&dir.join("garden"), "git@github.com:me/Garden.git");
        git(&dir.join("work/tool"), "https://github.com/me/tool");
        git(&dir.join("unknown"), "https://github.com/me/unknown");
        std::fs::create_dir_all(dir.join("plain")).unwrap();
        // A stand-in t3 that knows every folder but `unknown`.
        let t3 = dir.join("t3");
        std::fs::write(
            &t3,
            "#!/bin/sh\ncase \"$4\" in *unknown) exit 1;; esac\necho '[]'\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&t3, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut got = scan(&[dir.display().to_string()], &[], &t3.display().to_string());
        got.sort_by(|a, b| a.repo.cmp(&b.repo));
        let repos: Vec<&str> = got.iter().map(|p| p.repo.as_str()).collect();
        assert_eq!(repos, ["github.com/me/garden", "github.com/me/tool"]);
        assert!(got[1].path.ends_with("work/tool"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
