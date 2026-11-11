//! Developer CLI for the knowledge base.
//!
//! cargo run -p atrium-kb --bin kb-dev -- ingest-dir docs/
//! cargo run -p atrium-kb --bin kb-dev -- search "embedding fallback"

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::Context;
use atrium_ai::Embedder;
use atrium_ai::embed::{self, MockEmbedder, OllamaEmbedder};
use atrium_core::context::{KnowledgeBase, SearchQuery};
use atrium_kb::Kb;
use atrium_store::Db;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(about = "Atrium knowledge base dev tool")]
struct Args {
    /// SQLite file (created if missing).
    #[arg(long, default_value = "data/kb-dev.sqlite")]
    db: PathBuf,
    /// Hub config file; its `kb` section picks the embedders.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Without --config: `ollama` (local Qwen3-Embedding), `mock` or `none`.
    #[arg(long, default_value = "ollama")]
    embedder: String,
    #[arg(long, default_value = "http://127.0.0.1:11434")]
    ollama_url: String,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Upsert every Markdown file under a folder; delete vanished ones.
    IngestDir {
        dir: PathBuf,
        #[arg(long, default_value = "markdown")]
        source: String,
        #[arg(long)]
        project: Option<String>,
    },
    /// Hybrid search.
    Search {
        query: String,
        #[arg(long, default_value_t = 10)]
        limit: usize,
        #[arg(long)]
        project: Option<String>,
        /// Repeatable.
        #[arg(long)]
        source: Vec<String>,
    },
    /// Embed chunks that have no vector yet.
    Backfill,
    Stats,
}

fn embedder(args: &Args) -> anyhow::Result<Option<Arc<dyn Embedder>>> {
    if let Some(path) = &args.config {
        let cfg = atrium_core::config::Config::load(path)?;
        return Ok(Some(embed::from_config(cfg.kb.as_ref(), cfg.ai.as_ref())?));
    }
    Ok(match args.embedder.as_str() {
        "ollama" => Some(Arc::new(
            OllamaEmbedder::new(
                "ollama",
                &args.ollama_url,
                embed::DEFAULT_OLLAMA_MODEL,
                &embed::space_id(embed::DEFAULT_MODEL, embed::DEFAULT_DIMENSIONS),
                embed::DEFAULT_DIMENSIONS,
            )
            .with_query_instruction(embed::query_instruction_for(embed::DEFAULT_MODEL)),
        )),
        "mock" => Some(Arc::new(MockEmbedder::new(256))),
        "none" => None,
        other => anyhow::bail!("unknown embedder {other}"),
    })
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    if let Some(parent) = args.db.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let db = Db::open(&args.db).with_context(|| format!("open {}", args.db.display()))?;
    let kb = Kb::open(db, embedder(&args)?)?;

    match &args.cmd {
        Cmd::IngestDir {
            dir,
            source,
            project,
        } => {
            let start = Instant::now();
            let r =
                atrium_kb::ingest::ingest_markdown_dir(&kb, dir, source, project.as_ref()).await?;
            let s = kb.stats().await?;
            println!(
                "upserted {}, deleted {} in {:.1}s; {} documents, {} chunks, {} embedded ({})",
                r.upserted,
                r.deleted,
                start.elapsed().as_secs_f32(),
                s.documents,
                s.chunks,
                s.embedded,
                s.space.as_deref().unwrap_or("keyword only")
            );
        }
        Cmd::Search {
            query,
            limit,
            project,
            source,
        } => {
            let start = Instant::now();
            let hits = kb
                .search(&SearchQuery {
                    text: query.clone(),
                    limit: *limit,
                    project: project.clone(),
                    sources: source.clone(),
                    exclude_projects: Vec::new(),
                })
                .await?;
            for (i, h) in hits.iter().enumerate() {
                println!(
                    "{:>2}. {:.4}  {}  [{}]",
                    i + 1,
                    h.score,
                    h.title,
                    h.document_id
                );
                println!("    {}", h.snippet.replace('\n', " "));
            }
            println!("{} hits in {} ms", hits.len(), start.elapsed().as_millis());
        }
        Cmd::Backfill => println!("embedded {} chunks", kb.backfill_embeddings().await?),
        Cmd::Stats => println!("{:?}", kb.stats().await?),
    }
    Ok(())
}
