//! lifehub hub: the always-on service on the VPS.

use std::path::PathBuf;

use anyhow::Context;
use axum::{Json, Router, routing::get};
use clap::Parser;
use lifehub_core::config::Config;
use lifehub_store::{Db, Migration};
use serde::Serialize;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(version, about = "lifehub hub service")]
struct Args {
    /// Path to the hub config file.
    #[arg(long, env = "LIFEHUB_CONFIG", default_value = "config/local.yaml")]
    config: PathBuf,
}

const MIGRATIONS: &[Migration] = &[Migration {
    name: "hub/0001_audit_log",
    sql: "CREATE TABLE audit_log (
              id INTEGER PRIMARY KEY,
              at TEXT NOT NULL DEFAULT (datetime('now')),
              connector TEXT NOT NULL,
              action TEXT NOT NULL,
              target TEXT,
              detail TEXT
          );",
}];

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

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let config = Config::load(&args.config)?;

    std::fs::create_dir_all(&config.hub.data_dir)
        .with_context(|| format!("creating {}", config.hub.data_dir.display()))?;
    let db = Db::open(&config.hub.data_dir.join("lifehub.sqlite"))?;
    db.migrate(MIGRATIONS)?;

    let listener = tokio::net::TcpListener::bind(config.hub.bind).await?;
    tracing::info!(addr = %config.hub.bind, "lifehub hub listening");
    axum::serve(listener, router()).await?;
    Ok(())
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
        Db::open_in_memory().unwrap().migrate(MIGRATIONS).unwrap();
    }
}
