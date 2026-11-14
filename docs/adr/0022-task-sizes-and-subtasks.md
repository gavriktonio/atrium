# 0022: Task sizes and subtasks

Status: Accepted (2026-11-11). Builds on [0017](0017-rich-tasks.md) and
[0018](0018-dashboard-redesign.md); amended by
[0029](0029-task-order-and-finished-tasks.md) (no "With subtasks" group;
finished subtasks folded in the pane).

## Context
The 2026-11-11 task review gave the personal Tasks v2 database a `Size`
select (`Quick`, `Session`, `Feature`) and started splitting big tasks
into Notion sub-items (the database's `Parent item` / `Sub-items`
self-relation). Atrium saw neither: Size and both relation sides were
anonymous entries in `properties`, every subtask showed as a task of its
own at the top of every list, and nothing said how far a big task was.

The owner reviewed an interactive mockup (outside the repository, since
it holds real task titles) and chose the encoding and interactions below.

## Decision

### Two concepts, independent
- **Size** is a task's own effort: `quick` (under 30 minutes), `session`
  (one 1–3 hour block), `feature` (several sessions). Every task may have
  one; none is fine.
- **A parent task** is any task with subtasks. Its subtasks are Notion's
  sub-items. Being a parent says nothing about size: a Feature may have
  no subtasks, a Quick task may have three.
- UI words: "parent task", "subtasks", "2/8 subtasks", "Part of", "Make a
  subtask of…", "Add subtasks", "Move out of its parent", and the project
  page's "With subtasks" group. "Feature" appears only as a size. Nothing
  in Notion is renamed.

### Data
- `crates/core`: `TaskSize`; `Task` gains `size`, `parent` and `subtasks`
  (page ids in the same container, the subtasks in the relation's order);
  `TaskDraft` gains `size` and `parent`; `TaskPatch` gains `size`,
  `parent` and `subtasks`. Mappings get three optional fields: `size`
  (value maps to the enum, or inferred from option names), `parent` and
  `subtasks` (the two sides of the database's own relation; a relation to
  another data source is refused). A database without them leaves them
  empty.
- **Progress is counted on the hub.** Clients read open tasks, so they
  cannot see done subtasks. Every task read carries `parent`, `subtasks`
  (links with title, status, size, due and their own progress, done ones
  included), `progress` and `next`:
  - `progress` counts the tasks at the ends of the subtask tree, at every
    depth: a subtask without subtasks counts once, one with subtasks counts
    as its own, and a closed (done or cancelled) subtask counts all of its
    own as done.
  - `next` is an open subtask in progress without subtasks of its own,
    else the first open subtask in order; a subtask with subtasks gives
    its own next one.
- `tasks.list` filters by `size`, `parent` (in the subtasks' order) and
  `top_level`. `tasks.create` takes `size` and `parent` (the subtask goes
  in its parent's database and project). `tasks.update` takes `size`
  (`null` clears it), `parent` (a key or ref; `null` takes the task out of
  its parent) and `subtasks` (the whole list in order: reorders, adds and
  removes). Writes go through the outbox and the audit log like any other.
  The hub refuses a parent or subtask in another database, and any change
  that would make a task its own subtask, before queueing.
- After its own write the hub makes its cache agree on both sides of the
  relation (old and new parent, old and new subtasks), as Notion does, and
  sends `task.changed` for each of them and every task above them, so
  devices read their new progress.
- `projects.list` says per database whether it has a size
  (`size_field`) and sub-items (`subtask_field`).

### The order of subtasks
Reordering writes the parent's `Sub-items` relation in the new order.
**This assumes Notion keeps a relation's pages in the order written and
returns them in that order.** It was not verified against the real
workspace (no test writes there). If it turns out not to hold, the
fallback is to keep the order in Atrium (a per-parent order table on the
hub, applied when reading) and leave Notion's order alone.

### The status icon
One icon replaces the checkbox everywhere a task's status shows (rows,
nested rows, cards, pills, pickers, the breadcrumb of a subtask):
- Its **shape is the size**: a bolt for Quick, a rounded block for
  Session, a mountain for Feature, a dashed circle without a size.
- It **fills from the bottom with progress**: a plain task is empty to
  do, half in progress, full done; a parent fills by its `progress`. The
  outline is faint while empty and accent once filled; blocked is a red
  outline and dash; cancelled fills faint. Only the block and the circle
  have room for a done tick.
- **A parent carries the number of its open subtasks** at its corner,
  bold, with only a thin halo behind it, hidden once none are open. When
  every subtask is done and the parent is still open, the icon glows
  softly; clicking it then marks the parent done.

### Interactions
- A plain row opens its pane on a click; its icon ticks it. A parent row
  folds and unfolds on a click (→ and ← too); its title opens it; its
  icon folds, or finishes it when every subtask is done. A parent cannot
  be ticked from a list while subtasks are open.
- Lists everywhere show a parent with "d/n subtasks", a progress bar and
  "Next: …". Unfolded, it shows its open subtasks indented, at any depth,
  and one line for the done ones. A list never repeats a subtask at the
  top when its parent (or a task above it) is in the same list; a subtask
  that matches alone names its parent beside it.
- The project page puts its open parent tasks in a "With subtasks" group
  first; the board shows a parent as one card.
- The pane shows the parent chain in its header, Size and Part of, and a
  Subtasks section: progress, the subtasks in order (drag to reorder),
  sub-parents unfolding inline, the next one tagged, a line to add one,
  and Add existing…. Top-level to-dos in an editable body can be turned
  into subtasks in their order, leaving the notes.
- Ticking a parent's last open subtask offers to mark the parent done.
  Every action has its Undo.

## Consequences
- Subtasks always live in their parent's database (Notion's sub-items are
  a self-relation). A subtask may still be in another project.
- Each task read follows the subtask tree in the cache (at most 32 levels,
  loops cut), which costs a few more SQLite reads per list.
- Size, Parent item and Sub-items no longer appear among a task's other
  `properties`; they are fields.
- The live personal mapping needs the three new fields
  (see [Deploy runbook](../deploy.md#task-mappings)); without them the
  hub and the app behave as before.
- Undoing a "Make a subtask of…" puts the task back at the end of its old
  parent's subtasks, not where it was.
