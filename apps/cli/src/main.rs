//! `atrium`: the hub's `/v1` API from a shell (ADR 0012).
//!
//! Agents with a shell (Claude Code, Codex, T3) use it instead of MCP
//! when they want to compose calls: list, filter with `jq`, write back.
//! Scripts and people use it the same way. Every answer is the hub's JSON
//! on stdout, so it pipes.
//!
//! - Shortcuts for the common operations: `today`, `tasks ...`,
//!   `projects`, `suggest`, `search`, `events`.
//! - `ops` lists every operation the hub offers, read live from
//!   `/v1/openapi.json`, and `ops <id>` shows one with its types.
//! - `call <id> key=value ...` calls any operation by id, so new hub
//!   operations need no CLI release.
//!
//! `today`, `tasks list` and `tasks review` also print a table (`--format table`): a
//! fifth of the tokens, for agents that read the list rather than pipe
//! it. Its `id` column holds short ids that `tasks get` and `tasks update`
//! accept in place of a ref; the CLI keeps the mapping in
//! `~/.cache/atrium/refs.tsv`.
//!
//! The hub is `$ATRIUM_URL` (default `http://hermes-live:7410`). The token
//! comes from the first of: the env var named by `--token-env` (default
//! `ATRIUM_TOKEN`); on macOS, the keychain item `--keychain-service`
//! (default `atrium-mcp`); the file `--token-file` (default
//! `~/.config/atrium/token`). The fallbacks are for agents whose shells
//! drop env vars named like secrets (Codex does). Exit codes: 0 ok, 1 usage or local error, 2 the hub
//! refused the request (4xx), 3 the hub is unreachable.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, bail};
use atrium_client::{ClientError, HubClient, segment};
use atrium_core::api::{
    CreateSuggestionRequest, CreateTaskRequest, TaskItem, TaskListQuery, TaskReview,
    TaskReviewQuery, UpdateTaskRequest,
};
use atrium_core::model::{Priority, TaskStatus};
use atrium_core::suggestion::SuggestionStatus;
use chrono::NaiveDate;
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::{Map, Value, json};
use uuid::Uuid;

#[derive(Parser)]
#[command(
    name = "atrium",
    version,
    about = "The Atrium hub's API from a shell. Prints the hub's JSON.",
    after_help = "Discover everything the hub can do with `atrium ops`, then \
                  `atrium ops <id>` and `atrium call <id> ...`."
)]
struct Cli {
    /// The hub's base URL.
    #[arg(long, env = "ATRIUM_URL", default_value = "http://hermes-live:7410")]
    url: String,
    /// Name of the env var holding the API token.
    #[arg(long, default_value = "ATRIUM_TOKEN")]
    token_env: String,
    /// macOS keychain item (generic password) to read the token from when
    /// the env var is unset.
    #[arg(long, env = "ATRIUM_KEYCHAIN_SERVICE", default_value = "atrium-mcp")]
    keychain_service: String,
    /// File to read the token from when neither the env var nor the
    /// keychain has it. Default `~/.config/atrium/token`.
    #[arg(long, env = "ATRIUM_TOKEN_FILE")]
    token_file: Option<PathBuf>,
    /// Seconds to wait for one request (writes wait up to 20 s for Notion).
    #[arg(long, default_value_t = 60)]
    timeout: u64,
    /// One line of JSON per answer, even on a terminal.
    #[arg(long)]
    compact: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Your open tasks due today or overdue, with today's date (tasks.today).
    Today {
        #[arg(long, value_enum, default_value_t = Format::Json)]
        format: Format,
    },
    /// Find, read, create and change tasks.
    #[command(subcommand)]
    Tasks(TasksCommand),
    /// Projects, their task databases (refs, writable) and people (projects.list).
    Projects,
    /// Propose a task the user did not ask for; it waits for review
    /// (suggestions.create).
    Suggest(SuggestArgs),
    /// Read suggestions (needs the suggestions:review scope).
    #[command(subcommand)]
    Suggestions(SuggestionsCommand),
    /// Search the knowledge base for background on a project or topic
    /// (knowledge.search).
    Search {
        /// What to look for, in words.
        #[arg(required = true, num_args = 1..)]
        query: Vec<String>,
        /// Only this project id.
        #[arg(long)]
        project: Option<String>,
        /// How many sections (default 5, at most 20).
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Live events, one JSON line each, until interrupted (events.stream).
    Events,
    /// List the hub's operations, or show one with its parameters and types.
    Ops {
        /// An operation id (`tasks.create`) to show, or part of one to filter.
        id: Option<String>,
    },
    /// Call any operation by id: `key=value` fills path and query parameters.
    Call {
        /// The operation id, e.g. `suggestions.dismiss`.
        id: String,
        /// Path and query parameters, e.g. `id=<uuid>` or `limit=5`.
        params: Vec<String>,
        /// The JSON request body.
        #[arg(long, conflicts_with = "body_file")]
        body: Option<String>,
        /// Read the JSON request body from a file (`-` for stdin).
        #[arg(long)]
        body_file: Option<PathBuf>,
    },
    /// Print the hub's whole OpenAPI document.
    Spec,
}

#[derive(Subcommand)]
enum TasksCommand {
    /// Find tasks (open ones unless --include-done), soonest due first.
    List(ListArgs),
    /// What in a project's tasks needs attention: overdue, stale,
    /// unassigned, idle and blocked open tasks, counts, recently done ones.
    Review(ReviewArgs),
    /// One task by its ref, or the short id a table shows.
    Get { task_ref: String },
    /// Create a task the user asked for (written to Notion via the outbox).
    Create(CreateArgs),
    /// Change a task's title, status, priority or due date.
    Update(UpdateArgs),
}

#[derive(Args)]
struct ListArgs {
    /// Only this account, e.g. `personal`.
    #[arg(long)]
    account: Option<String>,
    /// A project id from `atrium projects`.
    #[arg(long)]
    project: Option<String>,
    /// A person id, or `me`.
    #[arg(long)]
    assignee: Option<String>,
    /// Due on or before this date (YYYY-MM-DD).
    #[arg(long)]
    due_before: Option<NaiveDate>,
    /// Due on or after this date (YYYY-MM-DD).
    #[arg(long)]
    due_after: Option<NaiveDate>,
    /// Include done and cancelled tasks.
    #[arg(long)]
    include_done: bool,
    /// Part of the title (case-insensitive).
    #[arg(long)]
    text: Option<String>,
    /// How many (default 50, at most 200).
    #[arg(long)]
    limit: Option<usize>,
    #[arg(long, value_enum, default_value_t = Format::Json)]
    format: Format,
}

#[derive(Args)]
struct ReviewArgs {
    /// A project id from `atrium projects`.
    #[arg(long)]
    project: String,
    /// Days without an edit before an open task is stale (default 30).
    #[arg(long)]
    stale_days: Option<u32>,
    /// Days without an edit before a high-priority or in-progress task is
    /// idle (default 14).
    #[arg(long)]
    idle_days: Option<u32>,
    /// How far back to list done and cancelled tasks (default 14 days).
    #[arg(long)]
    done_days: Option<u32>,
    #[arg(long, value_enum, default_value_t = Format::Json)]
    format: Format,
}

/// How `today`, `tasks list` and `tasks review` print their tasks.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Format {
    /// The hub's JSON, for `jq`.
    Json,
    /// One tab-separated line per task with a short id: for reading.
    Table,
}

