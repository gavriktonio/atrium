//! Atrium hub: the always-on service on the VPS.

mod api;
mod backup;
mod calendar;
mod checks;
mod classify;
mod db;
mod events;
mod gmail;
mod handoffs;
mod inbox;
mod knowledge;
mod local_jobs;
mod mcp;
mod meetings;
mod messages;
mod notion;
mod ops;
mod projects;
mod registry;
mod service;
mod suggestions;
mod sync;
mod tasks;
mod time_tracking;
mod tokens;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::Context;
use atrium_core::config::Config;
use atrium_store::{Db, outbox};
use axum::{Json, Router, routing::get};
use clap::{Parser, Subcommand, ValueEnum};
use registry::Registry;
use serde::Serialize;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(version, about = "Atrium hub service")]
struct Args {
    /// Path to the hub config file.
    #[arg(long, env = "ATRIUM_CONFIG", default_value = "config/local.yaml")]
    config: PathBuf,
    /// Log format: `text` for terminals, `json` for journald.
    #[arg(long, env = "ATRIUM_LOG_FORMAT", default_value = "text")]
    log_format: LogFormat,
    /// Validate the config and required secrets, then exit (0 = ok).
    #[arg(long)]
    check_config: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Clone, Copy, ValueEnum)]
enum LogFormat {
    Text,
    Json,
}

#[derive(Subcommand)]
enum Command {
    /// Run the service (the default).
    Serve,
    /// Write an online backup of the database and prune old ones.
    Backup {
        /// Directory for backups.
        #[arg(long)]
        dir: PathBuf,
        /// How many backups to keep (one per night).
        #[arg(long, default_value_t = 14)]
        keep: usize,
    },
    /// Integrity-check a database or backup file (opened read-only).
    Verify { file: PathBuf },
    /// Print the API's OpenAPI document (the operation catalog), as served
    /// at `/v1/openapi.json`. Needs no config.
    Openapi,
    /// Inspect Notion and send task writes through the outbox.
    #[command(subcommand)]
    Notion(notion::NotionCommand),
    /// Read projects, writable task databases and people from Notion, save
    /// them for the API and print them.
    Registry,
    /// Create, list and revoke per-client API tokens.
    #[command(subcommand)]
    Token(tokens::TokenCommand),
    /// Sync and read the local task cache.
    #[command(subcommand)]
    Tasks(tasks::TasksCommand),
    /// Knowledge base: ingest Notion project pages, search, stats.
    #[command(subcommand)]
    Kb(knowledge::KbCommand),
    /// Calendars: sync, status, the cached entries, the Google projection.
    #[command(subcommand)]
    Calendar(calendar::CalendarCommand),
    /// Time tracking: Toggl entries mirrored into Notion (ADR 0026).
    #[command(subcommand)]
    Time(time_tracking::TimeCommand),
    /// Gmail (M8): sign in as the user, mailbox status, read new mail once.
    #[command(subcommand)]
    Gmail(gmail::GmailCommand),
}

/// How often the project registry is read again from Notion.
const REGISTRY_REFRESH: Duration = Duration::from_secs(30 * 60);
/// How often queued writes (retries) are sent.
const OUTBOX_FLUSH: Duration = Duration::from_secs(60);

#[derive(Serialize)]
struct Health {
    status: &'static str,
    version: &'static str,
}

async fn health() -> Json<Health> {
    Json(Health {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
    })
}

fn router(api: Option<Arc<api::Api>>) -> Router {
    let router = Router::new().route("/health", get(health));
    match api {
        Some(api) => router.merge(api::routes(api)),
        None => router,
    }
}

fn migrate(db: &Db) -> anyhow::Result<()> {
    db.migrate(outbox::MIGRATIONS)?;
    db.migrate(notion::MIGRATIONS)?;
    db.migrate(registry::MIGRATIONS)?;
    db.migrate(suggestions::MIGRATIONS)?;
    db.migrate(inbox::MIGRATIONS)?;
    db.migrate(tokens::MIGRATIONS)?;
    db.migrate(tasks::MIGRATIONS)?;
    db.migrate(atrium_kb::MIGRATIONS)?;
    db.migrate(knowledge::MIGRATIONS)?;
    db.migrate(meetings::MIGRATIONS)?;
    db.migrate(projects::MIGRATIONS)?;
    db.migrate(handoffs::MIGRATIONS)?;
    db.migrate(time_tracking::MIGRATIONS)?;
    db.migrate(local_jobs::MIGRATIONS)?;
    db.migrate(messages::MIGRATIONS)?;
    db.migrate(classify::MIGRATIONS)?;
    Ok(())
}

