# 0019: Deleting tasks, moving them between projects, and the app's settings in the dashboard

Status: Accepted (2026-11-10). Amends [0018](0018-dashboard-redesign.md).

## Context
After living with the redesigned dashboard (ADR 0018) for a day, the owner
asked for:

- deleting tasks, on every surface (API, MCP, CLI, the app);
- moving a task to another project, by dragging it in the app;
- the settings in `edge.yaml` (hotkeys, capture limits, Start chat) and the
  Accessibility permission in the Settings screen, instead of a text file
  and a menu bar item;
- a status box that steps through To do → In progress → Done;
- a finished task that leaves its section at once, instead of staying
  there struck through until midnight (ADR 0018);
- a second click on the sidebar's filter funnel that clears the filter,
  and a click outside the pane that closes it.

The hub had no delete and could not change a task's project. Undo for a
created task therefore marked it cancelled (ADR 0018).

## Decision

### Deleting a task: `tasks.delete`
- `DELETE /v1/tasks/{ref}` (`tasks:write:<account>`, effect `external`)
  queues `task.delete` in the outbox. Sending it moves the Notion page to
  the trash, where it can be restored, and records it in the audit log
  like every other write. The cached task is dropped, and `task.changed`
  is announced.
- It takes `idempotency_key` and `expect_title`, like `tasks.update`.
  Read-only accounts are refused with 409.
- The MCP tool `delete_task` is marked destructive. Its description steers
  agents to `done` or `cancelled` for finished work. `atrium tasks delete`
  is the CLI command.
- The hub has no restore, so the app holds a delete for the seven seconds
  of its Undo (`dash_delete_task` with `hold_ms`), as it does for
  suggestions. The Undo of a created task now deletes it.

### Moving a task to another project
- `tasks.update` takes `project`. A task stays in its Notion database, so
  it can move only when the database maps a project property Atrium can
  write (a relation, or an option property). The target project must be
  in the same workspace: its page is in the same account, or it lists the
  database. Anything else is refused with 409 before anything is queued.
- `projects.list` says this per database: `project_field`. A database
  without a project property implies its project (the usual case for a
  project's own child database), so its tasks cannot move.
- In the app, a task row or board card drags onto a project in the
  sidebar, or onto a project group of a list grouped by project. While a
  task is dragged, the projects it cannot go to are greyed out, with the
  reason as their title. "Move to project…" (M, the row menu, the pane's
  project) does the same on the phone and from the keyboard. A move has
  Undo when the task had a project; the hub cannot clear one.

### The app's settings
- Settings → Capture and keys edits `edge.yaml`: the capture and chat
  hotkeys (pressed, not typed), the text read around a selection, the
  longest selection, the Start chat models, the default model, and T3's
  command and project. Connection edits the hub address. Each change is
  validated, saved, applied at once (the hotkeys are registered again and
  the old ones restored if a new one is taken) and has Undo. Saving
  rewrites the file without its comments.
- The macOS Accessibility permission is shown there, with a button that
  opens macOS's prompt and System Settings. The menu bar's Settings… opens
  this tab, and its "Accessibility permission…" item is gone.

### Status, done tasks, the filter and the pane
- Clicking the status box steps a task forward: To do → In progress →
  Done (Blocked → In progress; Done reopens as In progress). Shift-click
  steps back. X and "Mark done" still finish a task in one step.
- A task finished in the app moves at once: to "Done today" on Today, to
  the folded Done group of a list grouped by status, or to the board's
  Done column. Any other list drops it. This replaces ADR 0018's "stays
  in its list, struck through, until midnight" and its setting.
- The sidebar's funnel on an account, a group or a project shows only
  that. A second click, while it is the whole filter, shows all projects
  again.
- A click outside the task, entry or suggestion pane closes it, unless the
  click opened something else or closed a menu.

## Consequences
- The hub needs redeploying for delete and move. Against an older hub
  the app shows the hub's refusal, and every project is greyed out for a
  move, since `project_field` is missing.
- Most Notion task databases are a project's own child database, so most
  tasks cannot move between projects. Shared databases with a Project
  relation can.
- A deleted task leaves Atrium. It comes back only by restoring it from
  Notion's trash, after which the next sync reads it again.
- `edge.yaml` stays the source of truth on each device. Editing it by hand
  still works, but the app rewrites it on the next save from Settings.
