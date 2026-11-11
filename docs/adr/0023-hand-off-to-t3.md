# 0023: Hand off tasks to T3

Status: Accepted (2026-11-11), amended by [0024](0024-hand-off-amendments.md). Builds on [0014](0014-start-chat-from-a-capture.md)
(the popup's models and `t3 thread start`) and [0012](0012-connection-layer-and-code-mode.md)
(the operation catalog). Replaces the Notion properties AI Autonomy,
AI Status, AI Run ID and Result Thread.

## Context
Agent work on tasks runs through Hermes today. It reads tasks with
*AI Status = Ready*, pushes a commit and writes *AI Run ID* and
*Result Thread* back to Notion. That pipeline stalled: in July it wrote
"questions for the user" into 20 task bodies and only one got answers.
The 2026-11-11 task review moved hand-off into Atrium.

T3 Code runs on the Mac. Its CLI starts a thread in any project, with any
provider and model, optionally in a new git worktree:
`t3 thread start <project> - --provider --model --worktree <base> --branch <name> --json`.
`t3 thread show <id> --json` gives the thread's `link`
(`https://app.t3.codes/threads/…`), which opens it in T3 on any device.
When an agent asks a question with its question tool (Claude's
`AskUserQuestion`, Codex's user-input request), T3 shows the choices as
buttons in the thread.

## Decision
- **A Hand off action on a task**, on the desktop only (T3 runs there):
  **Hand off** in the task pane, `H` on a row or the open task, and
  ⌘K. It opens a popup with the agent (the Start chat models,
  `chat.models`), the mode, where it runs, a note, and **Start in T3**
  (⌘↩).
- **Three modes, Plan first by default.** *Plan first* tells the agent
  to post a plan and its questions, then wait. *Do it* tells it to work
  through to a pull request. *Research* tells it to write its findings
  into the task body and change no code.
- **Where it runs is a Mac setting, per project**, edited in Settings →
  Capture and keys → Hand off to T3. `handoff.targets` in `edge.yaml`
  maps an Atrium project to a T3 project folder and a base branch. A
  project without one runs in the chats project (`chat.t3.project`),
  with no worktree.

  ```yaml
  handoff:
    targets:
      - { project: garden,     path: ~/Projects/garden, base: main }
      - { project: atrium,     path: ~/Projects/atrium,   base: main }
  ```
- **Code work gets its own worktree**, on branch `task/<key>-<slug>`
  (`task/tas-42-fix-the-gutter`; the slug is the title's ASCII words,
  at most 40 characters). Handing the same task off again adds `-2`,
  `-3`. The agent opens a pull request and doesn't merge it.
- **The first message** is built from `tasks.get` and `tasks.body`: the
  key, title, project, priority, due date and Notion link; the body
  inside `<task_body>`; the mode; the worktree; the note. Questions go in
  the T3 thread, never into the task body. Once they are settled, the
  agent appends the decisions to the body.
- **The app changes the status once**: to `in_progress` when the thread
  has started (unless it is already), through `tasks.update`, the outbox
  and the audit log.
- **The agent asks before closing the task.** When the work is done and
  its pull request is merged (for *Research*, when the findings are in
  the body), it asks `Mark <key> as done?` with its question tool, with
  *Yes* and *Not yet*, so T3 shows buttons. On *Yes* it runs
  `atrium tasks update <key> --status done`. Without a question tool it
  asks in plain text and waits.
- **The thread is kept on the hub**, so every device can open it. A new
  module `handoffs` with migration `handoffs/0001_init` keeps each
  hand-off (task ref, thread id, link, model, branch, when, by whom). The
  operation `tasks.handoff` (`POST /v1/tasks/{ref}/handoff`, scope
  `tasks:write:<account>`, effect local) records one. Every task read
  (`tasks.list`, `tasks.get`, `tasks.today`, `tasks.review`, write
  results) carries the latest one as `thread`, and a `task.changed`
  event tells the other devices. Notion is not changed.
- **Open in T3** shows in the task pane on every device, the phone
  included, when the task has a `thread`, and opens its link. ⌘K has
  *Open its T3 thread*.
- **Nothing is added to Review**, and there is no Agent-ready flag.

## Consequences
- 0014's note that T3 can't link to one thread no longer holds.
- Atrium doesn't track whether an agent is working, waiting or done. T3
  shows that; the task becomes Done when you answer the agent's
  question, or when you mark it done yourself.
- The done question depends on the agent following its instructions.
  If it forgets, you mark the task done in Atrium as usual.
- If the hub can't record the thread (offline, read-only account), the
  thread still runs; the popup says so and the task has no Open in T3
  button.
- Starting needs this Mac's `t3` and the folder to be a T3 project
  (`t3 project add <folder>`); otherwise the popup shows `t3`'s error.
- The four AI properties are deleted once Hermes's autonomy job is off
  (Notion phase 2 in TAS-244's plan).
- Setup and use: [Hand off to T3](../handoff.md).
