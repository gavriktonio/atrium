//! Hand a task off to an agent in T3 (ADR 0023, 0025): `handoff:` in
//! `edge.yaml` (where this machine's repositories are), the repository key
//! a folder's remotes give, the branch a code task gets, and the agent's
//! first message. The models and the `t3` command are the Start chat
//! popup's (`chat:`).

use atrium_core::api::{HandoffPlace, TaskBody, TaskItem};
use atrium_core::inbox::{InboxItem, MeetingNote};
use atrium_core::suggestion::{Action, Origin};
use serde::{Deserialize, Serialize};

use crate::chat::ChatModel;

pub use atrium_core::api::HandoffMode as Mode;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HandoffSettings {
    /// Folders for projects on this machine, ahead of the repository
    /// the project names on the hub.
    pub targets: Vec<HandoffTarget>,
    /// The folder of T3's own "No project" project; a leading `~/` is the
    /// home folder.
    pub no_project: String,
    /// Folders whose git repositories (one and two levels down) this
    /// machine offers for hand-offs, when they are T3 projects.
    pub roots: Vec<String>,
}

impl Default for HandoffSettings {
    fn default() -> Self {
        let roots: &[&str] = if cfg!(windows) {
            &["~/Projects", "~/source/repos", "C:/Projects", "D:/Projects"]
        } else {
            &["~/Projects"]
        };
        Self {
            targets: Vec::new(),
            no_project: "~/.t3/scratch".into(),
            roots: roots.iter().map(|r| (*r).to_owned()).collect(),
        }
    }
}

/// One project's T3 project: a repository, worked on in new worktrees.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandoffTarget {
    /// The Atrium project id (`projects.list`).
    pub project: String,
    /// The folder of the T3 project; a leading `~/` is the home folder.
    pub path: String,
    /// The branch, tag or commit new worktrees start from.
    #[serde(default = "default_base")]
    pub base: String,
}

fn default_base() -> String {
    "main".into()
}

impl HandoffSettings {
    pub fn validate(&self) -> Result<(), String> {
        if self.no_project.trim().is_empty() {
            return Err("handoff.no_project is empty".into());
        }
        for (i, t) in self.targets.iter().enumerate() {
            if t.project.trim().is_empty() || t.path.trim().is_empty() || t.base.trim().is_empty() {
                return Err(format!(
                    "handoff.targets[{i}] needs a project, path and base"
                ));
            }
            if self.targets[..i].iter().any(|o| o.project == t.project) {
                return Err(format!("handoff.targets: {:?} is listed twice", t.project));
            }
        }
        Ok(())
    }

    pub fn target(&self, project: Option<&str>) -> Option<&HandoffTarget> {
        let project = project?;
        self.targets.iter().find(|t| t.project == project)
    }
}

/// A git remote as a repository key, the way T3 names repositories:
/// host and path, lower case, without scheme, user, port or `.git`
/// (`github.com/gavriktonio/atrium`). Azure DevOps SSH remotes get their
/// HTTPS form (`dev.azure.com/org/project/_git/repo`).
pub fn repo_key(remote: &str) -> Option<String> {
    let r = remote.trim();
    let (host, path) = if let Some(rest) = r.split_once("://").map(|(_, rest)| rest) {
        let (host, path) = rest.split_once('/')?;
        (host, path)
    } else {
        // scp-like: git@github.com:owner/name.git
        let (host, path) = r.split_once(':')?;
        if host.contains('/') || host.contains('\\') || host.len() == 1 {
            return None; // a local path (`C:\…`, `../x`)
        }
        (host, path)
    };
    let host = host
        .rsplit('@')
        .next()?
        .split(':')
        .next()?
        .to_ascii_lowercase();
    let path = path
        .trim_matches('/')
        .trim_end_matches(".git")
        .to_ascii_lowercase();
    if host.is_empty() || path.is_empty() {
        return None;
    }
    if host == "ssh.dev.azure.com" || host == "vs-ssh.visualstudio.com" {
        let parts: Vec<&str> = path.split('/').collect();
        if let [_v3, org, project, repo] = parts[..] {
            return Some(format!("dev.azure.com/{org}/{project}/_git/{repo}"));
        }
    }
    Some(format!("{host}/{path}"))
}

