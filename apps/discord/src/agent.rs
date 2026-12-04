//! One answer: a Codex turn ([`crate::codex`]) whose calls of the `atrium`
//! tool the bot checks and runs ([`crate::tool`]). Deletes are not run
//! here: they come back as [`Run::confirms`] for the person to confirm in
//! Discord.

use crate::codex::{Codex, Tools};
use crate::config::{Access, Config};
use crate::tool::{self, Verdict};

/// One CLI call the agent asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub args: Vec<String>,
    /// `ran`, `failed`, `refused` or `confirm`.
    pub outcome: &'static str,
}

/// What one answer produced.
#[derive(Debug, Default)]
pub struct Run {
    /// The session to continue; None when it must not be continued.
    pub session: Option<String>,
    pub reply: Option<String>,
    pub calls: Vec<Call>,
    /// Deletes waiting for the person's confirmation.
    pub confirms: Vec<Vec<String>>,
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
    /// Why it failed, for the log; the person gets a short message.
    pub failure: Option<String>,
}

/// The bot's side of the `atrium` tool.
struct Cli<'a> {
    config: &'a Config,
    access: Access,
    calls: Vec<Call>,
    confirms: Vec<Vec<String>>,
}

impl Tools for Cli<'_> {
    async fn call(&mut self, args: Vec<String>) -> (bool, String) {
        let (outcome, ok, text) = match tool::check(&args) {
            Verdict::Run => match tool::run_cli(self.config, self.access, &args).await {
                (true, text) => ("ran", true, text),
                (false, text) => ("failed", false, text),
            },
            Verdict::Confirm => {
                self.confirms.push(args.clone());
                (
                    "confirm",
                    true,
                    "Not done yet: once you reply, the bot shows the person a Delete button. \
                     Tell them it waits for their confirmation."
                        .to_owned(),
                )
            }
            Verdict::Refuse(why) => ("refused", false, why),
        };
        self.calls.push(Call { args, outcome });
        (ok, text)
    }
}

/// Answers one message in a conversation (`session`, if it has one), its
/// CLI calls run with the hub token for `access`. `ephemeral` threads are
/// not kept (for checks).
pub async fn answer(
    codex: &Codex,
    config: &Config,
    access: Access,
    instructions: &str,
    session: Option<&str>,
    prompt: &str,
    ephemeral: bool,
) -> Run {
    let mut cli = Cli {
        config,
        access,
        calls: Vec::new(),
        confirms: Vec::new(),
    };
    let out = codex
        .turn(session, instructions, prompt, ephemeral, &mut cli)
        .await;
    Run {
        session: out.session,
        reply: out.reply,
        calls: cli.calls,
        confirms: cli.confirms,
        input_tokens: out.input_tokens,
        cached_tokens: out.cached_tokens,
        output_tokens: out.output_tokens,
        failure: out.failure,
    }
}
