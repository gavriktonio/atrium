//! The dashboard in a browser, for development: serves `apps/edge/ui` and
//! answers the UI's Tauri commands with the real [`Dashboard`] over HTTP,
//! so the screens can be clicked through (or scripted) at any width
//! without building the app. Against the fake hub:
//!
//! ```sh
//! python3 apps/edge/dev/fake_hub.py &
//! cargo run -p atrium-edge-client --example browser -- http://127.0.0.1:7411 dev
//! open http://127.0.0.1:7420/app.html
//! ```
//!
//! A small script (`/__shim.js`, injected into `app.html`) stands in for
//! `window.__TAURI__`: `invoke` posts to `/__invoke/<command>` and `listen`
//! reads `/__events`. Pairing and opening links are not available here.
//! The cache, queue and preferences go to a temporary folder unless
//! `ATRIUM_BROWSER_DATA` names one.

use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use atrium_edge_client::views::ViewKey;
use atrium_edge_client::{
    Connection, Dashboard, FilePrefs, HubClient, PrefsStore, Settings, Settled, SharedClient, Sink,
    Store, WriteQueue,
};
use axum::Router;
use axum::extract::{Path as UrlPath, State};
use axum::http::{StatusCode, Uri, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::stream::{self, Stream};
use serde_json::{Value, json};
use tokio::sync::broadcast;
use uuid::Uuid;

const SHIM: &str = r#"// Stands in for Tauri in a browser (apps/edge/client/examples/browser.rs).
(() => {
  const subs = new Map();
  const es = new EventSource("/__events");
  es.onmessage = (m) => {
    const { event, payload } = JSON.parse(m.data);
    for (const fn of subs.get(event) ?? []) fn({ payload });
  };
  window.__TAURI__ = {
    core: {
      invoke: async (cmd, args) => {
        const r = await fetch(`/__invoke/${cmd}`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(args ?? {}) });
        const body = await r.json();
        if (!r.ok) throw body;
        return body;
      },
    },
    event: {
      listen: async (event, fn) => {
        if (!subs.has(event)) subs.set(event, new Set());
        subs.get(event).add(fn);
        return () => subs.get(event).delete(fn);
      },
    },
  };
})();
"#;

struct App {
    dash: Arc<Dashboard>,
    hub: Arc<SharedClient>,
    prefs: FilePrefs,
    /// `edge.yaml` for the Settings screen; nothing captures here.
    settings: PathBuf,
    events: broadcast::Sender<String>,
    ui: PathBuf,
}

struct Events(broadcast::Sender<String>);

impl Events {
    fn send(&self, event: &str, payload: impl serde::Serialize) {
        let _ = self
            .0
            .send(json!({ "event": event, "payload": payload }).to_string());
    }
}