fn accounts(config: &Config) -> Vec<(String, bool)> {
    config
        .notion
        .iter()
        .map(|a| (a.id.clone(), a.writable))
        .collect()
}

/// Reads the registry from Notion; on success hands it to the connector,
/// saves it and swaps it in.
async fn refresh_registry(
    hub: &notion::Hub,
    accounts: &[(String, bool)],
    db: &Db,
    current: &RwLock<Registry>,
) -> anyhow::Result<Registry> {
    let reg = Registry::read(hub.connector(), accounts, db).await?;
    hub.connector().set_directory(reg.directory());
    let (saved, store) = (reg.clone(), db.clone());
    db::blocking(move || saved.save(&store)).await?;
    *current.write().expect("registry lock") = reg.clone();
    tracing::info!(
        projects = reg.projects.len(),
        targets = reg.targets.len(),
        people = reg.people.len(),
        "registry refreshed"
    );
    Ok(reg)
}

/// The API and the background jobs that serve it.
type Started = (Arc<api::Api>, Vec<tokio::task::JoinHandle<()>>);

/// The calendars: Google accounts from the config, or none when one cannot
/// be set up (a missing key), so the rest of the hub still runs.
fn open_calendars(
    config: &Config,
    hub: Arc<notion::Hub>,
    db: &Db,
    registry: Arc<RwLock<Registry>>,
    timezone: chrono_tz::Tz,
) -> anyhow::Result<calendar::Calendars> {
    let open = |config: &Config| {
        calendar::Calendars::open(
            config,
            hub.clone(),
            meetings::Cache::new(db.clone()),
            outbox::Outbox::new(db.clone()),
            registry.clone(),
            timezone,
        )
    };
    match open(config) {
        Ok(c) => Ok(c),
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "google calendars unavailable; Notion calendars only");
            let mut notion_only = config.clone();
            notion_only.google.clear();
            open(&notion_only)
        }
    }
}

