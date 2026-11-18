//! The agent: one long-running `codex app-server` (JSON-RPC over stdio) on
//! the owner's ChatGPT subscription, shared by every conversation. Each
//! conversation is a Codex thread; each message is a turn.
//!
//! The model gets one tool, `atrium`, registered by the bot as a dynamic
//! tool: the model calls it, Codex sends the call to the bot
//! (`item/tool/call`), and the bot checks and runs it ([`Tools`]). Codex
//! never sees a token. Codex's own tools are all off:
//! - every tool feature (`code_mode_host` included) is switched off;
//! - the model's catalog entry is patched ([`patch_catalog`]) out of code
//!   mode (`tool_mode: direct`), without `apply_patch`, sub-agents or
//!   experimental tools, which the feature flags do not reach;
//! - a permission profile lets Codex's tools read only system files and
//!   the empty working folder, should a file tool ever come back.
//!
//! Every event is checked as it arrives: an item other than a message,
//! reasoning, a compaction or a call of `atrium` means a tool ran that must
//! not exist, so the turn is interrupted and the thread dropped. Server
//! requests other than `item/tool/call` are refused.

use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot};

use crate::config::Config;

/// Codex features that give the model tools. All are switched off
/// (checked with `codex features list` on codex-cli 0.167).
pub const DISABLED_FEATURES: &[&str] = &[
    "shell_tool",
    "unified_exec",
    "shell_snapshot",
    "code_mode_host",
    "view_image",
    "image_generation",
    "apps",
    "plugins",
    "remote_plugin",
    "browser_use",
    "browser_use_external",
    "computer_use",
    "in_app_browser",
    "multi_agent",
    "multi_agent_v2",
    "goals",
    "sleep_tool",
    "skill_search",
    "tool_suggest",
    "memories",
    "hooks",
];

/// The bot's tool, as the model sees it.
pub const TOOL: &str = "atrium";

/// Item types a turn may contain; `dynamicToolCall` and
/// `functionCallOutput` only for [`TOOL`].
const ALLOWED_ITEMS: &[&str] = &[
    "userMessage",
    "agentMessage",
    "reasoning",
    "contextCompaction",
];

/// Most tool calls in one turn; after that the bot refuses further calls.
pub const MAX_CALLS: usize = 24;

/// Seconds to wait for a reply to a request (not a turn).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// What the bot does with the model's calls of [`TOOL`].
pub trait Tools {
    /// Runs one call; returns whether it succeeded and the text the model
    /// gets back.
    fn call(&mut self, args: Vec<String>) -> impl Future<Output = (bool, String)> + Send;
}

/// One turn's result.
#[derive(Debug, Default)]
pub struct Outcome {
    /// The thread to continue; None when it must not be continued.
    pub session: Option<String>,
    /// The model's final answer.
    pub reply: Option<String>,
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    /// Why the turn failed: Codex's error, a timeout, a stopped server.
    pub failure: Option<String>,
    /// A tool ran that must not exist.
    pub forbidden: bool,
}

/// The model's catalog entry, patched so it has no tools of its own: out
/// of code mode, no `apply_patch`, no sub-agents, no experimental tools.
pub fn patch_catalog(catalog: &Value, model: &str) -> anyhow::Result<Value> {
    let models = catalog["models"]
        .as_array()
        .ok_or_else(|| anyhow!("the model catalog has no models"))?;
    let mut entry = models
        .iter()
        .find(|m| m["slug"] == model)
        .cloned()
        .ok_or_else(|| {
            let slugs: Vec<&str> = models.iter().filter_map(|m| m["slug"].as_str()).collect();
            anyhow!(
                "model {model:?} is not in Codex's catalog: {}",
                slugs.join(", ")
            )
        })?;
    let m = entry
        .as_object_mut()
        .ok_or_else(|| anyhow!("bad catalog entry for {model}"))?;
    m.insert("tool_mode".into(), json!("direct"));
    m.insert("apply_patch_tool_type".into(), Value::Null);
    m.insert("experimental_supported_tools".into(), json!([]));
    m.insert("supports_search_tool".into(), json!(false));
    m.remove("multi_agent_version");
    m.remove("multi_agent_reasoning_effort");
    Ok(json!({ "models": [entry] }))
}

