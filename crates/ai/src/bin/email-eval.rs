//! Scores the email classifier (ADR 0033) on the invented eval set in
//! `crates/ai/evals/email/`, against the Mac's Ollama, without a scorer
//! head (every email that passes the rules goes to the models).
//!
//! cargo run -p atrium-ai --bin email-eval
//! cargo run -p atrium-ai --bin email-eval -- --filter two_asks --verbose

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::Context as _;
use atrium_ai::email::{
    Classifier, Context, Email, ItemKind, Leaf, Lesson, Models, PersonHint, ProjectHint, TaskHint,
};
use atrium_ai::eval::{OneOf, Registry, default_dir};
use atrium_ai::providers::DEFAULT_OLLAMA_URL;
use clap::Parser;
use serde::Deserialize;

#[derive(Parser)]
#[command(about = "Score the email classifier on the eval set")]
struct Args {
    /// Eval folder (with registry.yaml and email/).
    #[arg(long)]
    dir: Option<PathBuf>,
    /// Only cases whose id contains this.
    #[arg(long)]
    filter: Option<String>,
    #[arg(long, default_value = DEFAULT_OLLAMA_URL)]
    ollama_url: String,
    #[arg(long)]
    triage_model: Option<String>,
    #[arg(long)]
    extract_model: Option<String>,
    #[arg(long)]
    embed_model: Option<String>,
    /// Print each decision in full.
    #[arg(long, short)]
    verbose: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expected {
    actionable: bool,
    leaf: Vec<Leaf>,
    /// How many items: a number, or the range `[min, max]`.
    #[serde(default)]
    items: Option<OneOf<usize>>,
    /// The items' kinds, in any order; or a list of acceptable lists.
    #[serde(default)]
    kinds: Option<OneOf<Vec<ItemKind>>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    id: String,
    #[allow(dead_code, reason = "documents the case")]
    description: String,
    email: Email,
    /// What the user said about earlier emails (ADR 0034).
    #[serde(default)]
    lessons: Vec<Lesson>,
    expected: Expected,
}

fn load(dir: &Path) -> anyhow::Result<(Registry, Vec<TaskHint>, Vec<Case>)> {
    let reg: Registry =
        serde_yaml_ng::from_str(&std::fs::read_to_string(dir.join("registry.yaml"))?)?;
    let tasks: Vec<TaskHint> =
        serde_yaml_ng::from_str(&std::fs::read_to_string(dir.join("email/tasks.yaml"))?)?;
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir.join("email/cases"))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "yaml"))
        .collect();
    paths.sort();
    let cases = paths
        .iter()
        .map(|p| {
            serde_yaml_ng::from_str(&std::fs::read_to_string(p)?)
                .with_context(|| format!("{}", p.display()))
        })
        .collect::<anyhow::Result<_>>()?;
    Ok((reg, tasks, cases))
}

fn context(reg: &Registry, tasks: Vec<TaskHint>) -> anyhow::Result<Context> {
    let people: Vec<PersonHint> = reg
        .people
        .iter()
        .map(|p| PersonHint {
            id: p.id.clone(),
            name: p.name.clone(),
            emails: p.emails.clone(),
        })
        .collect();
    let me = people.iter().find(|p| p.id == reg.me).cloned();
    Ok(Context {
        addresses: me.as_ref().map(|m| m.emails.clone()).unwrap_or_default(),
        me,
        projects: reg
            .projects
            .iter()
            .map(|p| ProjectHint {
                id: p.id.clone(),
                name: p.name.clone(),
                aliases: p.aliases.clone(),
                keywords: p.keywords.clone(),
                people: p.people.clone(),
            })
            .collect(),
        people,
        tasks,
        timezone: Some(
            reg.timezone
                .parse()
                .map_err(|e| anyhow::anyhow!("timezone: {e}"))?,
        ),
        now: None,
        lessons: Vec::new(),
    })
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let dir = args.dir.clone().unwrap_or_else(default_dir);
    let (reg, tasks, cases) = load(&dir)?;
    let ctx = context(&reg, tasks)?;
    let classifier = Classifier::new(Models::new(
        &args.ollama_url,
        args.triage_model.as_deref(),
        args.extract_model.as_deref(),
        args.embed_model.as_deref(),
    ));
    if !classifier.available().await {
        anyhow::bail!(
            "Ollama at {} has no {}",
            args.ollama_url,
            classifier.models().extract.model()
        );
    }
    let (mut passed, mut total) = (0, 0);
    for case in cases
        .iter()
        .filter(|c| args.filter.as_ref().is_none_or(|f| c.id.contains(f)))
    {
        total += 1;
        let start = Instant::now();
        let ctx = Context {
            lessons: case.lessons.clone(),
            ..ctx.clone()
        };
        let d = match classifier.classify(&case.email, &ctx, None).await {
            Ok(d) => d,
            Err(e) => {
                println!("✗ {:<26} error: {e}", case.id);
                continue;
            }
        };
        let secs = start.elapsed().as_secs_f32();
        let x = &case.expected;
        let mut problems = Vec::new();
        if d.actionable != x.actionable {
            problems.push(format!(
                "actionable {} (want {})",
                d.actionable, x.actionable
            ));
        }
        if !x.leaf.contains(&d.leaf) {
            problems.push(format!("label {} (want {:?})", d.leaf, x.leaf));
        }
        if let Some(n) = &x.items {
            let ok = match n {
                OneOf::One(n) => d.items.len() == *n,
                OneOf::Many(r) => r.len() == 2 && (r[0]..=r[1]).contains(&d.items.len()),
            };
            if !ok {
                problems.push(format!("{} items", d.items.len()));
            }
        }
        if let Some(kinds) = &x.kinds {
            let sorted = |mut v: Vec<ItemKind>| {
                v.sort_by_key(|k| format!("{k:?}"));
                v
            };
            let got = sorted(d.items.iter().map(|i| i.kind).collect());
            let ok = match kinds {
                OneOf::One(want) => sorted(want.clone()) == got,
                OneOf::Many(wants) => wants.iter().any(|w| sorted(w.clone()) == got),
            };
            if !ok {
                problems.push(format!("kinds {got:?}"));
            }
        }
        let mark = if problems.is_empty() { "✓" } else { "✗" };
        if problems.is_empty() {
            passed += 1;
        }
        println!(
            "{mark} {:<26} {:<13} by {:<9} {:>2} items {:>5.1}s  {}",
            case.id,
            d.leaf.as_str(),
            d.by.as_str(),
            d.items.len(),
            secs,
            problems.join("; ")
        );
        if args.verbose {
            println!("    reason: {}", d.reason);
            for i in &d.items {
                println!(
                    "    - {:?} {:?} project {:?} due {:?} task {:?} start {:?}",
                    i.kind, i.title, i.project, i.due, i.task, i.start
                );
            }
        }
    }
    println!("\n{passed}/{total} cases right");
    Ok(())
}