/// The API and its background jobs (registry refresh, outbox flush). With
/// no `hub.api_token_env` and no tokens in the database, every `/v1` request
/// is answered 401.
fn start_api(config: &Config, config_path: &Path, db: &Db) -> anyhow::Result<Started> {
    let token = match &config.hub.api_token_env {
        Some(token_env) => {
            let token = atrium_core::config::secret(token_env)?;
            if token.trim().len() < 16 {
                anyhow::bail!("the API token in {token_env} is shorter than 16 characters");
            }
            Some(token.trim().to_owned())
        }
        None => None,
    };
    let tokens = tokens::Store::new(db.clone());
    let active = tokens
        .list()?
        .iter()
        .filter(|t| t.revoked_at.is_none())
        .count();
    if token.is_none() && active == 0 {
        tracing::info!("no API tokens yet; /v1 answers 401 until one is created");
    }
    let timezone = checks::timezone(config).map_err(anyhow::Error::msg)?;
    let tasks = tasks::Cache::new(db.clone());
    let events = events::Bus::default();
    let hub = Arc::new(
        notion::Hub::open(config.clone(), config_path, db.clone())?
            .with_task_cache(tasks.clone())
            .with_events(events.clone()),
    );
    let saved = Registry::load(db)?.unwrap_or_default();
    hub.connector().set_directory(saved.directory());
    let registry = Arc::new(RwLock::new(saved));
    let ai = config
        .ai
        .as_ref()
        .map(|c| Arc::new(atrium_ai::Router::from_config(c)));
    let knowledge = match knowledge::Knowledge::open(db.clone(), config) {
        Ok(k) => Some(Arc::new(k)),
        Err(e) => {
            tracing::warn!(error = %e, "knowledge base unavailable");
            None
        }
    };

    let local_jobs = local_jobs::Queue::new(db.clone());
    let calendars = Arc::new(
        open_calendars(config, hub.clone(), db, registry.clone(), timezone)?
            .with_events(events.clone()),
    );
    let api = Arc::new(api::Api {
        calendars: calendars.clone(),
        hub: hub.clone(),
        inbox: inbox::Store::new(db.clone()),
        local_jobs: local_jobs.clone(),
        messages: messages::Store::new(db.clone()),
        classifier: classify::MailClassifier::open(config, db.clone()).map(Arc::new),
        archive: projects::Archive::new(db.clone()),
        handoffs: handoffs::Handoffs::new(db.clone()),
        registry: registry.clone(),
        ai,
        knowledge: knowledge.clone(),
        token,
        tokens,
        me: config.hub.me.clone(),
        timezone,
        guess_timeout: Duration::from_secs(90),
        send_timeout: Duration::from_secs(20),
        tasks: tasks.clone(),
        events: events.clone(),
        mcp_allowed_origins: config.hub.mcp_allowed_origins.clone(),
    });
    let syncer = tokio::spawn(sync::run(
        hub.clone(),
        tasks,
        registry.clone(),
        events.clone(),
    ));

    let mut jobs = vec![
        tokio::spawn(calendars.run()),
        tokio::spawn(service::inbox::wake(api.clone())),
        tokio::spawn(local_jobs.clone().run()),
    ];
    local_jobs.add_handler(gmail::CLASSIFY, Arc::new(classify::GmailJobs::new(&api)));
    let mail = messages::Store::new(db.clone());
    for mailbox in gmail::open_all(config, &mail, &local_jobs, &events) {
        jobs.push(tokio::spawn(mailbox.run()));
    }
    match time_tracking::TimeTracking::open(config, hub.clone(), db.clone(), timezone) {
        Ok(Some(t)) => jobs.push(tokio::spawn(Arc::new(t).run())),
        Ok(None) => {}
        Err(e) => tracing::warn!(error = %format!("{e:#}"), "time tracking unavailable"),
    }
    if let Some(k) = knowledge {
        // Knowledge writes (ADR 0040): sent through the hub's Notion
        // clients, retried in the background.
        k.attach_writer(Arc::new(knowledge::NotionKnowledge::new(hub.clone())));
        jobs.push(k.clone().spawn_writes());
        jobs.push(k.spawn(
            Arc::new(knowledge::NotionKnowledge::new(hub.clone())),
            registry.clone(),
        ));
    }
    let accounts = accounts(config);
    let refresher = {
        let (hub, db) = (hub.clone(), db.clone());
        tokio::spawn(async move {
            loop {
                if let Err(e) = refresh_registry(&hub, &accounts, &db, &registry).await {
                    tracing::warn!(error = %e, "registry refresh failed; keeping the last one");
                }
                tokio::time::sleep(REGISTRY_REFRESH).await;
            }
        })
    };
    let flusher = tokio::spawn(async move {
        loop {
            tokio::time::sleep(OUTBOX_FLUSH).await;
            hub.flush_all(false).await;
        }
    });
    jobs.extend([refresher, flusher, syncer]);
    Ok((api, jobs))
}

fn db_path(config: &Config) -> PathBuf {
    config.hub.data_dir.join("atrium.sqlite")
}

fn init_logging(format: LogFormat) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    // Logs go to stderr so CLI output (e.g. a new token) stays clean on
    // stdout; journald collects both.
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr);
    match format {
        LogFormat::Text => builder.init(),
        // journald adds its own timestamps.
        LogFormat::Json => builder.json().flatten_event(true).without_time().init(),
    }
}

/// Resolves on SIGTERM (systemd stop) or Ctrl-C.
async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            tracing::error!(error = %e, "cannot listen for Ctrl-C");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(e) => {
                tracing::error!(error = %e, "cannot listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => tracing::info!("received Ctrl-C, shutting down"),
        () = terminate => tracing::info!("received SIGTERM, shutting down"),
    }
}