impl Sink for Events {
    fn views_changed(&self, keys: &[ViewKey]) {
        let names: Vec<String> = keys.iter().map(ViewKey::name).collect();
        self.send("views:changed", names);
    }
    fn write_settled(&self, settled: &Settled) {
        self.send("write:settled", settled);
    }
    fn connection_changed(&self, connection: &Connection) {
        self.send("connection:changed", connection);
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .try_init();
    let mut args = std::env::args().skip(1);
    let hub_url = args
        .next()
        .unwrap_or_else(|| "http://127.0.0.1:7411".into());
    let token = args.next().unwrap_or_else(|| "dev".into());
    let port: u16 = std::env::var("ATRIUM_BROWSER_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(7420);
    let data = match std::env::var("ATRIUM_BROWSER_DATA") {
        Ok(d) => PathBuf::from(d),
        Err(_) => std::env::temp_dir().join(format!("atrium-browser-{}", std::process::id())),
    };
    let (tx, _) = broadcast::channel(256);
    let client = HubClient::new(&hub_url, &token, Duration::from_secs(20));
    let hub = Arc::new(SharedClient::new(Some(hub_url.clone()), Some(client)));
    let dash = Arc::new(Dashboard::new(
        hub.clone(),
        Store::open(&data.join("cache"))?,
        WriteQueue::open(&data.join("queue"))?,
        "browser",
        Arc::new(Events(tx.clone())),
    ));
    tokio::spawn(dash.clone().run_live());
    let ui = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ui");
    let app = Arc::new(App {
        dash,
        hub,
        prefs: FilePrefs::new(data.join("prefs.json")),
        settings: data.join("edge.yaml"),
        events: tx,
        ui,
    });
    let router = Router::new()
        .route(
            "/__shim.js",
            get(|| async { ([(header::CONTENT_TYPE, "text/javascript")], SHIM) }),
        )
        .route("/__events", get(events))
        .route("/__invoke/{cmd}", post(invoke))
        .fallback(file)
        .with_state(app);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    println!(
        "dashboard on http://127.0.0.1:{port}/app.html (hub {hub_url}, data in {})",
        data.display()
    );
    axum::serve(listener, router).await?;
    Ok(())
}

async fn events(State(app): State<Arc<App>>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = app.events.subscribe();
    let s = stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(m) => return Some((Ok(Event::default().data(m)), rx)),
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    Sse::new(s).keep_alive(KeepAlive::default())
}

async fn file(State(app): State<Arc<App>>, uri: Uri) -> Response {
    let rel = uri.path().trim_start_matches('/');
    let rel = if rel.is_empty() { "app.html" } else { rel };
    if rel.split('/').any(|p| p == ".." || p.is_empty()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(mut body) = std::fs::read(app.ui.join(rel)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let kind = match rel.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript",
        Some("css") => "text/css",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        _ => "application/octet-stream",
    };
    if rel == "app.html" {
        let html = String::from_utf8_lossy(&body).replacen(
            "<script type=\"module\"",
            "<script src=\"/__shim.js\"></script>\n    <script type=\"module\"",
            1,
        );
        body = html.into_bytes();
    }
    (
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

fn arg<T: serde::de::DeserializeOwned>(args: &Value, name: &str) -> Result<T, String> {
    serde_json::from_value(args.get(name).cloned().unwrap_or(Value::Null))
        .map_err(|e| format!("{name}: {e}"))
}

async fn invoke(
    State(app): State<Arc<App>>,
    UrlPath(cmd): UrlPath<String>,
    axum::Json(args): axum::Json<Value>,
) -> Response {
    match run(&app, &cmd, &args).await {
        Ok(v) => axum::Json(v).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, axum::Json(Value::String(e))).into_response(),
    }
}

/// Starts sending a begun write, at once or after `hold_ms`.
fn send(app: &App, id: Uuid, hold_ms: Option<u64>) -> Value {
    let dash = app.dash.clone();
    match hold_ms {
        Some(ms) => {
            dash.hold(id);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                if dash.release(id) {
                    dash.send(id).await;
                }
            });
        }
        None => {
            tokio::spawn(async move { dash.send(id).await });
        }
    }
    json!(id)
}

async fn run(app: &App, cmd: &str, a: &Value) -> Result<Value, String> {
    let key = || {
        let name: String = arg(a, "view")?;
        ViewKey::parse(&name).ok_or_else(|| format!("unknown view {name:?}"))
    };
    let d = &app.dash;
    let hold: Option<u64> = arg(a, "hold_ms")?;
    Ok(match cmd {
        "dash_view" => {
            let k = key()?;
            let v = d.view(&k);
            let dash = d.clone();
            tokio::spawn(async move {
                let _ = dash.refresh(&k).await;
            });
            json!(v)
        }
        "dash_peek" => json!(d.view(&key()?)),
        "dash_refresh" => {
            let k = key()?;
            d.refresh(&k).await?;
            json!(d.view(&k))
        }
        "dash_update_task" => {
            let id = d.update_task(arg(a, "task_ref")?, arg(a, "change")?);
            send(app, id, None)
        }
        "dash_create_task" => {
            let id = d.create_task(arg(a, "request")?);
            send(app, id, None)
        }
        "dash_delete_task" => {
            let id = d.delete_task(arg(a, "task_ref")?);
            send(app, id, hold)
        }
        "dash_cancel" => json!(d.cancel(arg(a, "id")?)),
        "dash_create_meeting" => {
            let id = d.create_meeting(arg(a, "request")?);
            send(app, id, None)
        }
        "dash_update_meeting" => {
            let id = d.update_meeting(arg(a, "meeting_ref")?, arg(a, "change")?);
            send(app, id, None)
        }
        "dash_delete_meeting" => {
            let id = d.delete_meeting(arg(a, "meeting_ref")?);
            send(app, id, None)
        }
        "dash_accept" => {
            let id = d.accept(arg(a, "item")?, arg(a, "action")?);
            send(app, id, hold)
        }
        "dash_dismiss" => {
            let id = d.dismiss(arg(a, "item")?);
            send(app, id, hold)
        }
        "dash_snooze" => {
            let id = d.snooze(arg(a, "item")?, arg(a, "until")?);
            send(app, id, hold)
        }
        "dash_skipped" => {
            let c = app.hub.get().ok_or("not paired")?;
            let q = atrium_core::inbox::SkippedQuery {
                days: arg(a, "days")?,
                limit: None,
            };
            json!(c.skipped(&q).await.map_err(|e| e.to_string())?)
        }
        "dash_promote" => {
            let c = app.hub.get().ok_or("not paired")?;
            let item = c
                .promote_skipped(arg(a, "id")?)
                .await
                .map_err(|e| e.to_string())?;
            d.refresh_inbox().await;
            json!(item)
        }
        "dash_note_step" => {
            let c = app.hub.get().ok_or("not paired")?;
            let id: Uuid = arg(a, "item")?;
            let step: String = arg(a, "step")?;
            let r = if step == "push" {
                c.push_note(id).await
            } else {
                c.process_note(id).await
            };
            json!(r.map_err(|e| e.to_string())?)
        }
        "dash_handoff_item" => {
            let c = app.hub.get().ok_or("not paired")?;
            let r: atrium_edge_client::handoff::StartItemHandoff = arg(a, "request")?;
            let job = c
                .request_item_handoff(
                    r.item,
                    &atrium_core::api::HandoffJobRequest {
                        machine: r.machine.ok_or("choose a machine")?,
                        model: r.model,
                        mode: Default::default(),
                        note: r.comment,
                        repo: None,
                        t3_tools: r.t3_tools,
                    },
                )
                .await
                .map_err(|e| e.to_string())?;
            json!({ "job": job.id, "machine": job.machine_label })
        }
        "dash_quick_add" => {
            let text: String = arg(a, "text")?;
            let id = d.quick_add(&text, "Atrium (browser)");
            send(app, id, None)
        }
        "dash_connection" => json!(d.connection()),
        "dash_task_details" => {
            let r: String = arg(a, "task_ref")?;
            json!(d.task_details(&r).await)
        }
        "dash_form_options" => match app.hub.get() {
            Some(c) => c
                .form_options()
                .await
                .map(|o| json!(o))
                .unwrap_or(Value::Null),
            None => Value::Null,
        },
        "dash_info" => {
            json!({ "os": "browser", "version": env!("CARGO_PKG_VERSION"), "hotkey": null })
        }
        "dash_prefs" => json!(app.prefs.load()),
        "dash_archive_project" => {
            let id = d.archive_project(arg(a, "project")?, arg(a, "archived")?);
            send(app, id, None)
        }
        "dash_save_prefs" => {
            let saved = app
                .prefs
                .save(arg(a, "prefs")?)
                .map_err(|e| e.to_string())?;
            Events(app.events.clone()).send("prefs:changed", &saved);
            json!(saved)
        }
        "dash_settings" => {
            let s = Settings::load_or_create(&app.settings)?;
            json!({ "settings": s, "file": app.settings.display().to_string(), "accessibility": null, "capture": true })
        }
        "dash_save_settings" => {
            let s: Settings = arg(a, "settings")?;
            s.save(&app.settings)?;
            json!({ "settings": s, "file": app.settings.display().to_string(), "accessibility": null, "capture": true })
        }
        "dash_accessibility" => Value::Null,
        "dash_open_url" => {
            let url: String = arg(a, "url")?;
            tracing::info!(url, "would open");
            Value::Null
        }
        "dash_pair" => return Err("pairing is not available in the browser".into()),
        // Like a phone: no machine here, so hand-offs go through the hub.
        "dash_handoff_machines" => {
            let c = app.hub.get().ok_or("not paired")?;
            let project: Option<String> = arg(a, "project").unwrap_or_default();
            let machines = c.handoff_machines().await.map_err(|e| e.to_string())?;
            let projects = c.projects().await.map_err(|e| e.to_string())?;
            let repos: serde_json::Map<String, Value> = projects
                .projects
                .iter()
                .filter_map(|p| p.repo.as_ref().map(|r| (p.id.clone(), json!(r))))
                .collect();
            let repo = project.and_then(|p| repos.get(&p).cloned());
            json!({ "this": null, "machines": machines.machines, "repo": repo, "repos": repos })
        }
        "dash_handoff" => {
            let c = app.hub.get().ok_or("not paired")?;
            let r: atrium_edge_client::handoff::StartHandoff = arg(a, "request")?;
            let job = c
                .request_handoff(
                    &r.task_ref,
                    &atrium_core::api::HandoffJobRequest {
                        machine: r.machine.ok_or("choose a machine")?,
                        model: r.model,
                        mode: r.mode,
                        note: r.note,
                        repo: r.repo,
                        t3_tools: r.t3_tools,
                    },
                )
                .await
                .map_err(|e| e.to_string())?;
            json!({ "job": job.id, "machine": job.machine_label })
        }
        "dash_handoff_job" => {
            let c = app.hub.get().ok_or("not paired")?;
            let id: i64 = arg(a, "id")?;
            json!(c.handoff_job(id).await.map_err(|e| e.to_string())?)
        }
        "dash_set_project_repo" => {
            let c = app.hub.get().ok_or("not paired")?;
            let req = atrium_core::api::UpdateProjectRequest {
                repo: Some(arg(a, "repo")?),
                base: arg(a, "base").unwrap_or_default(),
                ..Default::default()
            };
            let project: String = arg(a, "project")?;
            json!(
                c.update_project(&project, &req)
                    .await
                    .map_err(|e| e.to_string())?
            )
        }
        other => return Err(format!("no command {other}")),
    })
}
