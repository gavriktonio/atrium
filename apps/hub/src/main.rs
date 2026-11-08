//! lifehub hub: the always-on service on the VPS.

mod backup;
mod checks;
mod notion;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use axum::{Json, Router, routing::get};
use clap::{Parser, Subcommand, ValueEnum};
use lifehub_core::config::Config;
use lifehub_store::{Db, outbox};
use serde::Serialize;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(version, about = "lifehub hub service")]
struct Args {
    /// Path to the hub config file.
    #[arg(long, env = "LIFEHUB_CONFIG", default_value = "config/local.yaml")]
    config: PathBuf,
    /// Log format: `text` for terminals, `json` for journald.
    #[arg(long, env = "LIFEHUB_LOG_FORMAT", default_value = "text")]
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
    /// Inspect Notion and send task writes through the outbox.
    #[command(subcommand)]
    Notion(notion::NotionCommand),
}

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

fn router() -> Router {
    Router::new().route("/health", get(health))
}

fn db_path(config: &Config) -> PathBuf {
    config.hub.data_dir.join("lifehub.sqlite")
}

fn init_logging(format: LogFormat) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let builder = tracing_subscriber::fmt().with_env_filter(filter);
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
    db.migrate(outbox::MIGRATIONS)?;
    db.migrate(notion::MIGRATIONS)?;

    let listener = tokio::net::TcpListener::bind(config.hub.bind)
        .await
        .with_context(|| format!("binding {}", config.hub.bind))?;
    tracing::info!(
        addr = %config.hub.bind,
        version = env!("CARGO_PKG_VERSION"),
        "lifehub hub listening"
    );
    // Background workers added later should watch the same shutdown signal.
    axum::serve(listener, router())
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    drop(db);
    tracing::info!("lifehub hub stopped");
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<ExitCode> {
    let args = Args::parse();
    init_logging(args.log_format);

    if let Some(Command::Verify { file }) = &args.command {
        let report = lifehub_store::verify(file)?;
        println!(
            "ok: {} ({} migrations: {})",
            file.display(),
            report.migrations.len(),
            report.migrations.join(", ")
        );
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
        Some(Command::Verify { .. }) => unreachable!("handled above"),
        Some(Command::Notion(cmd)) => {
            std::fs::create_dir_all(&config.hub.data_dir)
                .with_context(|| format!("creating {}", config.hub.data_dir.display()))?;
            let db = Db::open(&db_path(&config))?;
            notion::Hub::open(config, &args.config, db)?
                .run(cmd)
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
        let res = router()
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
        Db::open_in_memory()
            .unwrap()
            .migrate(outbox::MIGRATIONS)
            .unwrap();
    }

    #[test]
    fn cli_parses() {
        use clap::CommandFactory;
        Args::command().debug_assert();
        let args = Args::try_parse_from([
            "lifehub-hub",
            "--config",
            "/etc/lifehub/hub.yaml",
            "backup",
            "--dir",
            "/var/lib/lifehub/backups",
        ])
        .unwrap();
        assert!(matches!(
            args.command,
            Some(Command::Backup { keep: 14, .. })
        ));
    }
}