fn check_config(config: &Config, path: &Path) -> ExitCode {
    let report = checks::check(config, path);
    for w in &report.warnings {
        eprintln!("warning: {w}");
    }
    for e in &report.errors {
        eprintln!("error: {e}");
    }
    if report.errors.is_empty() {
        println!("config ok: {}", path.display());
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

async fn serve(config: Config, config_path: &Path) -> anyhow::Result<()> {
    checks::validate_bind(config.hub.bind).map_err(anyhow::Error::msg)?;
    let report = checks::check(&config, config_path);
    for w in report.warnings.iter().chain(&report.errors) {
        tracing::warn!("{w}");
    }

    std::fs::create_dir_all(&config.hub.data_dir)
        .with_context(|| format!("creating {}", config.hub.data_dir.display()))?;
    let db = Db::open(&db_path(&config))?;
    migrate(&db)?;
    let (api, background) = start_api(&config, config_path, &db)?;

    // Subscribe links (ADR 0039) on their own listener, which serves
    // nothing else and may face the internet (with TLS).
    if let Some(feeds) = config.calendars.as_ref().and_then(|c| c.feeds.clone()) {
        let (cals, data_dir) = (api.calendars.clone(), config.hub.data_dir.clone());
        tokio::spawn(async move {
            if let Err(e) = calendar::feeds::serve(feeds, &data_dir, cals).await {
                tracing::error!(error = %format!("{e:#}"), "subscribe links stopped");
            }
        });
    }

    let listener = tokio::net::TcpListener::bind(config.hub.bind)
        .await
        .with_context(|| format!("binding {}", config.hub.bind))?;
    tracing::info!(
        addr = %config.hub.bind,
        version = env!("CARGO_PKG_VERSION"),
        "Atrium hub listening"
    );
    let events = api.events.clone();
    axum::serve(listener, router(Some(api)))
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            // Open event streams would otherwise keep the server waiting.
            events.close();
        })
        .await?;
    // A write cut off here keeps its outbox lease and idempotency key, and
    // the next run reconciles it.
    for job in background {
        job.abort();
    }
    drop(db);
    tracing::info!("Atrium hub stopped");
    Ok(())
}