/// Fields shared by `tasks create` and `suggest`.
#[derive(Args)]
struct DraftArgs {
    /// Short and imperative.
    #[arg(long)]
    title: String,
    /// A database ref from `atrium projects`.
    #[arg(long)]
    database: Option<String>,
    /// A project id: its default database.
    #[arg(long)]
    project: Option<String>,
    /// urgent, high, medium or low.
    #[arg(long, value_parser = parse_enum::<Priority>)]
    priority: Option<Priority>,
    /// A real deadline (YYYY-MM-DD).
    #[arg(long)]
    due: Option<NaiveDate>,
    /// A person id; repeat for several.
    #[arg(long = "assignee")]
    assignees: Vec<String>,
    /// Details, in Markdown.
    #[arg(long, conflicts_with = "body_file")]
    body: Option<String>,
    /// Read the details from a file (`-` for stdin).
    #[arg(long)]
    body_file: Option<PathBuf>,
    /// Where it came from: a PR, an issue, a document URL.
    #[arg(long)]
    source_link: Option<String>,
    /// Reuse the same key when retrying, so nothing is written twice.
    #[arg(long)]
    idempotency_key: Option<String>,
}

#[derive(Args)]
struct CreateArgs {
    #[command(flatten)]
    draft: DraftArgs,
    /// todo, in_progress, blocked, done or cancelled.
    #[arg(long, value_parser = parse_enum::<TaskStatus>)]
    status: Option<TaskStatus>,
}

#[derive(Args)]
struct SuggestArgs {
    #[command(flatten)]
    draft: DraftArgs,
}

#[derive(Args)]
struct UpdateArgs {
    /// The task's ref, or the short id a table shows.
    task_ref: String,
    #[arg(long)]
    title: Option<String>,
    /// todo, in_progress, blocked, done or cancelled.
    #[arg(long, value_parser = parse_enum::<TaskStatus>)]
    status: Option<TaskStatus>,
    /// urgent, high, medium or low.
    #[arg(long, value_parser = parse_enum::<Priority>)]
    priority: Option<Priority>,
    /// New due date (YYYY-MM-DD).
    #[arg(long, conflicts_with = "clear_due")]
    due: Option<NaiveDate>,
    /// Remove the due date.
    #[arg(long)]
    clear_due: bool,
    /// Replace the assignees (person id; repeat for several).
    #[arg(long = "assignee", conflicts_with = "clear_assignees")]
    assignees: Vec<String>,
    /// Remove every assignee.
    #[arg(long)]
    clear_assignees: bool,
    #[arg(long)]
    idempotency_key: Option<String>,
}

