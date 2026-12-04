//! Running the atrium CLI for the agent. The agent has no tools of its
//! own: it asks for CLI calls in its answer and the bot runs them here
//! ([`crate::agent`]).
//!
//! There is no shell: the arguments go to the CLI as they are, and the CLI
//! runs with a cleared environment that holds only the hub URL and one hub
//! token: the bot's work token, or the owner's in the owner's own DM
//! ([`Access`]). [`check`] allows the commands and operations the bot
//! serves, refuses anything that could read local files, send the token
//! elsewhere or change the hub's settings, and holds deletes until the
//! person confirms them in Discord.

use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::config::{Access, Config};

/// The CLI's commands the bot may run. The others need scopes the bot's
/// token lacks (`inbox`, `suggest`, `suggestions`, `handoff`) or never end
/// (`events`).
const COMMANDS: &[&str] = &[
    "today",
    "tasks",
    "projects",
    "people",
    "database",
    "search",
    "meetings",
    "calendars",
    "ops",
    "call",
    "spec",
    "help",
    "--help",
    "--version",
];

/// Operations `atrium call` may run: the reads and writes the shortcuts
/// cover. Not `projects.update` (archives, a project's repository for
/// hand-offs) or anything outside the work scopes.
const CALL_OPS: &[&str] = &[
    "tasks.today",
    "tasks.list",
    "tasks.review",
    "tasks.get",
    "tasks.body",
    "tasks.create",
    "tasks.update",
    "projects.list",
    "people.list",
    "databases.get",
    "sync.status",
    "meetings.list",
    "meetings.get",
    "meetings.body",
    "meetings.create",
    "meetings.update",
    "calendar.status",
    "knowledge.search",
    "openapi.get",
];

/// Operations that delete: run only after the person confirms.
const DELETE_OPS: &[&str] = &["tasks.delete", "meetings.delete"];

/// `projects` subcommands that change the hub's own settings.
const PROJECT_WRITES: &[&str] = &["archive", "restore", "repo"];

/// Most output kept from one call.
const MAX_OUTPUT: usize = 60_000;

/// What to do with a call the agent asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Run,
    /// A delete: ask the person first.
    Confirm,
    Refuse(String),
}

/// Whether the CLI may run these arguments.
pub fn check(args: &[String]) -> Verdict {
    let refuse = Verdict::Refuse;
    let Some(first) = args.first() else {
        return refuse(
            "give the CLI's arguments, e.g. [\"today\", \"--format\", \"table\"]".into(),
        );
    };
    if first == "atrium" {
        return refuse("leave out the leading \"atrium\": give only its arguments".into());
    }
    if !COMMANDS.contains(&first.as_str()) {
        return refuse(format!(
            "`atrium {first}` is not available here; use one of: {}",
            COMMANDS[..COMMANDS.len() - 3].join(", ")
        ));
    }
    for a in args {
        let flag = a.split('=').next().unwrap_or(a);
        // Options that pick another hub or token, or read a local file.
        if flag.starts_with("--url")
            || flag.starts_with("--token")
            || flag.starts_with("--keychain")
            || (flag.starts_with("--") && flag.ends_with("-file"))
        {
            return refuse(format!(
                "{flag} is not available here: there is no file system; pass text with --body \
                 or --append"
            ));
        }
    }
    let second = args.get(1).map(String::as_str).unwrap_or("");
    match first.as_str() {
        "projects" if PROJECT_WRITES.contains(&second) => refuse(format!(
            "`atrium projects {second}` changes Atrium's own settings; the owner does that in \
             the Atrium app"
        )),
        "tasks" | "meetings" if second == "delete" => Verdict::Confirm,
        "call" if DELETE_OPS.contains(&second) => Verdict::Confirm,
        "call" if !CALL_OPS.contains(&second) => refuse(format!(
            "`atrium call {second}` is not available here; use one of: {}",
            CALL_OPS.join(", ")
        )),
        _ => Verdict::Run,
    }
}

/// Runs the CLI (after [`check`]) with the hub token for `access` and
/// returns whether it succeeded and what it printed, with the exit code
/// when it failed.
pub async fn run_cli(config: &Config, access: Access, args: &[String]) -> (bool, String) {
    let token = std::env::var(config.token_env(access)).unwrap_or_default();
    let child = Command::new(&config.atrium.cli)
        .args(args)
        .env_clear()
        .env("ATRIUM_URL", &config.atrium.url)
        .env("ATRIUM_TOKEN", token)
        // No keychain or token file: the token above or nothing.
        .env("ATRIUM_KEYCHAIN_SERVICE", "atrium-discord-none")
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .current_dir(config.work_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return (false, format!("the atrium CLI did not start: {e}")),
    };
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let timeout = Duration::from_secs(config.atrium.timeout_secs);
    let run = async {
        tokio::join!(
            read_capped(stdout, MAX_OUTPUT),
            read_capped(stderr, MAX_OUTPUT / 4),
            child.wait()
        )
    };
    let ((mut text, cut), (stderr, _), status) = match tokio::time::timeout(timeout, run).await {
        Ok(r) => r,
        Err(_) => return (false, format!("the atrium CLI took over {timeout:?}")),
    };
    let code = status.ok().and_then(|s| s.code()).unwrap_or(-1);
    if !stderr.trim().is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(stderr.trim_end());
    }
    if cut {
        text.push_str("\n# output cut: narrow the query (--limit, --project, --text)");
    }
    if code != 0 {
        text = format!("exit code {code}\n{text}");
    }
    (code == 0, text)
}

