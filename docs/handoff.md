# Hand off to T3

Give a task to an agent in T3 from the Atrium app on the Mac: open the
task and press **Hand off** (or `H`, or ⌘K → *Hand off to T3…*). Pick
the agent and the mode, add a note if you like, and **Start in T3**
(⌘↩). The decision is [ADR 0023](adr/0023-hand-off-to-t3.md), amended by
[0024](adr/0024-hand-off-amendments.md); handing off to another machine is
proposed in [0025](adr/0025-hand-off-to-other-machines.md).

| | |
|---|---|
| Ways in | **Hand off** in the task pane, `H` on a row or the open task, ⌘K (the desktop only) |
| Agents | The Start chat models (`chat.models`, [Chat from a capture](chat.md#settings)) |
| Modes | **Plan first** (the default), Do it, Research |
| Where | The project's folder from Settings, in a new worktree; otherwise T3's No project |
| Afterwards | **Open in T3** on the task, on every device |
| Code | `apps/edge/app/src/handoff.rs`, `apps/edge/client/src/handoff.rs`, `apps/edge/ui/app/handoff.js`, `apps/hub/src/handoffs.rs` |

```mermaid
sequenceDiagram
  actor U as You
  participant E as Atrium app (Mac)
  participant H as Hub
  participant T as T3 (t3 CLI)
  participant A as Agent
  U->>E: Hand off: agent, mode, note, ⌘↩
  E->>H: tasks.get, tasks.body
  E->>T: t3 thread start <folder> - --worktree main --branch task/<key>-<slug>
  T->>A: the first message
  E->>T: t3 thread show (the thread's link)
  E->>H: tasks.handoff (thread, link, model, branch)
  E->>H: tasks.update status in_progress (outbox)
  A->>U: plan and questions in the thread
  A->>U: when merged: "Mark “Fix the gutter” as done?" [Yes] [Not yet]
  A->>H: on Yes: atrium tasks update TAS-42 --status done
```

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
Settings → Capture and keys → **Hand off to T3**: each project's folder
and base branch. A project with a folder works in that repository, in a
new worktree on `task/<key>-<slug>` (`task/tas-42-fix-the-gutter`);
when that branch exists already, the next free `-2`, `-3`. Other tasks,
and tasks without a project, run in T3's own **No project**
(`handoff.no_project`, `~/.t3/scratch` by default), without a worktree.
The app doesn't bring T3 forward; the popup's toast says the thread
started, and **Open in T3** on the task opens it. The agents and
the `t3` command are Start chat's, in the same pane. In `edge.yaml`:

```yaml
handoff:
  targets:
    - { project: garden,     path: ~/Projects/garden, base: main }
    - { project: atrium,     path: ~/Projects/atrium,   base: main }
  no_project: ~/.t3/scratch
```

`project` is the Atrium project id (`atrium projects`). Each folder must
be a T3 project:

```sh
~/.t3/bin/t3 project add ~/Projects/atrium --title "Atrium"
```

## Open in T3
The hub keeps the thread of each hand-off (`tasks.handoff`), and every
task it returns carries the latest one as `thread`. The task pane shows
**Open in T3** for it on every device, the phone included, and ⌘K has
*Open its T3 thread*. Both open the thread's `https://app.t3.codes/…`
link. From a shell: `atrium tasks get TAS-42 | jq .thread`.

## Troubleshooting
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
- **No Hand off button**: it is on the desktop only, and only on tasks in
  writable accounts.

## Related
- [Chat from a capture](chat.md): the models, `t3` and Pi setup
- [Atrium app](components/edge.md#the-dashboard), [Hub](components/hub.md#hand-offs)