#[derive(Subcommand)]
enum SuggestionsCommand {
    /// Suggestions by status, newest first.
    List {
        /// pending, accepted or dismissed.
        #[arg(long, default_value = "pending", value_parser = parse_enum::<SuggestionStatus>)]
        status: SuggestionStatus,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// One suggestion.
    Get { id: Uuid },
}

/// Parses a snake_case enum value the way the API spells it.
fn parse_enum<T: serde::de::DeserializeOwned>(s: &str) -> Result<T, String> {
    serde_json::from_value(Value::String(s.to_owned())).map_err(|e| e.to_string())
}

fn read_file(path: &PathBuf) -> anyhow::Result<String> {
    if path.as_os_str() == "-" {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        return Ok(s);
    }
    std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
}

impl DraftArgs {
    fn body(&self) -> anyhow::Result<Option<String>> {
        match (&self.body, &self.body_file) {
            (Some(b), _) => Ok(Some(b.clone())),
            (None, Some(f)) => read_file(f).map(Some),
            (None, None) => Ok(None),
        }
    }
}

/// Finds an operation in the OpenAPI document: `(method, path, operation)`.
fn find_op<'a>(spec: &'a Value, id: &str) -> Option<(&'a str, &'a str, &'a Value)> {
    spec["paths"].as_object()?.iter().find_map(|(path, item)| {
        item.as_object()?.iter().find_map(|(method, op)| {
            (op["operationId"] == id).then_some((method.as_str(), path.as_str(), op))
        })
    })
}

/// Every operation as `(id, method, path, scope, effect, summary)`, by id.
fn list_ops(spec: &Value) -> Vec<[String; 6]> {
    let mut ops = Vec::new();
    let paths = spec["paths"].as_object().into_iter().flatten();
    for (path, item) in paths {
        for (method, op) in item.as_object().into_iter().flatten() {
            let text = |k: &str| op[k].as_str().unwrap_or_default().to_owned();
            ops.push([
                text("operationId"),
                method.to_uppercase(),
                path.clone(),
                text("x-atrium-scope"),
                text("x-atrium-effect"),
                text("summary"),
            ]);
        }
    }
    ops.sort();
    ops
}

/// The component schemas `v` refers to, followed transitively.
fn referenced_schemas(spec: &Value, v: &Value) -> Map<String, Value> {
    let schemas = &spec["components"]["schemas"];
    let mut found = Map::new();
    let mut todo = vec![v.clone()];
    while let Some(v) = todo.pop() {
        let text = v.to_string();
        for part in text.split("\"$ref\":\"#/components/schemas/").skip(1) {
            let name = part.split('"').next().unwrap_or_default();
            if !found.contains_key(name)
                && let Some(s) = schemas.get(name)
            {
                found.insert(name.to_owned(), s.clone());
                todo.push(s.clone());
            }
        }
    }
    found
}

fn query_value(s: &str) -> String {
    segment(s).replace("%20", "+")
}

/// The path (with query string) for calling `op` with `key=value` params:
/// path parameters are filled in, the rest become the query.
fn build_path(path: &str, op: &Value, params: &[String]) -> anyhow::Result<String> {
    let mut path = path.to_owned();
    let mut query = Vec::new();
    for p in params {
        let Some((k, v)) = p.split_once('=') else {
            bail!("parameter {p:?} is not key=value");
        };
        let placeholder = format!("{{{k}}}");
        if path.contains(&placeholder) {
            path = path.replace(&placeholder, &segment(v));
        } else {
            let known = op["parameters"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|q| q["name"] == k && q["in"] == "query");
            if !known {
                bail!("{} has no parameter {k:?}", op["operationId"]);
            }
            query.push(format!("{}={}", query_value(k), query_value(v)));
        }
    }
    if let Some(start) = path.find('{') {
        let name = path[start + 1..].split('}').next().unwrap_or_default();
        bail!("missing path parameter {name}=...");
    }
    if !query.is_empty() {
        path = format!("{path}?{}", query.join("&"));
    }
    Ok(path)
}

struct Out {
    compact: bool,
}

impl Out {
    fn print(&self, v: &impl serde::Serialize) -> anyhow::Result<()> {
        let text = if self.compact {
            serde_json::to_string(v)?
        } else {
            serde_json::to_string_pretty(v)?
        };
        println!("{text}");
        Ok(())
    }
}

/// A short id for a task ref: the last 8 letters and digits of its id,
/// which are the random part of a Notion id. Empty if the ref has no id.
fn short_id(task_ref: &str) -> String {
    let id: Vec<char> = task_ref
        .rsplit(':')
        .next()
        .unwrap_or_default()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    id[id.len().saturating_sub(8)..].iter().collect()
}

/// Short ids and the refs they stand for (more than one is a collision).
type RefMap = BTreeMap<String, BTreeSet<String>>;

/// `$XDG_CACHE_HOME/atrium/refs.tsv`, or `~/.cache/atrium/refs.tsv`.
fn refs_cache() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("atrium/refs.tsv"))
}