/// Reads at most `cap` bytes and drains the rest, so the writer never
/// blocks and memory stays bounded. True when something was cut.
async fn read_capped<R: AsyncRead + Unpin>(r: Option<R>, cap: usize) -> (String, bool) {
    let Some(mut r) = r else {
        return (String::new(), false);
    };
    let mut kept = Vec::new();
    let mut buf = [0u8; 8192];
    let mut cut = false;
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = cap.saturating_sub(kept.len());
                kept.extend_from_slice(&buf[..n.min(room)]);
                cut |= n > room;
            }
        }
    }
    (String::from_utf8_lossy(&kept).into_owned(), cut)
}

/// A call as a person reads it: `atrium tasks delete VOP-12 ...`.
pub fn display(args: &[String]) -> String {
    let quoted: Vec<String> = args
        .iter()
        .map(|a| {
            if a.is_empty() || a.contains(char::is_whitespace) {
                format!("{a:?}")
            } else {
                a.clone()
            }
        })
        .collect();
    format!("atrium {}", quoted.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn ordinary_commands_run() {
        for a in [
            &["today", "--format", "table"][..],
            &["tasks", "list", "--project", "vopus", "--format", "table"],
            &[
                "tasks",
                "update",
                "VOP-12",
                "--expect-title",
                "multiplayer",
                "--append",
                "- [ ] Ask about --url handling",
            ],
            &["meetings", "list", "--days", "7"],
            &["projects"],
            &["projects", "--include-archived"],
            &["people", "Lena"],
            &["call", "tasks.get", "ref=VOP-12"],
            &["call", "meetings.update", "ref=x", "--body", "{}"],
            &["meetings", "body", "notion:work:c:1"],
            &["call", "meetings.body", "ref=notion:work:c:1"],
            &[
                "meetings",
                "update",
                "notion:work:c:1",
                "--append",
                "- Discord bot: add to meeting (from #general, Zak)",
                "--under",
                "Agenda",
            ],
            &["ops", "meetings"],
            &["--help"],
        ] {
            assert_eq!(check(&args(a)), Verdict::Run, "{a:?}");
        }
    }

    #[test]
    fn deletes_wait_for_a_confirmation() {
        for a in [
            &["tasks", "delete", "VOP-12", "--expect-title", "x"][..],
            &["meetings", "delete", "notion:work:c:1"],
            &["call", "tasks.delete", "ref=VOP-12"],
            &["call", "meetings.delete", "ref=x"],
        ] {
            assert_eq!(check(&args(a)), Verdict::Confirm, "{a:?}");
        }
    }

    #[test]
    fn other_hubs_tokens_and_files_are_refused() {
        for a in [
            &["today", "--url", "https://example.com"][..],
            &["today", "--url=https://example.com"],
            &["today", "--token-env", "HOME"],
            &["today", "--token-file", "/etc/atrium-discord/discord.env"],
            &["today", "--keychain-service", "x"],
            &[
                "tasks",
                "create",
                "--title",
                "x",
                "--body-file",
                "/etc/passwd",
            ],
            &["tasks", "update", "K", "--append-file=/etc/passwd"],
            &["call", "tasks.create", "--body-file", "/etc/passwd"],
            &["tasks", "delete", "K", "--token-file", "/x"],
        ] {
            assert!(matches!(check(&args(a)), Verdict::Refuse(_)), "{a:?}");
        }
    }

    #[test]
    fn commands_and_operations_outside_the_bot_are_refused() {
        for a in [
            &["inbox", "list"][..],
            &["handoff", "machines"],
            &["events"],
            &["suggest", "--title", "x"],
            &["projects", "archive", "vopus"],
            &["projects", "repo", "vopus", "--repo", "x"],
            &["call", "projects.update", "project=vopus"],
            &["call", "inbox.list"],
            &["call", "tasks.handoff.request", "ref=x"],
            &["atrium", "today"],
            &[],
        ] {
            assert!(matches!(check(&args(a)), Verdict::Refuse(_)), "{a:?}");
        }
    }

    #[test]
    fn calls_read_as_commands() {
        assert_eq!(
            display(&args(&[
                "tasks",
                "delete",
                "VOP-1",
                "--expect-title",
                "Fix it"
            ])),
            "atrium tasks delete VOP-1 --expect-title \"Fix it\""
        );
    }

    #[tokio::test]
    async fn output_is_capped_while_reading() {
        let data = vec![b'x'; 100_000];
        let (text, cut) = read_capped(Some(&data[..]), 1000).await;
        assert_eq!(text.len(), 1000);
        assert!(cut);
        let (text, cut) = read_capped(Some(&b"ok"[..]), 1000).await;
        assert_eq!((text.as_str(), cut), ("ok", false));
    }
}
