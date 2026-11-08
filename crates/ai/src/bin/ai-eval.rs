//! Scores `guess_task_properties` per provider on the eval set.
//!
//! cargo run -p lifehub-ai --bin ai-eval -- --providers ollama,codex
//!
//! `openai` needs the key in the env var named by `--openai-key-env`.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, bail};
use clap::Parser;
use lifehub_ai::LlmProvider;
use lifehub_ai::eval::{self, EvalSet, FIELDS};
use lifehub_ai::providers::{
    CodexCliProvider, DEFAULT_OLLAMA_MODEL, DEFAULT_OLLAMA_URL, DEFAULT_OPENAI_MODEL,
    OllamaProvider, OpenAiProvider,
};
use lifehub_ai::router::Router;

#[derive(Parser)]
#[command(about = "Score guess_task_properties per provider")]
struct Args {
    /// Comma-separated: ollama, codex, openai.
    #[arg(long, default_value = "ollama,codex")]
    providers: String,
    /// Eval folder with registry.yaml and cases/.
    #[arg(long)]
    dir: Option<PathBuf>,
    /// Only cases whose id contains this.
    #[arg(long)]
    filter: Option<String>,
    #[arg(long, default_value = DEFAULT_OLLAMA_URL)]
    ollama_url: String,
    #[arg(long, default_value = DEFAULT_OLLAMA_MODEL)]
    ollama_model: String,
    #[arg(long, default_value = "codex", env = "LIFEHUB_CODEX_BIN")]
    codex_bin: String,
    #[arg(long, default_value = DEFAULT_OPENAI_MODEL)]
    codex_model: String,
    #[arg(long, default_value = DEFAULT_OPENAI_MODEL)]
    openai_model: String,
    #[arg(long, default_value = "LIFEHUB_OPENAI_API_KEY")]
    openai_key_env: String,
    /// Print every wrong field.
    #[arg(long, short)]
    verbose: bool,
}

fn provider(args: &Args, name: &str) -> anyhow::Result<Arc<dyn LlmProvider>> {
    Ok(match name {
        "ollama" => Arc::new(OllamaProvider::new(&args.ollama_url, &args.ollama_model)),
        "codex" => Arc::new(CodexCliProvider::new(
            Some(&args.codex_bin),
            Some(&args.codex_model),
        )),
        "openai" => {
            let key = std::env::var(&args.openai_key_env)
                .with_context(|| format!("{} is not set", args.openai_key_env))?;
            Arc::new(
                OpenAiProvider::new(&args.openai_model, key).with_reasoning_effort(Some("none")),
            )
        }
        other => bail!("unknown provider {other}"),
    })
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let dir = args.dir.clone().unwrap_or_else(eval::default_dir);
    let set = EvalSet::load(&dir)?;
    println!("{} cases from {}\n", set.cases.len(), dir.display());

    let mut rows = Vec::new();
    for name in args
        .providers
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let p = provider(&args, name)?;
        if !p.available().await {
            println!("{name}: unavailable, skipped\n");
            continue;
        }
        let router = Router::new(vec![p]);
        let runs = eval::run(&set, &router, args.filter.as_deref()).await?;
        for r in &runs {
            match &r.result {
                Err(e) => println!("  {name} {}: ERROR {e}", r.case_id),
                Ok(fields) if args.verbose => {
                    for f in fields.iter().filter(|f| !f.ok) {
                        println!("  {name} {}: {} = {}", r.case_id, f.field, f.got);
                    }
                }
                Ok(_) => {}
            }
        }
        rows.push((name.to_string(), eval::summarise(&runs)));
    }

    println!();
    print!("{:<8}", "provider");
    for f in FIELDS {
        print!("{f:>10}");
    }
    println!(
        "{:>9}{:>8}{:>10}{:>10}{:>10}",
        "overall", "errors", "mean", "p50", "max"
    );
    for (name, s) in &rows {
        print!("{name:<8}");
        for (_, acc) in &s.field_accuracy {
            print!("{:>9.0}%", acc * 100.0);
        }
        println!(
            "{:>8.0}%{:>8}{:>9.1}s{:>9.1}s{:>9.1}s",
            s.overall * 100.0,
            s.errors,
            s.mean_latency.as_secs_f32(),
            s.p50_latency.as_secs_f32(),
            s.max_latency.as_secs_f32()
        );
    }
    Ok(())
}