fn read_refs(path: &Path) -> RefMap {
    let mut map = RefMap::new();
    let text = std::fs::read_to_string(path).unwrap_or_default();
    for (short, r) in text.lines().filter_map(|l| l.split_once('\t')) {
        map.entry(short.to_owned())
            .or_default()
            .insert(r.to_owned());
    }
    map
}

/// Adds `refs` to the cache file and returns everything it now holds.
/// Refs never change, so entries are only ever added.
fn remember_refs(path: &Path, refs: &[&str]) -> anyhow::Result<RefMap> {
    let mut map = read_refs(path);
    let mut added = false;
    for r in refs {
        let short = short_id(r);
        if !short.is_empty() {
            added |= map.entry(short).or_default().insert((*r).to_owned());
        }
    }
    if added {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut text = String::new();
        for (short, refs) in &map {
            for r in refs {
                text += &format!("{short}\t{r}\n");
            }
        }
        let tmp = path.with_extension(format!("tsv.{}", std::process::id()));
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)?;
    }
    Ok(map)
}

/// The task ref for a `tasks get`/`update` argument: a ref as given, or
/// the ref a short id from a table stands for.
fn resolve_ref(cache: Option<&Path>, arg: &str) -> anyhow::Result<String> {
    if arg.contains(':') {
        return Ok(arg.to_owned());
    }
    let map = cache.map(read_refs).unwrap_or_default();
    match map.get(arg).map(|refs| refs.iter().collect::<Vec<_>>()) {
        Some(refs) if refs.len() == 1 => Ok(refs[0].clone()),
        Some(refs) => bail!(
            "short id {arg} stands for several tasks; pass the full ref: {}",
            refs.iter()
                .map(|r| r.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        None => bail!(
            "{arg:?} is neither a task ref nor a short id from `atrium tasks list --format table`; \
             list the tasks again, or pass the full ref"
        ),
    }
}

/// The id column for `tasks`: short ids where the cache can resolve them
/// unambiguously, full refs otherwise.
fn table_ids(cache: Option<&Path>, tasks: &[TaskItem]) -> Vec<String> {
    let refs: Vec<&str> = tasks.iter().map(|t| t.task_ref.as_str()).collect();
    let map = cache.and_then(|p| match remember_refs(p, &refs) {
        Ok(map) => Some(map),
        Err(e) => {
            eprintln!("atrium: showing full refs, as short ids can't be saved: {e:#}");
            None
        }
    });
    tasks
        .iter()
        .map(|t| {
            let short = short_id(&t.task_ref);
            match &map {
                Some(m) if m.get(&short).is_some_and(|r| r.len() == 1) => short,
                _ => t.task_ref.clone(),
            }
        })
        .collect()
}

/// An API enum value as the API spells it (`in_progress`).
fn api_name(v: &impl serde::Serialize) -> String {
    match serde_json::to_value(v) {
        Ok(Value::String(s)) => s,
        _ => String::new(),
    }
}

/// A table cell: one line without tabs, `-` when empty.
fn cell(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.is_empty() { "-".to_owned() } else { s }
}

/// Tasks as tab-separated lines under a header, then `notes` as `#` lines.
fn task_table(tasks: &[TaskItem], ids: &[String], notes: &[String]) -> String {
    let mut lines = if tasks.is_empty() {
        vec!["# no tasks match".to_owned()]
    } else {
        task_rows(tasks, ids, None)
    };
    lines.extend(table_notes(tasks, ids));
    lines.extend(notes.iter().map(|n| format!("# {n}")));
    lines.join("\n")
}

/// A header and one tab-separated line per task. A project column appears
/// when the tasks span several projects; `extra` adds a named column
/// before the title.
fn task_rows(tasks: &[TaskItem], ids: &[String], extra: Option<(&str, &[String])>) -> Vec<String> {
    let projects: BTreeSet<_> = tasks.iter().map(|t| t.project.as_deref()).collect();
    let with_project = projects.len() > 1;
    let mut head = vec!["id", "status", "priority", "due", "assignees", "updated"];
    if with_project {
        head.push("project");
    }
    if let Some((name, _)) = extra {
        head.push(name);
    }
    head.push("title");
    let mut lines = vec![head.join("\t")];
    for (i, (t, id)) in tasks.iter().zip(ids).enumerate() {
        let mut row = vec![
            id.clone(),
            cell(&t.status.as_ref().map(api_name).unwrap_or_default()),
            cell(&t.priority.as_ref().map(api_name).unwrap_or_default()),
            cell(&t.due.map(|d| d.to_string()).unwrap_or_default()),
            cell(&t.assignees.join(",")),
            t.updated_at.date_naive().to_string(),
        ];
        if with_project {
            row.push(cell(t.project.as_deref().unwrap_or_default()));
        }
        if let Some((_, values)) = extra {
            row.push(cell(values.get(i).map_or("", String::as_str)));
        }
        row.push(cell(&t.title));
        lines.push(row.join("\t"));
    }
    lines
}

/// The `#` notes every table ends with: what short ids are, and which
/// databases refuse writes.
fn table_notes(tasks: &[TaskItem], ids: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    if ids.iter().any(|id| !id.contains(':')) {
        lines.push(
            "# id is a short ref: pass it to `atrium tasks get` or `atrium tasks update`".into(),
        );
    }
    let read_only: BTreeSet<_> = tasks
        .iter()
        .filter(|t| !t.writable)
        .filter_map(|t| t.task_ref.rsplit_once(':').map(|(db, _)| db))
        .collect();
    for db in read_only {
        lines.push(format!("# read-only, writes are refused: {db}"));
    }
    lines
}

/// `tasks review` as a table: the counts as `#` lines, the flagged tasks
/// with a `warnings` column, then the recently done ones.
fn review_table(r: &TaskReview, cache: Option<&Path>) -> String {
    let c = &r.counts;
    let mut lines = vec![format!(
        "# {} on {}: {} open ({} todo, {} in_progress, {} blocked, {} without status), \
         {} without a due date, {} unassigned",
        r.project,
        r.date,
        c.open,
        c.todo,
        c.in_progress,
        c.blocked,
        c.no_status,
        c.no_due,
        c.unassigned
    )];
    if !r.people.is_empty() {
        let people: Vec<String> = r
            .people
            .iter()
            .map(|p| format!("{} {} ({} in progress)", p.person, p.open, p.in_progress))
            .collect();
        lines.push(format!("# open per person: {}", people.join(", ")));
    }
    let flagged: Vec<TaskItem> = r.flagged.iter().map(|f| f.task.clone()).collect();
    let all: Vec<TaskItem> = flagged.iter().chain(&r.recently_done).cloned().collect();
    let ids = table_ids(cache, &all);
    let (flagged_ids, done_ids) = ids.split_at(flagged.len());
    if flagged.is_empty() {
        lines.push("# no open task is flagged".into());
    } else {
        lines.push(format!(
            "# flagged: stale = no edit for {}+ days, idle_* = no edit for {}+ days",
            r.stale_days, r.idle_days
        ));
        let warnings: Vec<String> = r
            .flagged
            .iter()
            .map(|f| {
                let w: Vec<String> = f.warnings.iter().map(api_name).collect();
                w.join(",")
            })
            .collect();
        lines.extend(task_rows(
            &flagged,
            flagged_ids,
            Some(("warnings", &warnings)),
        ));
    }
    if r.recently_done.is_empty() {
        lines.push(format!(
            "# nothing done or cancelled in the last {} days",
            r.done_days
        ));
    } else {
        lines.push(format!(
            "# done or cancelled, last edited in the last {} days:",
            r.done_days
        ));
        lines.extend(task_rows(&r.recently_done, done_ids, None));
        if r.recently_done_truncated {
            lines.push("# more done tasks than these 50: lower --done-days".into());
        }
    }
    lines.extend(table_notes(&all, &ids));
    lines.join("\n")
}

/// A non-empty token, trimmed.
fn nonempty(s: String) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_owned())
}

