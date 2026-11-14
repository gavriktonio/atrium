# 0028: Task dependencies

Status: Accepted (2026-11-13). Builds on [0022](0022-task-sizes-and-subtasks.md), amended by [0032](0032-blocked-tasks-in-the-app.md).

## Context
A task often cannot start until another is finished: an app has to be
built before it can be submitted, a licence bought before a build can be
signed. Atrium had no way to say so. The only "blocked" it knew was a
status someone set by hand (`Blocked`, `Waiting`), which says nothing
about *what* a task waits for and never clears by itself. The personal
Tasks v2 database had a free-text `Waiting On` property; the work
databases already had Notion's own dependency pair, `Depends on` /
`Precursor to`, which Atrium showed as anonymous relations.

Notion's dependencies are a self-relation with two synced sides (`Blocked
by` / `Blocking` when created from a timeline view). That is the same
shape as sub-items, so it maps the same way.

## Decision

### Data
- Mappings get two optional fields, `blocked_by` and `blocking`: the two
  sides of the database's own dependency relation. A relation to another
  data source is refused, as for sub-items. `draft-mapping` proposes them
  from the names (`Blocked by`, `Depends on`; `Blocking`, `Precursor to`).
  Tasks v2 got the pair `Blocked by` / `Blocking` for this.
- `crates/core`: `Task` gains `blocked_by` and `blocking` (page ids in the
  same container); `TaskDraft` gains `blocked_by`; `TaskPatch` gains
  `blocked_by` (the whole list). Writes only ever set the `blocked_by`
  side; Notion keeps the other in step.
- **`blocked` is worked out on the hub, never written.** Every task read
  carries `blocked_by` and `blocking` (links with title, status, size and
  due, done ones included) and `blocked`: true while a task it is blocked
  by is still open. A blocker the cache does not have does not block.
  The task's status stays what someone set: the hub never moves it to
  `Waiting` or back.
- `tasks.list` takes `blocked` (`true`: an open task blocks it; `false`:
  nothing open does, so it can start). `tasks.create` and `tasks.update`
  take `blocked_by` (keys or refs; an empty list on update clears them).
  The hub refuses, before queueing, a blocker in another database, the
  task itself, and any blocker that waits for the task through its own
  blockers (a loop).
- After its own write the hub's cache agrees on both sides (a task no
  longer named lets go, a newly named one takes it), and finishing or
  reopening a task announces `task.changed` for the tasks it blocks, so
  devices see them freed or blocked again. A sync pass already announces
  the whole database.
- A sync applies the same to every page it fetches. Notion fills in the
  other side of a dependency without changing that page's edit time, so
  an incremental pass fetches only the page someone edited: setting
  `Blocking` on a task would otherwise leave the task it blocks unblocked
  until the hourly full sync. No extra Notion requests are needed.
- `tasks.review` counts a task an open task blocks as blocked (whatever
  its status) and flags it `blocked`. A new warning, `unblocked`, flags a
  task whose status is blocked but whose blockers are all finished: it can
  probably start.
- `projects.list` says per database whether it has dependencies
  (`dependency_field`).

### One database
Blockers stay in the task's own database, as Notion's relation does. A
dependency across databases (a work task waiting for a personal one)
would need links kept only on the hub, invisible in Notion; not now.

### The app
- A blocked task's status icon has the blocked outline and dash, whether
  its status says blocked or an open task blocks it.
- Rows say "Blocked by *title*" (+ how many more), which opens that task,
  and "Blocks *n*" on a task others wait for. Board cards show the same.
- The pane has a Dependencies section: the tasks it is blocked by and the
  ones it blocks, with their status, each opening on a click, with Add…
  and × on both sides.
- The row menu has "Blocked by…", "Blocks…" and "Not blocked by
  anything"; the pickers leave out tasks that would make a loop.
- Today's Blocked section, the project page's blocked count, the list's
  Blocked filter and group, and Review include tasks an open task blocks.
  A blocked task is not offered as "Next" on Today.
- Finishing a task says what it frees ("Done: *Build* · unblocks
  *Licence*") and offers to start the one it freed. Every change has its
  Undo.

## Consequences
- The live mappings need the two fields (see
  [Deploy runbook](../deploy.md#task-mappings)); without them the hub and
  the app behave as before.
- Each task read looks up its blockers and the tasks it blocks in the
  cache: a few more SQLite reads per list. The `blocked` filter is one
  `json_each` join.
- `Blocked by`, `Blocking`, `Depends on` and `Precursor to` no longer
  appear among a task's other `properties` once mapped.
- Tasks v2's `Waiting On` text stays for things that are not tasks (a
  reply from someone); it is an ordinary property.
