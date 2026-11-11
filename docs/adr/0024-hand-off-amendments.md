# 0024: Hand-off runs quietly, in No project, and names tasks by title

Status: Accepted (2026-11-11). Amends [0023](0023-hand-off-to-t3.md).

## Context
After the first hand-offs under 0023:

- The app ran `t3 app <folder>` after starting the thread, which pulled
  T3 to the front and away from what you were doing in Atrium.
- A task whose project has no folder ran in the chats project
  (`chat.t3.project`), mixing hand-offs with Start chat's threads. T3
  has its own *No project* for threads that belong nowhere
  (`~/.t3/scratch`).
- Agents wrote about tasks by key ("TAS-42 is done"). Keys mean nothing
  when you read them; the title and a Notion link do.

## Decision
- **The app doesn't open T3.** The thread starts in the background; the
  toast says so, and **Open in T3** on the task opens it.
- **No folder, no project: T3's No project.** A task whose project has
  no `handoff.targets` entry, or that has no project, runs in
  `handoff.no_project` (`~/.t3/scratch` by default), without a worktree.
- **Tasks are named by title, linked to Notion.** Talking to you, an
  agent calls a task by its title linked to its Notion page, never by
  its key; keys stay for the `atrium` commands. The hand-off's first
  message says so and gives the link; the done question is
  `Mark “<title>” as done?`. Every other agent hears the same from the
  Atrium skill, the MCP server's instructions and the CLI's tables,
  which gain a `url` column and a `#` note.

## Consequences
- The `url` column makes the CLI's tables longer, roughly a dozen tokens
  per task.
- `chat.t3.project` is Start chat's alone again.