/// The token from the macOS keychain, if the item exists.
fn keychain_token(service: &str) -> Option<String> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let out = std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", service, "-w"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(())?;
    nonempty(String::from_utf8(out.stdout).ok()?)
}

fn token(cli: &Cli) -> anyhow::Result<String> {
    if let Some(t) = std::env::var(&cli.token_env).ok().and_then(nonempty) {
        return Ok(t);
    }
    if let Some(t) = keychain_token(&cli.keychain_service) {
        return Ok(t);
    }
    let file = cli.token_file.clone().or_else(|| {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/atrium/token"))
    });
    if let Some(t) = file
        .as_ref()
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(nonempty)
    {
        return Ok(t);
    }
    bail!(
        "no API token: set {}, or store it in the keychain as {:?} (macOS), or in {} \
         (create one on the hub with `atrium-hub token create`)",
        cli.token_env,
        cli.keychain_service,
        file.map_or("a --token-file".into(), |f| f.display().to_string()),
    )
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let token = token(&cli)?;
    let hub = HubClient::with_agent(
        &cli.url,
        token.trim(),
        Duration::from_secs(cli.timeout),
        concat!("atrium-cli/", env!("CARGO_PKG_VERSION")),
    );
    let out = Out {
        compact: cli.compact || !std::io::stdout().is_terminal(),
    };
    let cache = refs_cache();
    let cache = cache.as_deref();
    match cli.command {
        Command::Today { format } => {
            let today = hub.today().await?;
            if format == Format::Json {
                out.print(&today)?;
            } else {
                let mut head = format!("# today {} ({})", today.date, today.timezone);
                if let Some(me) = &today.me {
                    head += &format!(", me: {me}");
                }
                let notes: Vec<String> = today.note.into_iter().collect();
                let ids = table_ids(cache, &today.tasks);
                println!("{head}\n{}", task_table(&today.tasks, &ids, &notes));
            }
        }
        Command::Tasks(TasksCommand::List(a)) => {
            let q = TaskListQuery {
                account: a.account,
                project: a.project,
                assignee: a.assignee,
                due_on_or_before: a.due_before,
                due_on_or_after: a.due_after,
                include_done: a.include_done,
                text: a.text,
                limit: a.limit,
            };
            let list = hub.list_tasks(&q).await?;
            if a.format == Format::Json {
                out.print(&list)?;
            } else {
                let mut notes = Vec::new();
                if list.truncated {
                    notes.push(
                        "more tasks match: raise --limit (at most 200) or narrow the filter".into(),
                    );
                }
                if q.due_on_or_before.is_some() {
                    notes.push("--due-before leaves out tasks without a due date".into());
                }
                let ids = table_ids(cache, &list.tasks);
                println!("{}", task_table(&list.tasks, &ids, &notes));
            }
        }
        Command::Tasks(TasksCommand::Review(a)) => {
            let q = TaskReviewQuery {
                project: a.project,
                stale_days: a.stale_days,
                idle_days: a.idle_days,
                done_days: a.done_days,
            };
            let review = hub.review_tasks(&q).await.map_err(|e| {
                // A hub without tasks.review routes the path to tasks.get.
                let older = e.to_string().contains("\"review\" is not a task ref");
                let e = anyhow::Error::from(e);
                if older {
                    e.context("this hub has no tasks.review yet (update the hub); use `atrium tasks list` meanwhile")
                } else {
                    e
                }
            })?;
            if a.format == Format::Json {
                out.print(&review)?;
            } else {
                println!("{}", review_table(&review, cache));
            }
        }
        Command::Tasks(TasksCommand::Get { task_ref }) => {
            out.print(&hub.get_task(&resolve_ref(cache, &task_ref)?).await?)?;
        }
        Command::Tasks(TasksCommand::Create(a)) => {
            let body = a.draft.body()?;
            let d = a.draft;
            let req = CreateTaskRequest {
                title: d.title,
                database: d.database,
                project: d.project,
                status: a.status,
                priority: d.priority,
                due: d.due,
                assignees: d.assignees,
                body,
                source_link: d.source_link,
                idempotency_key: d.idempotency_key,
            };
            out.print(&hub.create_task(&req).await?)?;
        }
        Command::Tasks(TasksCommand::Update(a)) => {
            let req = UpdateTaskRequest {
                title: a.title,
                status: a.status,
                priority: a.priority,
                due: a.due,
                clear_due: a.clear_due,
                assignees: (a.clear_assignees || !a.assignees.is_empty()).then_some(a.assignees),
                idempotency_key: a.idempotency_key,
            };
            let task_ref = resolve_ref(cache, &a.task_ref)?;
            out.print(&hub.update_task(&task_ref, &req).await?)?;
        }
        Command::Projects => out.print(&hub.projects().await?)?,
        Command::Suggest(a) => {
            let body = a.draft.body()?;
            let d = a.draft;
            let req = CreateSuggestionRequest {
                title: d.title,
                database: d.database,
                project: d.project,
                priority: d.priority,
                due: d.due,
                assignees: d.assignees,
                body,
                source_link: d.source_link,
                idempotency_key: d.idempotency_key,
            };
            let s = hub.create_suggestion(&req).await?;
            out.print(&json!({ "id": s.id, "status": s.status }))?;
        }
        Command::Suggestions(SuggestionsCommand::List { status, limit }) => {
            out.print(&hub.suggestions(status, limit).await?)?;
        }
        Command::Suggestions(SuggestionsCommand::Get { id }) => {
            out.print(&hub.get_suggestion(id).await?)?;
        }
        Command::Search {
            query,
            project,
            limit,
        } => {
            let q = query.join(" ");
            out.print(&hub.search(&q, project.as_deref(), limit).await?)?;
        }
        Command::Events => {
            let mut events = hub.events().await?;
            while let Some(e) = events.next().await {
                Out { compact: true }.print(&e?)?;
            }
        }
        Command::Ops { id } => {
            let spec = hub.openapi().await?;
            match id.as_deref().and_then(|id| find_op(&spec, id)) {
                Some((method, path, op)) => {
                    let schemas = referenced_schemas(&spec, op);
                    out.print(&json!({
                        "method": method.to_uppercase(),
                        "path": path,
                        "operation": op,
                        "schemas": schemas,
                    }))?;
                }
                None => {
                    let filter = id.unwrap_or_default();
                    let ops: Vec<_> = list_ops(&spec)
                        .into_iter()
                        .filter(|o| o[0].contains(&filter))
                        .collect();
                    if ops.is_empty() {
                        bail!("no operation matches {filter:?}; `atrium ops` lists them all");
                    }
                    if out.compact {
                        for [id, method, path, scope, effect, summary] in ops {
                            out.print(&json!({
                                "id": id, "method": method, "path": path,
                                "scope": scope, "effect": effect, "summary": summary,
                            }))?;
                        }
                    } else {
                        for [id, method, path, scope, effect, summary] in ops {
                            println!(
                                "{id:<20} {method:<6} {path:<30} {scope:<22} {effect:<9} {summary}"
                            );
                        }
                    }
                }
            }
        }
        Command::Call {
            id,
            params,
            body,
            body_file,
        } => {
            let spec = hub.openapi().await?;
            let Some((method, path, op)) = find_op(&spec, &id) else {
                bail!("the hub has no operation {id:?}; `atrium ops` lists them");
            };
            let path = build_path(path, op, &params)?;
            let body = match (body, body_file) {
                (Some(b), _) => Some(b),
                (None, Some(f)) => Some(read_file(&f)?),
                (None, None) => None,
            };
            let body: Option<Value> = body
                .map(|b| serde_json::from_str(&b).context("the body is not JSON"))
                .transpose()?;
            if op.get("requestBody").is_some() && body.is_none() {
                bail!("{id} takes a JSON body: pass --body or --body-file");
            }
            let method = method.to_uppercase().parse().context("bad method")?;
            out.print(&hub.request(method, &path, body.as_ref()).await?)?;
        }
        Command::Spec => out.print(&hub.openapi().await?)?,
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("atrium: {e:#}");
            match e.downcast_ref::<ClientError>() {
                Some(c) if c.is_unreachable() => ExitCode::from(3),
                Some(_) => ExitCode::from(2),
                None => ExitCode::FAILURE,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn spec() -> Value {
        json!({
            "paths": {
                "/v1/tasks/{ref}": {
                    "get": { "operationId": "tasks.get", "parameters": [{ "name": "ref", "in": "path" }] },
                    "patch": {
                        "operationId": "tasks.update",
                        "requestBody": { "content": { "application/json": { "schema": { "$ref": "#/components/schemas/UpdateTaskRequest" } } } }
                    }
                },
                "/v1/tasks": {
                    "get": {
                        "operationId": "tasks.list", "summary": "Find tasks",
                        "x-atrium-scope": "tasks:read", "x-atrium-effect": "read",
                        "parameters": [{ "name": "text", "in": "query" }, { "name": "limit", "in": "query" }]
                    }
                }
            },
            "components": { "schemas": {
                "UpdateTaskRequest": { "properties": { "status": { "$ref": "#/components/schemas/TaskStatus" } } },
                "TaskStatus": { "enum": ["todo", "done"] },
                "Unused": {}
            } }
        })
    }

    #[test]
    fn the_cli_is_well_formed() {
        Cli::command().debug_assert();
    }

    #[test]
    fn call_fills_path_and_query_parameters() {
        let spec = spec();
        let (method, path, op) = find_op(&spec, "tasks.get").unwrap();
        assert_eq!(method, "get");
        assert_eq!(
            build_path(path, op, &["ref=notion:work:a b:c".into()]).unwrap(),
            "/v1/tasks/notion:work:a%20b:c"
        );
        assert!(
            build_path(path, op, &[])
                .unwrap_err()
                .to_string()
                .contains("ref")
        );

        let (_, path, op) = find_op(&spec, "tasks.list").unwrap();
        assert_eq!(
            build_path(path, op, &["text=shader cache".into(), "limit=5".into()]).unwrap(),
            "/v1/tasks?text=shader+cache&limit=5"
        );
        let err = build_path(path, op, &["colour=red".into()]).unwrap_err();
        assert!(err.to_string().contains("colour"), "{err}");
        assert!(build_path(path, op, &["oops".into()]).is_err());
    }

    #[test]
    fn ops_are_listed_by_id_with_their_referenced_types() {
        let spec = spec();
        let ops = list_ops(&spec);
        let ids: Vec<&str> = ops.iter().map(|o| o[0].as_str()).collect();
        assert_eq!(ids, ["tasks.get", "tasks.list", "tasks.update"]);
        assert_eq!(ops[1][3], "tasks:read");
        let (_, _, update) = find_op(&spec, "tasks.update").unwrap();
        let schemas = referenced_schemas(&spec, update);
        let names: Vec<&String> = schemas.keys().collect();
        assert_eq!(names, ["TaskStatus", "UpdateTaskRequest"]);
    }

    fn task(id: &str, title: &str, extra: Value) -> TaskItem {
        let mut v = json!({
            "ref": format!("notion:work:77ade4f1-450f-82a0-8ce2-0712ef4f3d7e:{id}"),
            "title": title, "account": "work", "writable": true,
            "url": "https://app.notion.com/p/x", "updated_at": "2026-11-09T15:12:00Z",
        });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn short_ids_are_the_random_end_of_the_id() {
        assert_eq!(
            short_id("notion:work:db:3d5de4f1-450f-8025-9a39-cee08e746af4"),
            "8e746af4"
        );
        assert_eq!(short_id("notion:work:db:ab-c"), "abc");
        assert_eq!(short_id("notion:work:db:"), "");
    }

    #[test]
    fn short_ids_resolve_through_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("atrium/refs.tsv");
        let a = "notion:work:db:3d5de4f1-450f-8025-9a39-cee08e746af4";
        let b = "notion:personal:db2:11111111-450f-8025-9a39-cee08e746af4";
        remember_refs(&cache, &[a]).unwrap();
        assert_eq!(resolve_ref(Some(&cache), "8e746af4").unwrap(), a);
        assert_eq!(
            resolve_ref(Some(&cache), b).unwrap(),
            b,
            "refs pass through"
        );
        assert!(resolve_ref(Some(&cache), "deadbeef").is_err());
        assert!(resolve_ref(None, "8e746af4").is_err());

        // Two refs with the same short id: neither resolves, both show in full.
        remember_refs(&cache, &[b]).unwrap();
        let err = resolve_ref(Some(&cache), "8e746af4").unwrap_err();
        assert!(err.to_string().contains(b), "{err}");
        let t = task("3d5de4f1-450f-8025-9a39-cee08e746af4", "x", json!({}));
        let u = task("3d5de4f1-450f-8025-9a39-000000000001", "y", json!({}));
        let ids = table_ids(Some(&cache), &[t.clone(), u]);
        assert_eq!(ids, [t.task_ref, "00000001".to_owned()]);
    }

    #[test]
    fn tables_have_one_line_per_task_and_notes() {
        let tasks = [
            task(
                "3d5de4f1-450f-8025-9a39-cee08e746af4",
                "Real time\tmultiplayer",
                json!({"status": "in_progress", "priority": "high", "assignees": ["ivan-sakal", "balsa"], "project": "vopus"}),
            ),
            task(
                "3d5de4f1-450f-8025-9a39-000000000001",
                "Opera scene",
                json!({"due": "2026-11-30", "writable": false, "project": "vopus"}),
            ),
        ];
        let ids = vec!["8e746af4".to_owned(), "00000001".to_owned()];
        let table = task_table(&tasks, &ids, &["a note".into()]);
        assert_eq!(
            table,
            "id\tstatus\tpriority\tdue\tassignees\tupdated\ttitle\n\
             8e746af4\tin_progress\thigh\t-\tivan-sakal,balsa\t2026-11-09\tReal time multiplayer\n\
             00000001\t-\t-\t2026-11-30\t-\t2026-11-09\tOpera scene\n\
             # id is a short ref: pass it to `atrium tasks get` or `atrium tasks update`\n\
             # read-only, writes are refused: notion:work:77ade4f1-450f-82a0-8ce2-0712ef4f3d7e\n\
             # a note"
        );

        let mixed = [
            tasks[0].clone(),
            task("x1", "Laundry", json!({"project": "life"})),
        ];
        let table = task_table(&mixed, &["a".into(), "b".into()], &[]);
        assert!(
            table.starts_with("id\tstatus\tpriority\tdue\tassignees\tupdated\tproject\ttitle\n")
        );
        assert!(table.contains("\tlife\tLaundry"), "{table}");
        assert_eq!(task_table(&[], &[], &[]), "# no tasks match");
    }

    #[test]
    fn reviews_print_counts_flagged_tasks_and_recently_done_ones() {
        let flagged = task(
            "3d5de4f1-450f-8025-9a39-cee08e746af4",
            "Voice chat",
            json!({"status": "todo", "priority": "high", "assignees": ["veljko"]}),
        );
        let mut flagged = serde_json::to_value(&flagged).unwrap();
        flagged["warnings"] = json!(["stale", "idle_priority"]);
        let done = task(
            "3d5de4f1-450f-8025-9a39-000000000001",
            "Movement",
            json!({"status": "done"}),
        );
        let review: TaskReview = serde_json::from_value(json!({
            "project": "vopus", "date": "2026-11-10",
            "stale_days": 30, "idle_days": 14, "done_days": 14,
            "counts": { "open": 16, "todo": 9, "in_progress": 7, "blocked": 0, "no_status": 0,
                        "no_due": 16, "unassigned": 7 },
            "people": [{ "person": "veljko", "open": 2, "in_progress": 1 }],
            "flagged": [flagged],
            "recently_done": [done],
            "recently_done_truncated": false,
        }))
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let table = review_table(&review, Some(&dir.path().join("refs.tsv")));
        assert_eq!(
            table,
            "# vopus on 2026-11-10: 16 open (9 todo, 7 in_progress, 0 blocked, 0 without status), \
             16 without a due date, 7 unassigned\n\
             # open per person: veljko 2 (1 in progress)\n\
             # flagged: stale = no edit for 30+ days, idle_* = no edit for 14+ days\n\
             id\tstatus\tpriority\tdue\tassignees\tupdated\twarnings\ttitle\n\
             8e746af4\ttodo\thigh\t-\tveljko\t2026-11-09\tstale,idle_priority\tVoice chat\n\
             # done or cancelled, last edited in the last 14 days:\n\
             id\tstatus\tpriority\tdue\tassignees\tupdated\ttitle\n\
             00000001\tdone\t-\t-\t-\t2026-11-09\tMovement\n\
             # id is a short ref: pass it to `atrium tasks get` or `atrium tasks update`"
        );
    }

    #[test]
    fn enums_parse_as_the_api_spells_them() {
        assert_eq!(
            parse_enum::<TaskStatus>("in_progress"),
            Ok(TaskStatus::InProgress)
        );
        assert!(parse_enum::<Priority>("P1").is_err());
    }
}