/// The places among `places` for `repo`, shortest path first.
pub fn place_for<'a>(places: &'a [HandoffPlace], repo: &str) -> Option<&'a HandoffPlace> {
    places
        .iter()
        .filter(|p| p.repo == repo)
        .min_by_key(|p| p.path.len())
}

/// What the Hand off popup sends.
#[derive(Debug, Clone, Deserialize)]
pub struct StartHandoff {
    pub task_ref: String,
    /// A `label` from `chat.models`.
    pub model: String,
    #[serde(default)]
    pub mode: Mode,
    #[serde(default)]
    pub note: String,
    /// Keep T3's tools layer for a model that has a `lite_provider`.
    #[serde(default = "yes")]
    pub t3_tools: bool,
    /// The project's name as the app shows it, for the first message.
    #[serde(default)]
    pub project_name: Option<String>,
    /// Another machine's id (`handoff.machines`); none or this machine's
    /// starts here.
    #[serde(default)]
    pub machine: Option<String>,
    /// The repository to run in; none runs in No project.
    #[serde(default)]
    pub repo: Option<String>,
}

/// What the popup shows when a hand-off has started.
#[derive(Debug, Clone, Serialize)]
pub struct HandoffStarted {
    /// Opens the thread.
    pub link: Option<String>,
    /// Asked of another machine: its job on the hub, and the machine's
    /// label; the thread follows as a `handoff:changed` event.
    pub job: Option<i64>,
    pub machine: Option<String>,
    /// The worktree's branch, when the task has a target.
    pub branch: Option<String>,
    /// Started, but something after it failed (recording it on the hub).
    pub warning: Option<String>,
}

fn yes() -> bool {
    true
}

const SLUG_CHARS: usize = 40;
const TITLE_CHARS: usize = 60;

/// `title` as a branch-name part: lower case ASCII words joined by `-`, at
/// most 40 characters, cut at a word.
pub fn slug(title: &str) -> String {
    let mut out = String::new();
    for word in title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        let word = word.to_ascii_lowercase();
        let extra = if out.is_empty() { 0 } else { 1 };
        if out.len() + extra + word.len() > SLUG_CHARS {
            if out.is_empty() {
                out.push_str(&word[..SLUG_CHARS]);
            }
            break;
        }
        if extra == 1 {
            out.push('-');
        }
        out.push_str(&word);
    }
    out
}

/// The branch for a code task: `task/<key>-<slug>` (the ref's last part
/// without a key), with `-2`, `-3`, … while the name is `taken`: by the
/// repository's branches or the task's last recorded hand-off.
pub fn branch(task: &TaskItem, taken: &[&str]) -> String {
    let id = task.key.clone().unwrap_or_else(|| {
        let tail = task.task_ref.rsplit(':').next().unwrap_or_default();
        tail.chars()
            .filter(char::is_ascii_alphanumeric)
            .take(8)
            .collect()
    });
    let s = slug(&task.title);
    let mut name = format!("task/{}", id.to_ascii_lowercase());
    if !s.is_empty() {
        name = format!("{name}-{s}");
    }
    if !taken.contains(&name.as_str()) {
        return name;
    }
    (2u32..)
        .map(|n| format!("{name}-{n}"))
        .find(|b| !taken.contains(&b.as_str()))
        .expect("a free suffix")
}

