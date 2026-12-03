//! Developer CLI for the Notion connector. It is read-only:
//! every subcommand only reads from Notion.
//!
//! Tokens come from `--token-file`, else the `token_env` variable of the
//! account in `--config`, else `ATRIUM_NOTION_<ACCOUNT>_TOKEN`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use atrium_core::config::Config;
use atrium_core::connector::{TaskQuery, TaskSource};
use atrium_core::model::Task;
use atrium_notion::discovery::{DiscoveredContainer, Discovery};
use atrium_notion::draft::draft_mapping;
use atrium_notion::schema::{Schema, normalize_id};
use atrium_notion::{NotionClient, NotionConnector, NotionOptions};
use chrono::NaiveDate;
use clap::{Parser, Subcommand};
use serde_json::json;

#[derive(Parser)]
#[command(
    name = "notion-dev",
    about = "Inspect Notion workspaces for Atrium (read-only)"
)]
struct Cli {
    /// Hub config with `notion:` accounts. Defaults to config/local.yaml if present.
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// File holding the integration token (overrides env vars).
    #[arg(long, global = true)]
    token_file: Option<PathBuf>,
    /// Directory of mapping YAML files. Defaults to <config dir>/mappings.
    #[arg(long, global = true)]
    mappings: Option<PathBuf>,
    /// Connector options YAML (classification overrides, idempotency property).
    #[arg(long, global = true)]
    options: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List projects and their data sources with schemas.
    Introspect {
        account: String,
        /// Project root page ids (overrides `project_roots` in the config).
        #[arg(long = "root")]
        roots: Vec<String>,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Print a mapping YAML skeleton for one data source.
    DraftMapping {
        data_source_id: String,
        #[arg(long, default_value = "personal")]
        account: String,
    },
    /// List tasks due on or before a date, through the mapping files.
    Tasks {
        account: String,
        #[arg(long)]
        due_before: NaiveDate,
        #[arg(long)]
        include_done: bool,
    },
    /// Incremental changes in one data source since a cursor (RFC 3339).
    Changes {
        account: String,
        data_source_id: String,
        /// Cursor from a previous run; omit for a full sync.
        #[arg(long)]
        since: Option<String>,
    },
}

struct Ctx {
    cli: Cli,
    config: Option<Config>,
    config_dir: PathBuf,
}

impl Ctx {
    fn load(cli: Cli) -> Result<Self> {
        let path = cli.config.clone().or_else(|| {
            let p = PathBuf::from("config/local.yaml");
            p.exists().then_some(p)
        });
        let (config, config_dir) = match &path {
            Some(p) => {
                let c = Config::load(p)?;
                let base = p.parent().unwrap_or(Path::new("."));
                let dir = base.join(&c.hub.config_dir);
                (Some(c), dir)
            }
            None => (None, PathBuf::from("config")),
        };
        Ok(Self {
            cli,
            config,
            config_dir,
        })
    }

    fn token(&self, account: &str) -> Result<String> {
        if let Some(f) = &self.cli.token_file {
            let t =
                std::fs::read_to_string(f).with_context(|| format!("reading {}", f.display()))?;
            return Ok(t.trim().to_owned());
        }
        let env = self
            .config
            .as_ref()
            .and_then(|c| c.notion.iter().find(|a| a.id == account))
            .map(|a| a.token_env.clone())
            .unwrap_or_else(|| format!("ATRIUM_NOTION_{}_TOKEN", account.to_uppercase()));
        std::env::var(&env).with_context(|| format!("no token: pass --token-file or set {env}"))
    }

    fn roots(&self, account: &str) -> Vec<String> {
        self.config
            .as_ref()
            .and_then(|c| c.notion.iter().find(|a| a.id == account))
            .map(|a| a.project_roots.clone())
            .unwrap_or_default()
    }

    fn options(&self) -> Result<NotionOptions> {
        match &self.cli.options {
            Some(p) => {
                let text = std::fs::read_to_string(p)
                    .with_context(|| format!("reading {}", p.display()))?;
                Ok(serde_yaml_ng::from_str(&text)?)
            }
            None => Ok(NotionOptions::default()),
        }
    }