fn print_registry(reg: &Registry) {
    println!("targets (writable, mapped task databases):");
    for t in &reg.targets {
        println!(
            "  {}:{}/{}  {}{}",
            t.container.connector,
            t.container.account,
            t.container.container_id,
            t.project
                .as_deref()
                .map(|p| format!("{p} · "))
                .unwrap_or_default(),
            t.name
        );
    }
    println!("projects:");
    for p in &reg.projects {
        println!(
            "  {:<24} {} ({} targets)",
            p.id,
            p.name,
            p.task_containers.len()
        );
    }
    println!("people:");
    for p in &reg.people {
        println!("  {:<24} {}", p.id, p.name);
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<ExitCode> {
    let args = Args::parse();
    init_logging(args.log_format);

    if let Some(Command::Verify { file }) = &args.command {
        let report = atrium_store::verify(file)?;
        println!(
            "ok: {} ({} migrations: {})",
            file.display(),
            report.migrations.len(),
            report.migrations.join(", ")
        );
        return Ok(ExitCode::SUCCESS);
    }

    // Signing in happens on a machine with a browser, without the hub's config.
    if let Some(Command::Gmail(cmd @ gmail::GmailCommand::SignIn { .. })) = args.command {
        gmail::run(cmd, None, None).await?;
        return Ok(ExitCode::SUCCESS);
    }

    if let Some(Command::Openapi) = &args.command {
        println!("{}", serde_json::to_string_pretty(ops::document())?);
        return Ok(ExitCode::SUCCESS);
    }

    let config = Config::load(&args.config)?;
    if args.check_config {
        return Ok(check_config(&config, &args.config));
    }

    match args.command {
        None | Some(Command::Serve) => serve(config, &args.config).await?,
        Some(Command::Backup { dir, keep }) => {
            let path = db_path(&config);
            tokio::task::spawn_blocking(move || backup::run(&path, &dir, keep, chrono::Utc::now()))
                .await??;
        }
        Some(Command::Verify { .. } | Command::Openapi) => unreachable!("handled above"),
        Some(Command::Notion(cmd)) => {
            std::fs::create_dir_all(&config.hub.data_dir)
                .with_context(|| format!("creating {}", config.hub.data_dir.display()))?;
            let db = Db::open(&db_path(&config))?;
            notion::Hub::open(config, &args.config, db)?
                .run(cmd)
                .await?;
        }
        Some(Command::Registry) => {
            std::fs::create_dir_all(&config.hub.data_dir)
                .with_context(|| format!("creating {}", config.hub.data_dir.display()))?;
            let db = Db::open(&db_path(&config))?;
            migrate(&db)?;
            let accounts = accounts(&config);
            let hub = notion::Hub::open(config, &args.config, db.clone())?;
            let reg = refresh_registry(&hub, &accounts, &db, &RwLock::default()).await?;
            print_registry(&reg);
        }
        Some(Command::Token(cmd)) => {
            std::fs::create_dir_all(&config.hub.data_dir)
                .with_context(|| format!("creating {}", config.hub.data_dir.display()))?;
            let db = Db::open(&db_path(&config))?;
            migrate(&db)?;
            tokens::run(&config, &db, cmd)?;
        }
        Some(Command::Tasks(cmd)) => {
            std::fs::create_dir_all(&config.hub.data_dir)
                .with_context(|| format!("creating {}", config.hub.data_dir.display()))?;
            let db = Db::open(&db_path(&config))?;
            migrate(&db)?;
            tasks::run(cmd, config, &args.config, db).await?;
        }
        Some(Command::Calendar(cmd)) => {
            std::fs::create_dir_all(&config.hub.data_dir)
                .with_context(|| format!("creating {}", config.hub.data_dir.display()))?;
            let db = Db::open(&db_path(&config))?;
            migrate(&db)?;
            let timezone = checks::timezone(&config).map_err(anyhow::Error::msg)?;
            let hub = Arc::new(notion::Hub::open(config.clone(), &args.config, db.clone())?);
            let saved = Registry::load(&db)?.unwrap_or_default();
            hub.connector().set_directory(saved.directory());
            let registry = Arc::new(RwLock::new(saved));
            let cals = calendar::Calendars::open(
                &config,
                hub,
                meetings::Cache::new(db.clone()),
                outbox::Outbox::new(db.clone()),
                registry,
                timezone,
            )?;
            calendar::run(cmd, Arc::new(cals)).await?;
        }
        Some(Command::Time(cmd)) => {
            std::fs::create_dir_all(&config.hub.data_dir)
                .with_context(|| format!("creating {}", config.hub.data_dir.display()))?;
            let db = Db::open(&db_path(&config))?;
            migrate(&db)?;
            let timezone = checks::timezone(&config).map_err(anyhow::Error::msg)?;
            let hub = Arc::new(notion::Hub::open(config.clone(), &args.config, db.clone())?);
            let tt = time_tracking::TimeTracking::open(&config, hub, db, timezone)?
                .context("the config has no time_tracking section")?;
            time_tracking::run(cmd, Arc::new(tt)).await?;
        }
        Some(Command::Gmail(cmd)) => {
            std::fs::create_dir_all(&config.hub.data_dir)
                .with_context(|| format!("creating {}", config.hub.data_dir.display()))?;
            let db = Db::open(&db_path(&config))?;
            migrate(&db)?;
            gmail::run(cmd, Some(&config), Some(db)).await?;
        }
        Some(Command::Kb(cmd)) => {
            std::fs::create_dir_all(&config.hub.data_dir)
                .with_context(|| format!("creating {}", config.hub.data_dir.display()))?;
            let db = Db::open(&db_path(&config))?;
            migrate(&db)?;
            knowledge::Knowledge::open(db, &config)?
                .run(cmd, &config, &args.config)
                .await?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[tokio::test]
    async fn health_reports_ok() {
        let res = router(None)
            .oneshot(Request::get("/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = res.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["status"], "ok");
    }

    #[test]
    fn migrations_apply() {
        let db = Db::open_in_memory().unwrap();
        migrate(&db).unwrap();
        migrate(&db).unwrap();
    }

    #[test]
    fn cli_parses() {
        use clap::CommandFactory;
        Args::command().debug_assert();
        let args = Args::try_parse_from([
            "atrium-hub",
            "--config",
            "/etc/atrium/hub.yaml",
            "backup",
            "--dir",
            "/var/lib/atrium/backups",
        ])
        .unwrap();
        assert!(matches!(
            args.command,
            Some(Command::Backup { keep: 14, .. })
        ));
    }
}
