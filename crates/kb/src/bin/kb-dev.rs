//! Developer CLI for the knowledge base.
//!
//! cargo run -p atrium-kb --bin kb-dev -- ingest-dir docs/
//! cargo run -p atrium-kb --bin kb-dev -- search "embedding fallback"
//! cargo run -p atrium-kb --bin kb-dev -- eval                 # search quality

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

#[path = "kb-dev/eval.rs"]
mod eval;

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
    /// Search quality: recall@k, MRR and failing cases from a cases file.
    /// Runs keyword-only, and hybrid too when the embedder answers. Exits 1
    /// when a mode is below its threshold. Ignores --db.
    Eval {
        #[arg(long, default_value = concat!(env!("CARGO_MANIFEST_DIR"), "/evals/cases.json"))]
        cases: PathBuf,
        /// Markdown corpus, ingested into a fresh in-memory knowledge base.
        #[arg(long, default_value = concat!(env!("CARGO_MANIFEST_DIR"), "/evals/corpus"))]
        corpus: PathBuf,
        /// Evaluate an existing database file instead of the corpus. It is
        /// copied first (SQLite backup) and never written.
        #[arg(long, conflicts_with = "corpus")]
        database: Option<PathBuf>,
        /// Override the suite's thresholds for every mode.
        #[arg(long)]
        min_recall: Option<f64>,
        #[arg(long)]
        min_mrr: Option<f64>,
    },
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
    if let Cmd::Eval {
        cases,
        corpus,
        database,
        min_recall,
        min_mrr,
    } = &args.cmd
    {
        let override_gate = (min_recall.is_some() || min_mrr.is_some()).then(|| eval::Gate {
            recall: min_recall.unwrap_or(0.0),
            mrr: min_mrr.unwrap_or(0.0),
        });
        let ok = run_eval(&args, cases, corpus, database.as_deref(), override_gate).await?;
        std::process::exit(if ok { 0 } else { 1 });
    }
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
        Cmd::Eval { .. } => unreachable!("handled above"),
    }
    Ok(())
}

/// Builds the knowledge base (corpus or a copy of `database`), then runs the
/// suite keyword-only and, if the embedder answers, hybrid. Returns whether
/// every gated mode met its threshold.
async fn run_eval(
    args: &Args,
    cases: &std::path::Path,
    corpus: &std::path::Path,
    database: Option<&std::path::Path>,
    override_gate: Option<eval::Gate>,
) -> anyhow::Result<bool> {
    let suite = eval::Suite::load(cases)?;
    let mut embedder = embedder(args)?;
    if let Some(e) = &embedder
        && let Err(err) = e.embed_query("probe").await
    {
        println!(
            "hybrid: skipped, embedder for {} did not answer: {err}",
            e.space()
        );
        embedder = None;
    }

    // A copy of an existing file, so the eval never migrates or writes it.
    let _copy_dir;
    let db = match database {
        Some(path) => {
            anyhow::ensure!(path.is_file(), "{} does not exist", path.display());
            let dir = std::env::temp_dir().join(format!("kb-eval-{}", std::process::id()));
            std::fs::create_dir_all(&dir)?;
            let copy = dir.join("kb.sqlite");
            Db::open(path)
                .and_then(|src| src.backup_to(&copy))
                .with_context(|| format!("copy {}", path.display()))?;
            _copy_dir = TempDir(dir);
            Db::open(&copy)?
        }
        None => Db::open_in_memory()?,
    };

    let start = Instant::now();
    let hybrid = match &embedder {
        Some(e) => Some(Kb::open(db.clone(), Some(e.clone()))?),
        None => None,
    };
    let keyword = Kb::open(db, None)?;
    if database.is_none() {
        let n = eval::ingest_corpus(hybrid.as_ref().unwrap_or(&keyword), corpus).await?;
        if let Some(kb) = &hybrid {
            kb.backfill_embeddings().await?;
        }
        println!(
            "corpus: {n} documents from {} in {:.1}s",
            corpus.display(),
            start.elapsed().as_secs_f32()
        );
    }
    if let Some(kb) = &hybrid {
        let s = kb.stats().await?;
        println!(
            "embedded {} of {} chunks in {}",
            s.embedded,
            s.chunks,
            s.space.as_deref().unwrap_or("?")
        );
    }

    let mut ok = true;
    let mut modes = vec![("keyword".to_string(), "keyword only".to_string(), &keyword)];
    if let (Some(kb), Some(e)) = (&hybrid, &embedder) {
        modes.push((e.space().to_string(), format!("hybrid ({})", e.space()), kb));
    }
    for (mode, label, kb) in modes {
        let report = eval::run(kb, &suite, &mode).await?;
        eval::print(&report, &label);
        let gate = override_gate.or_else(|| suite.thresholds.get(&mode).copied());
        ok &= eval::check(&report, gate);
    }
    Ok(ok)
}

/// Removes a scratch directory when dropped.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