    fn connector(&self, account: &str, roots: Vec<String>) -> Result<NotionConnector> {
        let mut c = NotionConnector::new(self.options()?);
        // This tool only reads: its accounts are always read-only.
        c.add_account_with(
            account,
            NotionClient::new(self.token(account)?),
            roots,
            false,
        );
        if let Some(a) = self
            .config
            .as_ref()
            .and_then(|c| c.notion.iter().find(|a| a.id == account))
        {
            c.set_project_names(account, &a.project_names);
        }
        Ok(c)
    }
}

fn print_container(c: &DiscoveredContainer, indent: &str) {
    let cl = &c.classification;
    println!(
        "{indent}[{:?}] {}  data_source={}  database={}  (tasks {} / calendar {}: {})",
        cl.kind,
        c.name,
        c.data_source_id,
        c.database_id,
        cl.task_score,
        cl.calendar_score,
        cl.reasons.join("; ")
    );
    for p in c.schema.summary() {
        let mut line = format!("{indent}    {}: {}", p.name, p.kind);
        if !p.groups.is_empty() {
            line.push_str(&format!("  {{{}}}", p.groups.join(" | ")));
        } else if !p.options.is_empty() {
            line.push_str(&format!("  [{}]", p.options.join(", ")));
        }
        println!("{line}");
    }
}

fn container_json(c: &DiscoveredContainer) -> serde_json::Value {
    json!({
        "name": c.name,
        "data_source_id": c.data_source_id,
        "database_id": c.database_id,
        "classification": c.classification,
        "properties": c.schema.summary(),
    })
}

fn print_discovery(d: &Discovery, account: &str, as_json: bool) -> Result<()> {
    let canonical = d.to_projects(account);
    if as_json {
        let v = json!({
            "projects": d.projects.iter().map(|p| json!({
                "title": p.title,
                "page_id": p.page_id,
                "registry": p.registry,
                "shared_task_containers": p.shared_task_containers,
                "containers": p.containers.iter().map(container_json).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "unattached": d.unattached.iter().map(container_json).collect::<Vec<_>>(),
            "skipped": d.skipped,
            "canonical_projects": canonical,
        });
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    for p in &d.projects {
        println!("Project: {}  page={}", p.title, p.page_id);
        if let Some(r) = &p.registry {
            println!(
                "  row of projects database {r}; shared tasks: {}",
                p.shared_task_containers.join(", ")
            );
        }
        if p.containers.is_empty() && p.registry.is_none() {
            println!("  (no databases)");
        }
        for c in &p.containers {
            print_container(c, "  ");
        }
        println!();
    }
    if !d.unattached.is_empty() {
        println!("Not under a project page:");
        for c in &d.unattached {
            print_container(c, "  ");
        }
    }
    if !d.skipped.is_empty() {
        println!(
            "Skipped (linked views or no access): {}",
            d.skipped.join(", ")
        );
    }
    println!("\nCanonical projects:");
    for p in &canonical {
        let ids = |cs: &[atrium_core::model::ContainerRef]| {
            cs.iter()
                .map(|c| c.container_id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        println!(
            "  {}  ({})  tasks: [{}]  calendars: [{}]",
            p.id,
            p.name,
            ids(&p.task_containers),
            ids(&p.calendar_containers)
        );
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let ctx = Ctx::load(Cli::parse())?;
    match &ctx.cli.cmd {
        Cmd::Introspect {
            account,
            roots,
            json,
        } => {
            let roots = if roots.is_empty() {
                ctx.roots(account)
            } else {
                roots.clone()
            };
            let c = ctx.connector(account, roots)?;
            let d = c.discover(account).await?;
            print_discovery(&d, account, *json)?;
        }
        Cmd::DraftMapping {
            data_source_id,
            account,
        } => {
            let client = NotionClient::new(ctx.token(account)?).into_read_only();
            let ds = client
                .retrieve_data_source(&normalize_id(data_source_id))
                .await
                .map_err(atrium_core::Error::from)?;
            print!("{}", draft_mapping(account, &Schema::from_data_source(&ds)));
        }
        Cmd::Tasks {
            account,
            due_before,
            include_done,
        } => {
            let mut c = ctx.connector(account, vec![])?;
            let dir = ctx
                .cli
                .mappings
                .clone()
                .unwrap_or_else(|| ctx.config_dir.join("mappings"));
            let n = c.load_mappings_dir(&dir)?;
            if n == 0 {
                bail!(
                    "no mappings for account {account:?} in {}; create one with `notion-dev draft-mapping <id> --account {account}`",
                    dir.display()
                );
            }
            let q = TaskQuery {
                containers: vec![],
                due_on_or_before: Some(*due_before),
                include_done: *include_done,
            };
            for t in c.list_tasks(&q).await? {
                print_task(&t);
            }
        }
        Cmd::Changes {
            account,
            data_source_id,
            since,
        } => {
            let mut c = ctx.connector(account, vec![])?;
            let dir = ctx
                .cli
                .mappings
                .clone()
                .unwrap_or_else(|| ctx.config_dir.join("mappings"));
            c.load_mappings_dir(&dir)?;
            let container = c.container(account, data_source_id);
            let changes = c.task_changes(&container, since.as_ref()).await?;
            for t in &changes.upserted {
                print_task(t);
            }
            for r in &changes.removed {
                println!("removed {}", r.external_id);
            }
            eprintln!(
                "{} upserted, {} removed, cursor {}",
                changes.upserted.len(),
                changes.removed.len(),
                changes.cursor
            );
        }
    }
    Ok(())
}

fn print_task(t: &Task) {
    let status = t
        .status
        .as_ref()
        .map(|s| format!("{s:?}"))
        .unwrap_or_else(|| "-".into());
    let prio = t
        .priority
        .map(|p| format!("{p:?}"))
        .unwrap_or_else(|| "-".into());
    let due = t.due.map(|d| d.to_string()).unwrap_or_else(|| "-".into());
    println!(
        "{due}  {status:<10} {prio:<6} {}  [{}]",
        t.title,
        t.project.as_deref().unwrap_or("-")
    );
}