/// The dynamic tool the bot registers on each thread.
fn tool_spec() -> Value {
    json!({
        "type": "function",
        "name": TOOL,
        "description": "Run the atrium CLI (Atrium: the team's work tasks, projects, meetings and \
            calendars in Notion). Prints the hub's JSON, or tab-separated lines with --format \
            table. Exit code 0 ok, 1 bad usage, 2 the hub refused (the reason follows), 3 the \
            hub is unreachable.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "args": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "The CLI's arguments without the leading `atrium`, one per \
                        item, e.g. [\"tasks\", \"list\", \"--project\", \"vopus\", \"--format\", \
                        \"table\"]. No shell: no pipes, quotes or redirections."
                }
            },
            "required": ["args"],
            "additionalProperties": false
        }
    })
}

/// What a checked event means for the turn.
#[derive(Debug, PartialEq)]
pub enum Check {
    Fine,
    /// The final answer (or a message of unknown phase).
    Message {
        text: String,
        last: bool,
    },
    Forbidden(String),
}

/// Checks one `item/started` or `item/completed` item.
pub fn check_item(item: &Value, completed: bool) -> Check {
    let kind = item["type"].as_str().unwrap_or("");
    match kind {
        "dynamicToolCall" if item["tool"] == TOOL => Check::Fine,
        "functionCallOutput" if item["name"] == TOOL => Check::Fine,
        "agentMessage" if completed => match item["text"].as_str() {
            Some(text) => Check::Message {
                text: text.to_owned(),
                last: item["phase"] == "final_answer",
            },
            None => Check::Fine,
        },
        k if ALLOWED_ITEMS.contains(&k) => Check::Fine,
        "dynamicToolCall" => Check::Forbidden(format!("dynamicToolCall {}", item["tool"])),
        other => Check::Forbidden(other.to_owned()),
    }
}

/// The args of an `item/tool/call`, if it is a well-formed call of [`TOOL`].
pub fn call_args(params: &Value) -> Result<Vec<String>, String> {
    if params["tool"] != TOOL {
        return Err(format!("unknown tool {}", params["tool"]));
    }
    serde_json::from_value(params["arguments"]["args"].clone())
        .map_err(|_| "args must be a list of strings".to_owned())
}

/// A message from the server for one thread.
enum Incoming {
    Notification { method: String, params: Value },
    ToolCall { id: Value, params: Value },
}

struct Server {
    stdin: tokio::sync::Mutex<ChildStdin>,
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>,
    threads: Mutex<HashMap<String, mpsc::UnboundedSender<Incoming>>>,
    /// Threads started or resumed in this process.
    loaded: Mutex<HashSet<String>>,
    dead: AtomicBool,
    _child: tokio::sync::Mutex<Child>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Server {
    async fn send(&self, msg: &Value) -> anyhow::Result<()> {
        let mut line = serde_json::to_vec(msg)?;
        line.push(b'\n');
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(&line).await?;
        stdin.flush().await?;
        Ok(())
    }

    async fn request(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        lock(&self.pending).insert(id, tx);
        self.send(&json!({ "id": id, "method": method, "params": params }))
            .await?;
        match tokio::time::timeout(REQUEST_TIMEOUT, rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => bail!("{method}: {e}"),
            Ok(Err(_)) => bail!("{method}: the Codex app-server stopped"),
            Err(_) => {
                lock(&self.pending).remove(&id);
                bail!("{method}: no reply within {REQUEST_TIMEOUT:?}")
            }
        }
    }

    async fn respond(&self, id: Value, result: Result<Value, &str>) {
        let msg = match result {
            Ok(r) => json!({ "id": id, "result": r }),
            Err(e) => json!({ "id": id, "error": { "code": -32000, "message": e } }),
        };
        if let Err(e) = self.send(&msg).await {
            tracing::warn!(error = %e, "could not answer the app-server");
        }
    }

    /// Reads the server's messages and routes them until it stops.
    async fn read(self: Arc<Self>, stdout: tokio::process::ChildStdout) {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let method = msg["method"].as_str().map(str::to_owned);
            match (method, msg.get("id").cloned()) {
                // A request from the server.
                (Some(method), Some(id)) => {
                    let params = msg["params"].clone();
                    let route = (method == "item/tool/call")
                        .then(|| params["threadId"].as_str().map(str::to_owned))
                        .flatten()
                        .and_then(|t| lock(&self.threads).get(&t).cloned());
                    match route {
                        Some(tx)
                            if tx
                                .send(Incoming::ToolCall {
                                    id: id.clone(),
                                    params,
                                })
                                .is_ok() => {}
                        _ => {
                            tracing::warn!(method, "refused an app-server request");
                            self.respond(id, Err("not supported by this client")).await;
                        }
                    }
                }
                // A notification.
                (Some(method), None) => {
                    let params = msg["params"].clone();
                    let thread = params["threadId"].as_str().map(str::to_owned);
                    let tx = thread.and_then(|t| lock(&self.threads).get(&t).cloned());
                    match tx {
                        Some(tx) => {
                            let _ = tx.send(Incoming::Notification { method, params });
                        }
                        None if method.contains("warning") || method == "error" => {
                            tracing::warn!(method, params = %params, "app-server")
                        }
                        None => {}
                    }
                }
                // A response to one of ours.
                (None, Some(id)) => {
                    let Some(id) = id.as_u64() else { continue };
                    if let Some(tx) = lock(&self.pending).remove(&id) {
                        let r = match msg.get("error") {
                            Some(e) => Err(e["message"].as_str().unwrap_or("error").to_owned()),
                            None => Ok(msg["result"].clone()),
                        };
                        let _ = tx.send(r);
                    }
                }
                (None, None) => {}
            }
        }
        self.dead.store(true, Ordering::Relaxed);
        lock(&self.pending).clear();
        lock(&self.threads).clear();
        tracing::warn!("the Codex app-server stopped");
    }
}