/// The thread's title: the task's key and title, shortened.
pub fn title(task: &TaskItem) -> String {
    let line = match &task.key {
        Some(k) => format!("{k} {}", task.title.trim()),
        None => task.title.trim().to_owned(),
    };
    if line.chars().count() <= TITLE_CHARS {
        return line;
    }
    let cut: String = line.chars().take(TITLE_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

/// Where the agent works, as the first message describes it.
pub struct Workspace<'a> {
    /// The worktree's branch and its base; none in "No project".
    pub branch: Option<(&'a str, &'a str)>,
}

/// The agent's first message: the task, its body, the mode, how to close
/// the task, and the user's note.
pub fn first_message(
    task: &TaskItem,
    project: &str,
    body: Option<&TaskBody>,
    mode: Mode,
    at: &Workspace<'_>,
    note: &str,
) -> String {
    let key = task.key.as_deref().unwrap_or(&task.task_ref);
    let mut out = format!("You are working on {key} \"{}\"", task.title.trim());
    let mut facts = vec![project.to_owned()];
    if let Some(p) = task.priority {
        facts.push(format!("priority {}", serde_plain(&p)));
    }
    if let Some(d) = task.due {
        facts.push(format!("due {d}"));
    }
    out.push_str(&format!(" ({}).", facts.join(", ")));
    if let Some(url) = &task.url {
        out.push_str(&format!(" Notion: {url}"));
    }
    out.push_str("\n\n## Task\n");
    match body.map(|b| b.markdown.trim()).filter(|m| !m.is_empty()) {
        Some(md) => out.push_str(&format!("<task_body>\n{md}\n</task_body>\n")),
        None => out.push_str("The task has no notes.\n"),
    }
    out.push_str("\n## How to work\n");
    out.push_str(match mode {
        Mode::Plan => {
            "- Mode: plan first. Read what you need, then post a short plan and the questions you need answered, and wait for my reply before you change anything.\n"
        }
        Mode::Do => "- Mode: do it. Work through to a pull request; ask only if you are blocked.\n",
        Mode::Research => {
            "- Mode: research. Find out what the task needs and write your findings into the task body (`atrium tasks update ... --append`). Change no code.\n"
        }
    });
    match at.branch {
        Some((branch, base)) if mode != Mode::Research => out.push_str(&format!(
            "- You are in a new worktree on branch `{branch}`, from `{base}`. Commit there and open a pull request when the work is ready; don't merge it yourself.\n"
        )),
        Some((branch, _)) => out.push_str(&format!(
            "- You are in a new worktree on branch `{branch}`; you shouldn't need to commit.\n"
        )),
        None => {}
    }
    out.push_str(
        "- Ask your questions here in the thread, never in the task body. Once they are settled, append the decisions to the body.\n",
    );
    out.push_str(&format!(
        "- Read or change the task with the `atrium` CLI, by its key: `atrium tasks get {key}`.\n"
    ));
    out.push_str(&format!(
        "- When you write to me about a task, this one or another, name it by its title, linked to its Notion page ({}), not by its key.\n",
        match &task.url {
            Some(url) => format!("this one is [{}]({url})", task.title.trim()),
            None => "the `url` from `atrium tasks get`".to_owned(),
        }
    ));
    let finished = match mode {
        Mode::Research => "your findings are in the task body",
        _ if at.branch.is_some() => "the work is done and its pull request is merged",
        _ => "the work is done",
    };
    let name = task.title.trim();
    out.push_str(&format!(
        "\n## When it's finished\nWhen {finished}, ask me \"Mark “{name}” as done?\" with your question tool, with the options Yes and Not yet, so I get buttons. If you have no question tool, ask in plain text and wait. On Yes, run `atrium tasks update {key} --status done`. Don't change the task's status otherwise.\n"
    ));
    let note = note.trim();
    if !note.is_empty() {
        out.push_str(&format!("\n## Note from me\n{note}\n"));
    }
    out
}

/// What the Hand off popup sends for an inbox item (ADR 0030).
#[derive(Debug, Clone, Deserialize)]
pub struct StartItemHandoff {
    pub item: uuid::Uuid,
    /// A `label` from `chat.models`.
    pub model: String,
    /// What the user wants changed.
    #[serde(default)]
    pub comment: String,
    #[serde(default = "yes")]
    pub t3_tools: bool,
    /// Another machine's id; none or this machine's starts here.
    #[serde(default)]
    pub machine: Option<String>,
}

/// An inbox item's thread title: `Inbox:` and its title, shortened.
pub fn item_title(item: &InboxItem) -> String {
    let line = format!("Inbox: {}", item.title.trim());
    if line.chars().count() <= TITLE_CHARS {
        return line;
    }
    let cut: String = line.chars().take(TITLE_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

/// What an item would do, in words.
fn item_kind(action: &Action) -> &'static str {
    match action {
        Action::CreateTask(_) => "create a task",
        Action::UpdateTask { .. } => "change a task",
        Action::CreateEvent(_) => "create a calendar entry",
    }
}

/// Where an item came from, in words.
fn item_source(source: &Origin) -> String {
    match source {
        Origin::Capture(c) => {
            let at = [c.app_name.as_deref(), c.window_title.as_deref()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · ");
            let mut out = if at.is_empty() {
                "Captured.".to_owned()
            } else {
                format!("Captured from {at}.")
            };
            if !c.selection.trim().is_empty() {
                out.push_str(&format!(
                    "\n\n> {}",
                    c.selection.trim().replace('\n', "\n> ")
                ));
            }
            out
        }
        Origin::Email {
            from,
            subject,
            excerpt,
            link,
            ..
        } => {
            let mut out = format!(
                "An email{}{}.",
                from.as_ref()
                    .map(|f| format!(" from {f}"))
                    .unwrap_or_default(),
                subject
                    .as_ref()
                    .map(|s| format!(", “{s}”"))
                    .unwrap_or_default()
            );
            if let Some(l) = link {
                out.push_str(&format!(" {l}"));
            }
            if let Some(e) = excerpt.as_ref().filter(|e| !e.trim().is_empty()) {
                out.push_str(&format!("\n\n> {}", e.trim().replace('\n', "\n> ")));
            }
            out
        }
        Origin::Meeting { excerpt, .. } => {
            let mut out = "A meeting note.".to_owned();
            if let Some(e) = excerpt.as_ref().filter(|e| !e.trim().is_empty()) {
                out.push_str(&format!("\n\n> {}", e.trim().replace('\n', "\n> ")));
            }
            out
        }
        Origin::Agent { client } => format!("Proposed by {client}."),
    }
}

/// The first message for an inbox item handed off with the user's
/// comment: the item, where it came from, what to change, and to apply
/// only that with `atrium inbox complete`.
pub fn item_message(item: &InboxItem, comment: &str) -> String {
    if let Some(note) = &item.note {
        return note_message(item, note, comment);
    }
    let id = item.id;
    let title = item.title.trim();
    let kind = item
        .action
        .as_ref()
        .map_or("decide on a meeting note", item_kind);
    let mut out = format!(
        "An item in my Atrium Inbox is handed off to you: “{title}”. It would {kind}. Its id is `{id}`.\n"
    );
    if let Some(action) = &item.action {
        let json = serde_json::to_string_pretty(action).unwrap_or_default();
        out.push_str(&format!(
            "\n## The item\nWhat it would do, as `inbox.add` takes it:\n```json\n{json}\n```\n"
        ));
    }
    out.push_str(&format!(
        "\n## Where it came from\n{}\n",
        item_source(&item.source)
    ));
    out.push_str("\n## What I want changed\n");
    match comment.trim() {
        "" => out.push_str("Nothing: apply it as it is.\n"),
        c => out.push_str(&format!("{c}\n")),
    }
    out.push_str(&format!(
        "\n## How to work\n\
         - Apply this one item, changed as I asked, and nothing else. Read it with `atrium inbox get {id}`, then `atrium inbox complete {id} --set field=value` (fields of its action; for a task change, fields of `change`), or `--action-file` with the whole changed action. It keeps its kind.\n\
         - Don't create, change or delete anything else in Notion or the calendar. If something else should happen, add it to my Inbox with `atrium inbox add`.\n\
         - If what I asked is unclear, ask me here. If it can't be done, run `atrium inbox return {id} --reason \"...\"`.\n\
         - When you write to me about a task, name it by its title, linked to its Notion page (the `url` from `atrium tasks get`), not by its key.\n\
         \n## When it's finished\n\
         When `atrium inbox complete` answers with the item `done`, tell me in one line what was written, with its link (`write.url`).\n"
    ));
    out
}

/// The first message of a thread processing a meeting note: read it, add
/// one inbox item per action under the note, then complete it.
fn note_message(item: &InboxItem, note: &MeetingNote, comment: &str) -> String {
    let id = item.id;
    let key = &item.source_key;
    let mut about = vec![];
    if let Some(t) = note.started_at {
        about.push(format!("recorded {}", t.format("%Y-%m-%d %H:%M UTC")));
    }
    if let Some(m) = note.minutes {
        about.push(format!("{m} min"));
    }
    if !note.people.is_empty() {
        about.push(format!("with {}", note.people.join(", ")));
    }
    if let (Some(t), Some(u)) = (&note.meeting_title, &note.meeting_url) {
        about.push(format!("the calendar entry is [{t}]({u})"));
    }
    let mut out = format!(
        "A meeting note in my Atrium Inbox is yours to process: “{}”. Its id is `{id}`.\n\n{}\n\n## The summary\n{}\n",
        item.title.trim(),
        if about.is_empty() {
            String::new()
        } else {
            format!("{}.", about.join(", "))
        },
        note.summary.trim()
    );
    if !comment.trim().is_empty() {
        out.push_str(&format!(
            "\n## What I want you to look out for\n{}\n",
            comment.trim()
        ));
    }
    out.push_str(&format!(
        "\n## How to work\n\
         - Find every next step the meeting produced, whoever it is assigned to (me or someone else): things to do, changes to existing tasks, meetings to plan. Check what exists first (`atrium tasks list`, `atrium meetings list`), so a change to an existing task becomes a change, not a duplicate.\n\
         - Add one inbox item per next step with `--source-key {key}`, so they show under this note, and `--quote` with the passage of the summary it comes from, word for word, so I see why: `atrium inbox add task|change|event ... --source-key {key} --quote \"...\"`. One item, one action; leave out what is only information (findings, recommendations, open questions).\n\
         - Assign each task to the person the note names (`--assignee` with their person id from `atrium projects`; repeat for several). If the note names nobody, or the person isn't in `atrium projects`, leave it unassigned; a step nobody owns that plausibly falls to me is mine.\n\
         - Don't write anything to Notion or the calendar yourself: I decide on each item in the Inbox.\n\
         - The whole transcript is in OpenWhispr on my Mac (note `{}`), if the summary isn't enough; read it, never change it.\n\
         - If something is unclear, ask me here. If the note can't be processed, run `atrium inbox return {id} --reason \"...\"`.\n\
         \n## When it's finished\n\
         Run `atrium inbox complete {id}` (no changes): the note is ticked as processed. Then tell me in a few lines which items you added.\n",
        note.note_id
    ));
    out
}

/// A unit enum's serde name (`high`).
fn serde_plain<T: Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// Arguments for `t3 thread start` (message on stdin), in a new worktree
/// when `worktree` gives its base and branch. For T3's default model
/// (`t3_default`) they leave out the provider and model: T3 then starts
/// its default selection, with the effort set in T3 (the CLI has no
/// `--effort`).
pub fn t3_start_args(
    project: &str,
    model: &ChatModel,
    t3_tools: bool,
    t3_default: bool,
    title: &str,
    worktree: Option<(&str, &str)>,
) -> Vec<String> {
    let mut args = if t3_default {
        ["thread", "start", project, "-", "--title", title, "--json"]
            .map(str::to_owned)
            .to_vec()
    } else {
        crate::chat::t3_start_args(project, model, t3_tools, title)
    };
    if let Some((base, branch)) = worktree {
        args.extend(["--worktree", base, "--branch", branch].map(String::from));
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use atrium_core::model::Priority;

    fn task(key: Option<&str>, title: &str) -> TaskItem {
        TaskItem {
            task_ref: "notion:personal:db:415f1078-559c-816d".into(),
            key: key.map(str::to_owned),
            title: title.into(),
            status: None,
            status_option: None,
            priority: Some(Priority::High),
            due: None,
            project: Some("garden".into()),
            assignees: vec![],
            account: "personal".into(),
            writable: true,
            url: Some("https://app.notion.com/p/abc".into()),
            updated_at: "2026-11-11T10:00:00Z".parse().unwrap(),
            properties: Default::default(),
            thread: None,
            size: None,
            parent: None,
            subtasks: vec![],
            progress: None,
            next: None,
            blocked_by: vec![],
            blocking: vec![],
            blocked: false,
        }
    }

    #[test]
    fn an_inbox_item_is_handed_off_with_its_source_and_the_comment() {
        use atrium_core::inbox::{ItemKind, ItemState};
        use atrium_core::model::TaskDraft;
        let item = InboxItem {
            id: uuid::Uuid::nil(),
            kind: ItemKind::Suggestion,
            title: "Reply to Lena about the Q3 VAT return".into(),
            action: Some(Action::CreateTask(TaskDraft {
                title: "Reply to Lena about the Q3 VAT return".into(),
                ..TaskDraft::default()
            })),
            note: None,
            source: Origin::Email {
                message_id: "m1".into(),
                account: Some("personal".into()),
                thread_id: None,
                from: Some("Lena".into()),
                subject: Some("Q3 VAT return".into()),
                excerpt: Some("Could you send the invoice list?".into()),
                link: None,
            },
            source_key: "email:personal:m1".into(),
            guesses: vec![],
            state: ItemState::Ready,
            snoozed_until: None,
            steps: None,
            handoff: None,
            returned: None,
            account: None,
            added_by: "rules".into(),
            created_at: "2026-11-14T10:00:00Z".parse().unwrap(),
            decided_at: None,
            decided_by: None,
            result: None,
            feedback: None,
        };
        let m = item_message(&item, "Make it due Monday.");
        assert!(m.contains("It would create a task"), "{m}");
        assert!(m.contains("\"action\": \"create_task\""), "{m}");
        assert!(m.contains("An email from Lena, “Q3 VAT return”."), "{m}");
        assert!(m.contains("> Could you send the invoice list?"), "{m}");
        assert!(
            m.contains("## What I want changed\nMake it due Monday."),
            "{m}"
        );
        let id = uuid::Uuid::nil();
        assert!(
            m.contains(&format!("atrium inbox complete {id} --set")),
            "{m}"
        );
        assert!(m.contains(&format!("atrium inbox return {id}")), "{m}");
        assert!(item_message(&item, " ").contains("Nothing: apply it as it is."));
        assert_eq!(
            item_title(&item),
            "Inbox: Reply to Lena about the Q3 VAT return"
        );
    }

    #[test]
    fn a_meeting_note_is_handed_off_to_be_processed_into_items() {
        use atrium_core::inbox::{ItemKind, ItemState};
        let item = InboxItem {
            id: uuid::Uuid::nil(),
            kind: ItemKind::MeetingNote,
            title: "Harbor weekly".into(),
            action: None,
            note: Some(MeetingNote {
                note_id: "b5277eb5".into(),
                meeting_title: Some("Weekly sync".into()),
                meeting_url: Some("https://www.notion.so/abc".into()),
                title: "Harbor weekly".into(),
                minutes: Some(30),
                people: vec!["Sam".into()],
                summary: "- Sam sends the berth prices by Friday".into(),
                ..MeetingNote::default()
            }),
            source: Origin::Meeting {
                note_id: "b5277eb5".into(),
                event_id: None,
                excerpt: None,
            },
            source_key: "note:b5277eb5".into(),
            guesses: vec![],
            state: ItemState::Ready,
            snoozed_until: None,
            steps: None,
            handoff: None,
            returned: None,
            account: None,
            added_by: "edge".into(),
            created_at: "2026-11-14T10:00:00Z".parse().unwrap(),
            decided_at: None,
            decided_by: None,
            result: None,
            feedback: None,
        };
        let m = item_message(&item, "");
        let id = uuid::Uuid::nil();
        assert!(
            m.contains(
                "30 min, with Sam, the calendar entry is [Weekly sync](https://www.notion.so/abc)."
            ),
            "{m}"
        );
        assert!(m.contains("- Sam sends the berth prices by Friday"), "{m}");
        assert!(m.contains("--source-key note:b5277eb5"), "{m}");
        // Next steps for other people go to the Inbox too, assigned to them.
        assert!(m.contains("whoever it is assigned to"), "{m}");
        assert!(m.contains("`--assignee`"), "{m}");
        assert!(!m.contains("asks of me"), "{m}");
        assert!(
            m.contains(&format!("Run `atrium inbox complete {id}` (no changes)")),
            "{m}"
        );
        assert!(!m.contains("look out for"), "{m}");
    }

    #[test]
    fn slugs_are_short_lower_case_words() {
        assert_eq!(
            slug("Fix the gutter & paint the fence before winter!"),
            "fix-the-gutter-paint-the-fence-before"
        );
        assert_eq!(slug("Été 2026"), "t-2026");
        assert_eq!(slug("—"), "");
        assert_eq!(slug(&"x".repeat(60)).len(), SLUG_CHARS);
    }

    #[test]
    fn branches_are_named_after_the_key_and_count_up() {
        let t = task(Some("TAS-42"), "Fix the gutter");
        let first = branch(&t, &[]);
        assert_eq!(first, "task/tas-42-fix-the-gutter");
        let second = format!("{first}-2");
        assert_eq!(branch(&t, &[&first]), second);
        assert_eq!(branch(&t, &[&first, &second]), format!("{first}-3"));
        // A branch left by a hand-off the hub never recorded is skipped too.
        assert_eq!(branch(&t, &["task/other", &first]), second);
        assert_eq!(branch(&t, &["task/other"]), first);
        assert_eq!(branch(&task(None, "Hi"), &[]), "task/415f1078-hi");
    }

    #[test]
    fn targets_are_checked_and_found_by_project() {
        let s: HandoffSettings =
            serde_yaml_ng::from_str("targets:\n  - { project: atrium, path: ~/Projects/atrium }\n")
                .unwrap();
        assert_eq!(s.target(Some("atrium")).unwrap().base, "main");
        assert_eq!(s.no_project, "~/.t3/scratch");
        assert!(s.roots.contains(&"~/Projects".to_owned()));
        assert!(s.target(Some("life")).is_none());
        assert!(s.target(None).is_none());
        s.validate().unwrap();
        let mut twice = s.clone();
        twice.targets.push(twice.targets[0].clone());
        assert!(twice.validate().unwrap_err().contains("twice"));
        twice.targets[1].path = " ".into();
        assert!(twice.validate().is_err());
    }

    #[test]
    fn the_first_message_says_how_to_work_and_how_to_finish() {
        let t = task(Some("TAS-42"), "Fix the gutter");
        let body: TaskBody = serde_json::from_value(serde_json::json!({
            "ref": "r", "markdown": "Use the ladder.\n", "editable": true, "version": "v"
        }))
        .unwrap();
        let at = Workspace {
            branch: Some(("task/tas-42-fix-the-gutter", "main")),
        };
        let m = first_message(&t, "Garden", Some(&body), Mode::Plan, &at, " Be brief ");
        assert!(m.starts_with(
            "You are working on TAS-42 \"Fix the gutter\" (Garden, priority high). Notion: https://app.notion.com/p/abc"
        ), "{m}");
        assert!(m.contains("<task_body>\nUse the ladder.\n</task_body>"));
        assert!(m.contains("plan first"));
        assert!(m.contains("branch `task/tas-42-fix-the-gutter`, from `main`"));
        assert!(m.contains("pull request is merged, ask me \"Mark “Fix the gutter” as done?\""));
        assert!(m.contains(
            "this one is [Fix the gutter](https://app.notion.com/p/abc)), not by its key"
        ));
        assert!(m.contains("`atrium tasks update TAS-42 --status done`"));
        assert!(m.ends_with("## Note from me\nBe brief\n"));

        let scratch = Workspace { branch: None };
        let m = first_message(&t, "Life", None, Mode::Research, &scratch, "");
        assert!(m.contains("The task has no notes."));
        assert!(m.contains("When your findings are in the task body"));
        assert!(!m.contains("worktree"));
        assert!(!m.contains("Note from me"));
    }

    #[test]
    fn remotes_become_repository_keys() {
        for (remote, key) in [
            (
                "https://github.com/gavriktonio/Atrium.git",
                "github.com/gavriktonio/atrium",
            ),
            (
                "git@github.com:gavriktonio/atrium.git",
                "github.com/gavriktonio/atrium",
            ),
            ("ssh://git@github.com:22/me/x/", "github.com/me/x"),
            (
                "https://TransRealities@dev.azure.com/TransRealities/VOPUS/_git/VOPUS",
                "dev.azure.com/transrealities/vopus/_git/vopus",
            ),
            (
                "git@ssh.dev.azure.com:v3/TransRealities/VOPUS/VOPUS",
                "dev.azure.com/transrealities/vopus/_git/vopus",
            ),
        ] {
            assert_eq!(repo_key(remote).as_deref(), Some(key), "{remote}");
        }
        assert_eq!(repo_key("C:\\Projects\\x"), None);
        assert_eq!(repo_key("../x"), None);
        let places = vec![
            HandoffPlace {
                repo: "a".into(),
                path: "/long/path/a".into(),
            },
            HandoffPlace {
                repo: "a".into(),
                path: "/a".into(),
            },
        ];
        assert_eq!(place_for(&places, "a").unwrap().path, "/a");
        assert!(place_for(&places, "b").is_none());
    }

    #[test]
    fn worktrees_add_their_base_and_branch() {
        let model = crate::chat::ChatSettings::default().models[0].clone();
        let args = t3_start_args("/r", &model, true, false, "T", Some(("main", "task/x")));
        assert_eq!(
            &args[args.len() - 4..],
            ["--worktree", "main", "--branch", "task/x"]
        );
        assert!(args.contains(&"--model".to_owned()));
        let plain = t3_start_args("/r", &model, true, false, "T", None);
        assert!(!plain.contains(&"--worktree".to_owned()));
    }

    #[test]
    fn t3s_default_model_starts_without_naming_it() {
        let chat = crate::chat::ChatSettings::default();
        let opus = chat.model("Opus").unwrap();
        assert!(chat.is_t3_default(opus, true));
        assert!(!chat.is_t3_default(chat.model("Sol").unwrap(), true));
        let args = t3_start_args("/r", opus, true, true, "T", Some(("main", "task/x")));
        assert!(!args.contains(&"--provider".to_owned()));
        assert!(!args.contains(&"--model".to_owned()));
        assert_eq!(&args[..4], ["thread", "start", "/r", "-"]);
        assert!(args.ends_with(&["--worktree", "main", "--branch", "task/x"].map(String::from)));
        // Without T3's tools it runs on another provider, which T3's default isn't.
        let qwen = crate::chat::ChatModel {
            label: "Opus".into(),
            lite_provider: Some("piLite".into()),
            ..opus.clone()
        };
        assert!(!chat.is_t3_default(&qwen, false));
        let mut off = chat.clone();
        off.t3.default_model.clear();
        assert!(!off.is_t3_default(opus, true));
    }
}
