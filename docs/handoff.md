# Hand off to T3

Give a task to an agent in T3 from the Atrium app, on any device: open the
task and press **Hand off** (or `H`, or ⌘K → *Hand off to T3…*). Pick
the machine, the agent and the mode, where it works, add a note if you
like, and **Start** (⌘↩). The decisions are
[ADR 0023](adr/0023-hand-off-to-t3.md), [0024](adr/0024-hand-off-amendments.md)
and [0025](adr/0025-hand-off-to-other-machines.md).

| | |
|---|---|
| Ways in | **Hand off** in the task pane, `H` on a row or the open task, ⌘K; on every device, the phone included |
| Machines | Every desktop with the Atrium app and T3; the one you are on by default, on a phone the one used last |
| Agents | That machine's Start chat models (`chat.models`, [Chat from a capture](chat.md#settings)) |
| Effort | T3's default model (Opus) runs at the effort set in T3, High; [the others](#effort) at their provider's default |
| Modes | **Plan first** (the default), Do it, Research |
| Where | The project's repository, when that machine has it as a T3 project, in a new worktree; otherwise T3's No project |
| Afterwards | **Open in T3** on the task, on every device |
| From a shell | `atrium handoff machines`, `atrium handoff start <key> [--machine --model --mode --note --wait]` |
| Code | `apps/edge/app/src/handoff.rs`, `apps/edge/app/src/machine.rs`, `apps/edge/client/src/handoff.rs`, `apps/edge/ui/app/handoff.js`, `apps/hub/src/handoffs.rs`, `apps/hub/src/service/handoff.rs` |

```mermaid
sequenceDiagram
  actor U as You
  participant P as Atrium app (phone or another desktop)
  participant H as Hub
  participant M as Atrium app on the machine
  participant T as T3 (t3 CLI)
  participant A as Agent
  M->>H: every minute: handoff.machines.report (models, repositories, last used)
  U->>P: Hand off: machine, agent, mode, where, note
  P->>H: tasks.handoff.request
  H-->>M: handoff.changed (pending)
  M->>H: handoff.jobs.claim
  M->>H: tasks.get, tasks.body, projects.list
  M->>T: t3 thread start <folder> - --worktree main --branch task/<key>-<slug>
  T->>A: the first message
  M->>T: t3 thread show (the thread's link)
  M->>H: handoff.jobs.finish (thread) and tasks.update status in_progress
  H-->>P: handoff.changed (started): a toast
  A->>U: plan and questions in the thread
  A->>U: when merged: "Mark “Fix the gutter” as done?" [Yes] [Not yet]
  A->>H: on Yes: atrium tasks update TAS-42 --status done
```

On the machine you are on, the app starts the thread itself, without a
job, and records it with `tasks.handoff`. It doesn't bring T3 forward;
the toast says the thread started.

## What the agent is told
The first message has the task's key, title, project, priority, due date
and Notion link, its notes inside `<task_body>`, then how to work:

- **Plan first**: post a short plan and the questions it needs answered,
  and wait for your reply before changing anything.
- **Do it**: work through to a pull request, and ask only if blocked.
- **Research**: write the findings into the task's notes, change no code.
- In a worktree: commit on its branch and open a pull request, never
  merge it.
- Name tasks by their title, linked to their Notion page, never by key
  (TAS-42 is for the `atrium` commands).
- Ask questions in the thread, never in the task's notes; once they are
  settled, append the decisions to the notes.
- When the work is done and merged (Research: when the findings are in
  the notes), ask "Mark “Fix the gutter” as done?" with its question tool and the
  options Yes and Not yet, so T3 shows buttons. On Yes, run
  `atrium tasks update TAS-42 --status done`. Don't change the status
  otherwise.

Your note comes last. The app sets the task in progress once, when the
thread starts, and doesn't change it after that.

## Settings
Settings → Capture and keys → **Hand off to T3**: each project's
repository and base branch, kept on the hub for every device. A project
with a repository works in it, in a new worktree on `task/<key>-<slug>`
(`task/tas-42-fix-the-gutter`; when that branch exists already, the next
free `-2`, `-3`), on whichever machine has it. The list under it says
which machines have each repository, and the field suggests the ones
they offer. From a shell: `atrium projects repo atrium github.com/me/atrium --base main`.

Other tasks, and tasks without a project, run in T3's own **No project**
(`handoff.no_project`, `~/.t3/scratch` by default), without a worktree.

Each machine offers the git repositories one and two levels under
`handoff.roots` that are T3 projects. A repository is named by its remote,
lower case, without scheme, user or `.git`: `github.com/me/atrium`,
`dev.azure.com/org/project/_git/repo`. In `edge.yaml`:

```yaml
handoff:
  roots: [~/Projects]                # Windows: also ~/source/repos, C:/Projects, D:/Projects
  no_project: ~/.t3/scratch
  targets:                           # optional: a folder for a project on this machine
    - { project: garden, path: ~/Projects/garden, base: main }
```

A `targets` folder wins on its machine, and gives the project its
repository on the hub once if it has none. Each folder must be a T3
project:

```sh
~/.t3/bin/t3 project add ~/Projects/atrium --title "Atrium"
```

### A new machine
1. Install T3 Code and the Atrium app, and pair the app
   ([pairing](components/edge.md#pairing-a-device)); its token needs
   `tasks:write` for the accounts it hands off for.
2. Add its repositories to T3 (`t3 project add`).
3. Install the `atrium` CLI and the skill for its agents
   ([clients](clients.md)), so they can read the task and mark it done.
4. Within a minute it shows in the popup and in `atrium handoff machines`.

## Effort
`t3 thread start` can't choose an effort yet
([pingdotgg/t3code#29863](https://github.com/pingdotgg/t3code/issues/29863)),
but a thread started without `--provider` and `--model` gets T3's default
model with its options, effort included. So a hand-off to the model named
by `chat.t3.default_model` (Opus by default) leaves both out, and runs at
the effort set in T3. Hand-offs to other models name theirs and run at
their provider's default effort.

On each machine, set T3 → Settings → default model to **Opus 5.5, High**.
A T3 project with its own default model uses that instead (T3 → Settings
→ Projects → the project → Model). When the thread starts, the app checks
the model it runs on. If T3's default is another model, the thread runs on
that one, the toast warns, and the hub records that model.

## Inbox items
An inbox item can be handed off too ([ADR 0030](adr/0030-inbox-items.md)):
**Hand off** on the item, or `H` with it open. The popup has the machine
and the agent, no mode and no place, and **What should change**. The
agent works in No project. Its first message has the item's action as
JSON, where it came from and your comment, and tells it to apply that one
item, changed as asked, with `atrium inbox complete <id> --set
field=value`, or to give it back with `atrium inbox return`. The item
leaves the Inbox once the thread has started (`inbox.handoff`); from
another device or for another machine it goes through a job
(`inbox.handoff.request`), whose finish records the thread on the item.
The toast has **Open in T3**.

## Open in T3
The hub keeps the thread of each hand-off (`tasks.handoff`), and every
task it returns carries the latest one as `thread`. The task pane shows
**Open in T3** for it on every device, the phone included, and ⌘K has
*Open its T3 thread*. Both open the thread's `https://app.t3.codes/…`
link. From a shell: `atrium tasks get TAS-42 | jq .thread`.

## Troubleshooting
- **"T3's default model on … is …, not Opus"**: T3's default model on that
  machine is another one. Set it in T3 → Settings, or set
  `chat.t3.default_model` in `edge.yaml` to the label of the model that is
  T3's default.
- **"… does not exist"**: the project's folder is wrong; fix it in
  Settings → Hand off to T3.
- **A `t3` error about the project**: the folder is not a T3 project
  (`t3 project add`, above). About the provider or model: see
  [Chat from a capture](chat.md#troubleshooting).
- **A `t3` error about the branch**: the app skips the repository's
  local `task/…` branches and the last recorded one, so this means a
  remote-only branch or a folder git couldn't read. Delete the branch, or
  hand off again.
- **"Started in T3, but the hub did not record the thread"**: the hub was
  unreachable or refused it. The thread runs; the task has no Open in T3
  button. Hand off again later, or open the thread from T3.
- **No Hand off button**: it is only on tasks in writable accounts.
- **"No machine … is online"**: no Atrium app with T3 reported in the
  last three minutes. Open the app on a desktop; `atrium handoff
  machines` shows when each last reported.
- **A machine is missing a repository**: it offers only folders under
  `handoff.roots` that are T3 projects, and looks again every ten
  minutes (or when the app starts).
- **"T3 could not prepare the thread on …"**: T3 started the thread but
  couldn't make its worktree (open the thread for the reason). When the
  base branch isn't checked out in that clone, the app starts from
  `origin/<base>` instead.
- **"… could not start it: …"**: the other machine's `t3` error, or "the
  machine did not pick it up" after ten minutes (its app isn't running
  or can't reach the hub).

## Related
- [Chat from a capture](chat.md): the models, `t3` and Pi setup
- [Atrium app](components/edge.md#the-dashboard), [Hub](components/hub.md#hand-offs)