/// The app-server, started on first use and again after it stops.
pub struct Codex {
    config: Config,
    server: tokio::sync::Mutex<Option<Arc<Server>>>,
}

impl Codex {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            server: tokio::sync::Mutex::new(None),
        }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.config.agent.codex);
        // Codex gets only its login (in HOME or CODEX_HOME): no Discord or
        // hub token.
        cmd.env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("LANG", "C.UTF-8")
            .current_dir(self.config.work_dir())
            .stdin(Stdio::null())
            .kill_on_drop(true);
        for var in ["HOME", "CODEX_HOME"] {
            if let Some(v) = std::env::var_os(var) {
                cmd.env(var, v);
            }
        }
        cmd
    }

    /// Writes the patched catalog for the configured model.
    async fn write_catalog(&self) -> anyhow::Result<()> {
        let mut raw = None;
        for extra in [&[][..], &["--bundled"][..]] {
            let out = self
                .command()
                .args(["debug", "models"])
                .args(extra)
                .output()
                .await
                .context("running codex debug models")?;
            if out.status.success() {
                raw = Some(out.stdout);
                break;
            }
        }
        let raw = raw.ok_or_else(|| anyhow!("codex debug models failed"))?;
        let catalog: Value =
            serde_json::from_slice(&raw).context("reading Codex's model catalog")?;
        let patched = patch_catalog(&catalog, &self.config.agent.model)?;
        let path = self.config.catalog_path();
        tokio::fs::write(&path, serde_json::to_vec_pretty(&patched)?)
            .await
            .with_context(|| format!("writing {}", path.display()))
    }

    /// The `codex app-server` arguments.
    pub fn args(config: &Config) -> Vec<String> {
        let mut args: Vec<String> = ["app-server", "--listen", "stdio://", "--strict-config"]
            .map(String::from)
            .into();
        let toml = |s: &str| serde_json::to_string(s).expect("string serialises");
        let mut set = |kv: String| {
            args.push("-c".into());
            args.push(kv);
        };
        set(format!("model={}", toml(&config.agent.model)));
        set(format!(
            "model_catalog_json={}",
            toml(&config.catalog_path().display().to_string())
        ));
        set(format!(
            "model_reasoning_effort={}",
            toml(&config.agent.reasoning_effort)
        ));
        set("approval_policy=\"never\"".into());
        set("web_search=\"disabled\"".into());
        set("skills.bundled.enabled=false".into());
        set("skills.include_instructions=false".into());
        set("notify=[]".into());
        for f in DISABLED_FEATURES {
            set(format!("features.{f}=false"));
        }
        if config.agent.restrict_files {
            set("default_permissions=\"atrium_bot\"".into());
            set(format!(
                "permissions.atrium_bot.filesystem={{\":minimal\"=\"read\", {}=\"read\"}}",
                toml(&config.work_dir().display().to_string())
            ));
        }
        args
    }

    async fn start(&self) -> anyhow::Result<Arc<Server>> {
        self.write_catalog().await?;
        let mut child = self
            .command()
            .args(Self::args(&self.config))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("starting {}", self.config.agent.codex.display()))?;
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(l)) = lines.next_line().await {
                    let lower = l.to_lowercase();
                    // Errors and warnings, and why Codex refused to start
                    // ("Error: invalid transport"), but not the bundled
                    // bubblewrap notice it prints on every start.
                    if (lower.contains("error") || lower.contains("warn"))
                        && !lower.contains("bubblewrap")
                    {
                        tracing::warn!(line = %l.chars().take(500).collect::<String>(), "codex");
                    }
                }
            });
        }
        let server = Arc::new(Server {
            stdin: tokio::sync::Mutex::new(stdin),
            next_id: AtomicU64::new(1),
            pending: Mutex::default(),
            threads: Mutex::default(),
            loaded: Mutex::default(),
            dead: AtomicBool::new(false),
            _child: tokio::sync::Mutex::new(child),
        });
        tokio::spawn(server.clone().read(stdout));
        server
            .request(
                "initialize",
                json!({
                    "clientInfo": {
                        "name": "atrium-discord",
                        "title": "Atrium Discord bot",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "capabilities": { "experimentalApi": true }
                }),
            )
            .await?;
        server.send(&json!({ "method": "initialized" })).await?;
        tracing::info!("codex app-server started");
        Ok(server)
    }

    async fn server(&self) -> anyhow::Result<Arc<Server>> {
        let mut slot = self.server.lock().await;
        if let Some(s) = slot.as_ref()
            && !s.dead.load(Ordering::Relaxed)
        {
            return Ok(s.clone());
        }
        let s = self.start().await?;
        *slot = Some(s.clone());
        Ok(s)
    }

    /// The thread to run a turn on: the session if it can be resumed, or a
    /// new one.
    async fn thread(
        &self,
        server: &Server,
        session: Option<&str>,
        instructions: &str,
        ephemeral: bool,
    ) -> anyhow::Result<String> {
        let work = self.config.work_dir().display().to_string();
        if let Some(id) = session {
            if lock(&server.loaded).contains(id) {
                return Ok(id.to_owned());
            }
            let resumed = server
                .request(
                    "thread/resume",
                    json!({
                        "threadId": id,
                        "cwd": work,
                        "sandbox": "read-only",
                        "approvalPolicy": "never",
                        "developerInstructions": instructions,
                        "excludeTurns": true
                    }),
                )
                .await;
            match resumed {
                Ok(_) => {
                    lock(&server.loaded).insert(id.to_owned());
                    return Ok(id.to_owned());
                }
                Err(e) => tracing::warn!(error = %e, "could not resume; starting a new thread"),
            }
        }
        let started = server
            .request(
                "thread/start",
                json!({
                    "cwd": work,
                    "sandbox": "read-only",
                    "approvalPolicy": "never",
                    "ephemeral": ephemeral,
                    "developerInstructions": instructions,
                    "dynamicTools": [tool_spec()],
                    "environments": []
                }),
            )
            .await?;
        let id = started["thread"]["id"]
            .as_str()
            .ok_or_else(|| anyhow!("thread/start returned no thread id"))?
            .to_owned();
        lock(&server.loaded).insert(id.clone());
        Ok(id)
    }

    /// Runs one turn: the person's message, the model's calls (through
    /// `tools`), until the final answer or the deadline.
    pub async fn turn<T: Tools>(
        &self,
        session: Option<&str>,
        instructions: &str,
        prompt: &str,
        ephemeral: bool,
        tools: &mut T,
    ) -> Outcome {
        let mut out = Outcome::default();
        let server = match self.server().await {
            Ok(s) => s,
            Err(e) => {
                out.failure = Some(format!("{e:#}"));
                return out;
            }
        };
        let thread = match self.thread(&server, session, instructions, ephemeral).await {
            Ok(t) => t,
            Err(e) => {
                out.failure = Some(format!("{e:#}"));
                return out;
            }
        };
        out.session = Some(thread.clone());
        let (tx, mut rx) = mpsc::unbounded_channel();
        lock(&server.threads).insert(thread.clone(), tx);
        let result = self
            .drive(&server, &thread, prompt, tools, &mut rx, &mut out)
            .await;
        lock(&server.threads).remove(&thread);
        if let Err(e) = result {
            out.failure.get_or_insert(format!("{e:#}"));
        }
        if out.forbidden {
            lock(&server.loaded).remove(&thread);
            out.session = None;
        }
        out
    }

    async fn drive<T: Tools>(
        &self,
        server: &Server,
        thread: &str,
        prompt: &str,
        tools: &mut T,
        rx: &mut mpsc::UnboundedReceiver<Incoming>,
        out: &mut Outcome,
    ) -> anyhow::Result<()> {
        let started = server
            .request(
                "turn/start",
                json!({
                    "threadId": thread,
                    "input": [{ "type": "text", "text": prompt }],
                    "effort": self.config.agent.reasoning_effort
                }),
            )
            .await?;
        let turn = started["turn"]["id"].as_str().unwrap_or("").to_owned();
        let deadline =
            tokio::time::Instant::now() + Duration::from_secs(self.config.agent.timeout_secs);
        let mut calls = 0;
        let mut reply = None;
        let mut last_message = None;
        let interrupt = |why: String| async move {
            let _ = server
                .request(
                    "turn/interrupt",
                    json!({ "threadId": thread, "turnId": turn }),
                )
                .await;
            why
        };
        loop {
            let next = match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Some(m)) => m,
                Ok(None) => bail!("the Codex app-server stopped"),
                Err(_) => {
                    let secs = self.config.agent.timeout_secs;
                    out.failure = Some(interrupt(format!("no answer within {secs}s")).await);
                    return Ok(());
                }
            };
            match next {
                Incoming::ToolCall { id, params } => {
                    let result = match call_args(&params) {
                        Ok(_) if calls >= MAX_CALLS => (
                            false,
                            format!(
                                "That's {MAX_CALLS} calls in this answer: reply now with what you have."
                            ),
                        ),
                        Ok(args) => {
                            calls += 1;
                            tools.call(args).await
                        }
                        Err(e) => (false, e),
                    };
                    let (ok, text) = result;
                    server
                        .respond(
                            id,
                            Ok(json!({
                                "success": ok,
                                "contentItems": [{ "type": "inputText", "text": text }]
                            })),
                        )
                        .await;
                }
                Incoming::Notification { method, params } => match method.as_str() {
                    "item/started" | "item/completed" => {
                        match check_item(&params["item"], method == "item/completed") {
                            Check::Fine => {}
                            Check::Message { text, last: true } => reply = Some(text),
                            Check::Message { text, last: false } => last_message = Some(text),
                            Check::Forbidden(kind) => {
                                out.forbidden = true;
                                let why = format!("the agent used a tool it must not have: {kind}");
                                out.failure = Some(interrupt(why).await);
                                return Ok(());
                            }
                        }
                    }
                    "thread/tokenUsage/updated" => {
                        let last = &params["tokenUsage"]["last"];
                        out.input_tokens += last["inputTokens"].as_u64().unwrap_or(0);
                        out.cached_tokens += last["cachedInputTokens"].as_u64().unwrap_or(0);
                        out.output_tokens += last["outputTokens"].as_u64().unwrap_or(0);
                    }
                    "error" if params["willRetry"] != true => {
                        let msg = params["error"]["message"].as_str().unwrap_or("error");
                        out.failure = Some(msg.to_owned());
                    }
                    "turn/completed" => {
                        let t = &params["turn"];
                        match t["status"].as_str() {
                            Some("completed") => {
                                out.reply = reply.or(last_message);
                                if out.reply.is_none() {
                                    out.failure.get_or_insert("no answer".into());
                                }
                            }
                            status => {
                                let msg = t["error"]["message"].as_str();
                                out.failure.get_or_insert(msg.map(str::to_owned).unwrap_or(
                                    format!("the turn ended: {}", status.unwrap_or("?")),
                                ));
                            }
                        }
                        return Ok(());
                    }
                    _ => {}
                },
            }
        }
    }
}

