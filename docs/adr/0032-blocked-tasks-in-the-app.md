# 0032: Blocked tasks in the app

Status: Accepted (2026-11-14). Amends [0028](0028-task-dependencies.md).

## Context
[ADR 0028](0028-task-dependencies.md) gave the app dependencies: rows said
"Blocked by *title*", and the pane had a Dependencies section with two
lists and Add… on each. That said *that* a task was blocked, not what to
do about it:

- A blocker's own state (who has it, when it is due, whether it waits
  too) was a click away, so chasing the real hold-up took several hops,
  with no way back to where you started.
- A task whose status said Blocked but whose blockers were all done showed
  nothing in the pane; only Review flagged it.
- The pane did not say which tasks finishing this one would free.
- When the blocker did not exist yet, you had to create it elsewhere and
  link it afterwards. When the thing waited for was not a task (a reply, a
  delivery), it went into Tasks v2's free-text `Waiting On`, which showed
  as an unrelated property.

The pane's properties were redesigned at the same time (header chips,
quiet Details), which gave the dependencies room for a design of their own.

## Decision

### In the pane
- **Waiting for** (red, under the chips): open blockers first, each with
  its status, who has it and when it is due. When a blocker waits too,
  "which waits for *X*" names the last open task down that chain. Below
  them come the `waiting_on` note and then the done blockers, faint. Each
  row opens on a click and has × on hover. A footer has Add (**B**) and
  "Not blocked any more", which clears the blockers and the note in one
  change, with Undo.
- **Ready to start** (green): the status still says blocked but every
  blocker is done. It offers Start and Move to To do.
- **Holding up** (neutral): the tasks it blocks. "frees it" marks those
  for which this is the last open blocker; the others say what else they
  wait for.
- Without any dependencies, the pane shows a line of links: Blocked by…
  and Blocks a task….
- On the desktop, opening a linked task (a blocker, the parent, a subtask)
  keeps a trail. A back button in the pane's bar and ⌘[ walk back along
  it. The phone's back button already did this.

### Pickers
- Siblings under the same parent come first, then the project's tasks.
- Tasks that would make a loop stay in the list, greyed out with the
  reason, instead of silently missing.
- What you type can become a new task: "New task *…* that this waits for"
  (or "that waits for this"). In the pane, "Not a task: add *…* to Waiting
  on" adds the text to the note.

### Words
"Waiting for *title*", "holds up *n*" and "Ready to start" on rows and
cards. Today's section, its count, the project page and Review say
"Waiting". "Blocked" stays the name of the status. Finishing a task says
what it "frees".

### Hub and mapping
- `tasks.create` takes `blocking`: the tasks (in its database) that wait
  for the new task. The new page is written with its `Blocking` relation,
  and Notion fills in the other side. The hub refuses, before queueing, a
  task in another database and one that would close a loop with the new
  task's own `blocked_by`. The cache takes the other side from the page
  Notion returns, as for any write (ADR 0028). The CLI has `--blocks`, and
  MCP's `create_task` has `blocking`.
- Mappings get an optional `waiting_on` field: a text property for what a
  task waits for that is not a task. Unlike the other fields it stays
  among the task's `properties`, read and written by name. `databases.get`
  marks it with `field: "waiting_on"` (still writable), which is how the
  app finds it. `draft-mapping` proposes it from `Waiting on` or `Waiting
  for`.

## Consequences
- `crates/core`: `TaskDraft` and `CreateTaskRequest` gain `blocking`, and
  `FieldMappings` gains `waiting_on`. All are additive.
- The live Tasks v2 mapping needs `waiting_on: { property: "Waiting On" }`
  for the note to show with the blockers ([Deploy runbook](../deploy.md#task-mappings)).
  Without it, Waiting On stays an ordinary Detail.
- The note counts as something the task waits for in the pane, but not on
  the hub: `blocked` is still only about open blocker tasks.
