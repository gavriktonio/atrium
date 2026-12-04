//! `atrium-discord`: the work Discord bot (ADR 0040). An agent on the
//! owner's ChatGPT subscription (a Codex app-server, with none of Codex's
//! own tools) whose one tool, `atrium`, the bot runs: the atrium CLI with a
//! hub token that reaches only the work account (and, in the owner's own DM,
//! with the owner's wider token when one is configured).
//!
//! ```text
//! atrium-discord run              connect to Discord and answer (the service)
//! atrium-discord check            check the config, the secrets, Codex's login and the model's tools
//! atrium-discord ask <text>       one turn as the owner in a DM, without Discord (to check a setup)
//! atrium-discord dm list|approve|deny <user id>
//! ```

mod agent;
mod bot;
mod codex;
mod config;
mod prompt;
mod store;
mod text;
mod tool;

use std::path::PathBuf;

use anyhow::Context;
use clap::{Parser, Subcommand};
use serenity::Client;

use crate::config::{Access, Config};
use crate::store::{DmAccess, Store};

#[derive(Parser)]
#[command(name = "atrium-discord", version, about = "Atrium's work Discord bot")]
struct Cli {
    #[arg(
        long,
        env = "ATRIUM_DISCORD_CONFIG",
        default_value = "/etc/atrium-discord/discord.yaml",
        global = true
    )]
    config: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Connect to Discord and answer.
    Run,
    /// Check the config, the secrets, Codex's login and the model's tools.
    Check,
    /// Ask the agent once, as the owner in a DM (with the owner's token
    /// when one is configured), and print the reply and its CLI calls:
    /// checks the whole path (Codex, the CLI, the hub) without Discord.
    /// Deletes are listed, not run.
    Ask {
        text: String,
        /// Ask as the owner in the server instead: the work token.
        #[arg(long)]
        server: bool,
    },
    /// Who may DM the bot.
    #[command(subcommand)]
    Dm(DmCommand),
}

#[derive(Subcommand)]
enum DmCommand {
    List,
    Approve { user_id: u64 },
    Deny { user_id: u64 },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    // Logs go to stderr; `ask` prints the reply on stdout.
    let json = matches!(cli.command, Command::Run);
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "info,serenity=warn".into());
    let logs = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr);
    if json {
        logs.json().init();
    } else {
        logs.init();
    }

    let config = Config::load(&cli.config)?;
    match cli.command {
        Command::Run => run(config).await,
        Command::Check => check(config).await,
        Command::Ask { text, server } => ask(config, &text, server).await,
        Command::Dm(c) => dm(&config, c),
    }
}

/// Checks the secrets and creates the agent's empty working folder.
fn prepare(config: &Config) -> anyhow::Result<()> {
    config.check_env()?;
    std::fs::create_dir_all(config.work_dir())
        .with_context(|| format!("creating {}", config.work_dir().display()))
}

/// The tools the model may report: the bot's own, and Codex's
/// `request_user_input`, which the bot refuses.
const EXPECTED_TOOLS: &[&str] = &["atrium", "request_user_input"];

/// `check`: the config, the secrets, Codex's login, and which tools the
/// model says it has (run it after every Codex update).
async fn check(config: Config) -> anyhow::Result<()> {
    prepare(&config)?;
    codex::check_login(&config).await?;
    let codex = codex::Codex::new(config.clone());
    let run = agent::answer(
        &codex,
        &config,
        Access::Work,
        "You are being checked by your operator. Answer plainly.",
        None,
        "List the exact name of every tool or function you can call, one per line, and nothing \
         else. Do not call any of them.",
        true,
    )
    .await;
    if let Some(f) = &run.failure {
        anyhow::bail!("the agent did not answer: {f}");
    }
    let reply = run.reply.unwrap_or_default();
    let tools = codex::listed_tools(&reply);
    let extra: Vec<&String> = tools
        .iter()
        .filter(|t| !EXPECTED_TOOLS.contains(&t.as_str()))
        .collect();
    println!("the model reports these tools: {}", tools.join(", "));
    if !extra.is_empty() || !run.calls.is_empty() {
        anyhow::bail!(
            "unexpected tools {extra:?}: a Codex update may have added one; switch it off in \
             DISABLED_FEATURES or the catalog patch before running the bot"
        );
    }
    println!("ok: {}", config.state_dir.display());
    Ok(())
}

async fn run(config: Config) -> anyhow::Result<()> {
    prepare(&config)?;
    let store = Store::open(&config.db_path())?;
    let token = std::env::var(&config.discord.token_env)?;
    let handler = bot::Handler::new(config, store);
    let mut client = Client::builder(token.trim(), bot::intents())
        .event_handler(handler)
        .await
        .context("setting up the Discord client")?;
    let shards = client.shard_manager.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        shards.shutdown_all().await;
    });
    #[cfg(unix)]
    {
        let shards = client.shard_manager.clone();
        tokio::spawn(async move {
            use tokio::signal::unix::{SignalKind, signal};
            if let Ok(mut term) = signal(SignalKind::terminate()) {
                term.recv().await;
                tracing::info!("stopping");
                shards.shutdown_all().await;
            }
        });
    }
    client.start().await.context("the Discord connection")?;
    Ok(())
}

async fn ask(config: Config, text: &str, server: bool) -> anyhow::Result<()> {
    prepare(&config)?;
    let speaker = prompt::Speaker {
        user_id: config.discord.owner,
        username: "owner",
        display_name: "Owner",
        dm: !server,
    };
    let access = config.access(speaker.user_id, speaker.dm);
    eprintln!(
        "# access: {}",
        match access {
            Access::Work => "the work token",
            Access::Owner => "the owner's token",
        }
    );
    let prompt = prompt::turn(&config, &speaker, text);
    let codex = codex::Codex::new(config.clone());
    let run = agent::answer(
        &codex,
        &config,
        access,
        &prompt::instructions(access),
        None,
        &prompt,
        true,
    )
    .await;
    for call in &run.calls {
        eprintln!("# {} ({})", tool::display(&call.args), call.outcome);
    }
    for args in &run.confirms {
        eprintln!("# would ask to confirm: {}", tool::display(args));
    }
    eprintln!(
        "# tokens: {} in ({} cached), {} out",
        run.input_tokens, run.cached_tokens, run.output_tokens
    );
    if let Some(f) = &run.failure {
        anyhow::bail!("the answer failed: {f}");
    }
    println!("{}", run.reply.unwrap_or_default());
    Ok(())
}

fn dm(config: &Config, command: DmCommand) -> anyhow::Result<()> {
    let store = Store::open(&config.db_path())?;
    match command {
        DmCommand::List => {
            for u in store.dm_users()? {
                let status = match u.status {
                    DmAccess::Approved => "approved",
                    DmAccess::Denied => "denied",
                    DmAccess::Pending | DmAccess::Unknown => "pending",
                };
                println!("{}\t{status}\t{}", u.user_id, u.name);
            }
        }
        DmCommand::Approve { user_id } => store.decide_dm(user_id, None, true)?,
        DmCommand::Deny { user_id } => store.decide_dm(user_id, None, false)?,
    }
    Ok(())
}