/// Checks that Codex is installed and logged in.
pub async fn check_login(config: &Config) -> anyhow::Result<()> {
    let out = Codex::new(config.clone())
        .command()
        .args(["login", "status"])
        .output()
        .await
        .with_context(|| format!("running {} login status", config.agent.codex.display()))?;
    if !out.status.success() {
        bail!(
            "codex is not logged in: run `codex login --device-auth` as the bot's user ({})",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// The tools the model says it has, from a "list your tools" reply,
/// without the `functions.` prefix.
pub fn listed_tools(reply: &str) -> Vec<String> {
    reply
        .split(|c: char| c.is_whitespace() || c == ',')
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != '.'))
        .filter(|w| !w.is_empty())
        .map(|w| w.rsplit('.').next().unwrap_or(w).to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        serde_yaml_ng::from_str(include_str!("../../../deploy/discord.example.yaml")).unwrap()
    }

    #[test]
    fn the_catalog_entry_loses_its_tools() {
        let catalog = json!({ "models": [
            { "slug": "other", "tool_mode": "code_mode_only" },
            {
                "slug": "gpt-6.1-sol",
                "tool_mode": "code_mode_only",
                "apply_patch_tool_type": "freeform",
                "multi_agent_version": "v2",
                "multi_agent_reasoning_effort": "low",
                "experimental_supported_tools": ["clock"],
                "supports_search_tool": true,
                "context_window": 500000
            }
        ]});
        let p = patch_catalog(&catalog, "gpt-6.1-sol").unwrap();
        let m = &p["models"][0];
        assert_eq!(p["models"].as_array().unwrap().len(), 1);
        assert_eq!(m["tool_mode"], "direct");
        assert_eq!(m["apply_patch_tool_type"], Value::Null);
        assert_eq!(m["experimental_supported_tools"], json!([]));
        assert_eq!(m["supports_search_tool"], false);
        assert!(m.get("multi_agent_version").is_none());
        assert!(m.get("multi_agent_reasoning_effort").is_none());
        assert_eq!(m["context_window"], 500000);
        let e = patch_catalog(&catalog, "gpt-9").unwrap_err().to_string();
        assert!(e.contains("other, gpt-6.1-sol"), "{e}");
    }

    #[test]
    fn only_messages_and_the_bot_tool_are_fine() {
        let fine = |v: Value| check_item(&v, false) == Check::Fine;
        assert!(fine(json!({"type": "userMessage"})));
        assert!(fine(json!({"type": "reasoning"})));
        assert!(fine(json!({"type": "contextCompaction"})));
        assert!(fine(json!({"type": "agentMessage", "text": ""})));
        assert!(fine(json!({"type": "dynamicToolCall", "tool": "atrium"})));
        assert!(fine(
            json!({"type": "functionCallOutput", "name": "atrium"})
        ));
        for bad in [
            json!({"type": "commandExecution"}),
            json!({"type": "fileChange"}),
            json!({"type": "mcpToolCall"}),
            json!({"type": "collabAgentToolCall"}),
            json!({"type": "webSearch"}),
            json!({"type": "plan"}),
            json!({"type": "dynamicToolCall", "tool": "shell"}),
            json!({"type": "functionCallOutput", "name": "exec"}),
        ] {
            assert!(
                matches!(check_item(&bad, false), Check::Forbidden(_)),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_final_answer_is_the_reply() {
        let final_answer =
            json!({"type": "agentMessage", "text": "Done.", "phase": "final_answer"});
        assert_eq!(
            check_item(&final_answer, true),
            Check::Message {
                text: "Done.".into(),
                last: true
            }
        );
        let commentary =
            json!({"type": "agentMessage", "text": "Checking…", "phase": "commentary"});
        assert_eq!(
            check_item(&commentary, true),
            Check::Message {
                text: "Checking…".into(),
                last: false
            }
        );
    }

    #[test]
    fn tool_calls_need_a_list_of_strings() {
        assert_eq!(
            call_args(&json!({"tool": "atrium", "arguments": {"args": ["today"]}})),
            Ok(vec!["today".to_string()])
        );
        assert!(call_args(&json!({"tool": "atrium", "arguments": {"args": "today"}})).is_err());
        assert!(call_args(&json!({"tool": "shell", "arguments": {"args": ["ls"]}})).is_err());
    }

    #[test]
    fn the_server_runs_with_every_tool_off() {
        let a = Codex::args(&config()).join(" ");
        assert!(a.starts_with("app-server --listen stdio:// --strict-config"));
        assert!(a.contains("features.shell_tool=false"));
        assert!(a.contains("features.code_mode_host=false"));
        assert!(a.contains("model_catalog_json=\"/var/lib/atrium-discord/model-catalog.json\""));
        assert!(a.contains("default_permissions=\"atrium_bot\""));
        assert!(a.contains(
            r#"permissions.atrium_bot.filesystem={":minimal"="read", "/var/lib/atrium-discord/work"="read"}"#
        ));
        assert!(!a.contains("mcp_servers.atrium"));
    }

    #[test]
    fn listed_tools_drop_the_prefix() {
        assert_eq!(
            listed_tools("functions.request_user_input\nfunctions.atrium"),
            vec!["request_user_input", "atrium"]
        );
        assert_eq!(listed_tools("- `atrium`, `exec`"), vec!["atrium", "exec"]);
    }
}
