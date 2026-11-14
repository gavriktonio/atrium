# 0030: Inbox items

Status: Accepted (2026-11-14). Builds on [0010](0010-api-access-and-mcp.md),
[0012](0012-connection-layer-and-code-mode.md), [0016](0016-calendars-and-google-projection.md),
[0018](0018-dashboard-redesign.md) and [0025](0025-hand-off-to-other-machines.md).
Amends the suggestions of [0009](0009-cross-platform-edge-app.md).
Amended by [0031](0031-meeting-notes.md) (meeting notes).

## Context
The Inbox shows *suggestions*: a task draft from a capture or an agent,
with guessed fields, that you accept or dismiss. A suggestion can only
create a task. Email (M8) and meeting notes (M5) are about to arrive, and
both produce more than that: an email asks you to change a task or meet
someone; a meeting note has to reach Notion and be read for its action
items. An email that asks for three things would either be one
suggestion holding three tasks, hard to decide on, or need a place to
keep them together.

Anton settled the shape on 2026-11-13 and reviewed a mockup on
2026-11-14 (the decisions are in the task "Inbox v2: one item, one
action").

## Decision

### An item is one thing to decide
- An **inbox item** is either a **suggestion**, one action Atrium would
  take, or a **meeting note** waiting to be pushed and processed.
- **One item, one action.** An item never makes several tasks. An email
  or a note that calls for three things makes three items, each pointing
  back to its source.
- Suggestions have three actions: **create a task**, **change a task**
  (fields of one existing task, shown as before → after), and **create a
  calendar event** (no invitations are sent; ADR 0016). More can be added
  later, one per kind.
- Every item has a **source**: a capture, an email, a meeting note or an
  agent. Items with the same source are grouped. A note's own item and
  the items processing it made share the note as their source.

### States
`ready` → `processing` → `done`, or `dismissed`.

- **Ready**: in the Inbox, waiting for you.
- **Processing**: handed off to an agent. Not shown in the app; you
  follow it in T3.
- **Done** and **dismissed** items leave the Inbox. They are kept, with
  what became of them, for the evaluation set and the audit trail.
- There is no review state. **Snooze** is a time on a ready item, not a
  state: a snoozed item is out of the count until that time.

### Buttons
- On a **suggestion**: **Accept** does exactly what the item shows.
  Its fields can be edited first (project, who it is for, due date,
  priority, the event's time and calendar, the new value of a change),
  but not its kind. **Hand off** gives it to an agent with a comment
  saying what to change. **Dismiss**.
- On a **meeting note**: **Push to Notion** adds the summary under "AI
  Summary" on the meeting's Notion page. **Process** has an agent read
  the note and add one item per action it finds. They are two separate,
  equal steps, each ticked once done; Push still works while processing
  runs. The note stays ready until both are ticked, then it is done.
  **Dismiss** ends it at any point.
- Every item can be snoozed (later today, tomorrow, next week, a time).

### Hand off
- **Hand off** opens task hand-off's popup (ADR 0023, 0025): the
  machine and the agent, no mode, and a comment, **What should change**.
  It starts a T3 thread in T3's No project, without a worktree; the
  hand-off jobs of ADR 0025 carry an inbox item as well as a task.
- The item becomes `processing` and leaves the Inbox at once. The app
  doesn't show it again. The toast that confirms the hand-off has
  **Open in T3**.
- The first message gives the item (its action as JSON), its source
  (the email's sender, subject and the passage, the note's summary, the
  capture) and the comment, and tells the agent to apply the item with
  the changes asked for and nothing else, through `atrium inbox
  complete`.
- `inbox.complete` takes the changed action, of the same kind, and
  writes it through the outbox like an accept: the item is done. Only an
  item in `processing` with a hand-off can be completed. If the agent
  can't do it, `inbox.return` (with a reason) puts it back to `ready`.

### Where items come from
- **Captures** become suggestions as today.
- **Agents** add items with `inbox.add`. Agents never write on your
  behalf without being asked; when they think something should be done,
  they add an item. The only write an agent makes from the Inbox is
  completing an item handed off to it. An agent's items are grouped by
  the client unless it names a source key (one conversation, say).
- **Email** (M8): the classifier reads each message. An actionable one
  gives one item per action, with the email as the source. Anything else
  never reaches the Inbox: it goes to the **Skipped log** (sender,
  subject, why it was skipped, kept 30 days). From there **Make an
  item** promotes a miss: the email goes back to the extractor as
  actionable, and the promotion is kept as a correction for the
  classifier.
- **Meeting notes** (M5): the OpenWhispr watcher adds one meeting-note
  item per finished note, linked to its calendar event when one matches.

### The hub
- A new module `inbox`, migration `inbox/0001_init`: the table
  `inbox_items` with the kind (`suggestion`, `meeting_note`), the action
  as JSON, the source and its `source_key` (the group), the title, the
  guesses, the state, the note's steps (`pushed_at`, `processing_since`,
  `processed_at`), `snoozed_until`, the hand-off (thread link, machine,
  model, comment), the client key for idempotency, who added and who
  decided it, the outbox entry and the result, and timestamps. A table
  `inbox_skipped` keeps the Skipped log.
- `inbox/0002_from_suggestions` copies every suggestion in, with its id
  (`pending` → ready, `accepted` → done, `dismissed` → dismissed).
- `crates/core` (additive): an `inbox` module with the item, its kind,
  state and steps; `Action` gains `UpdateTask` (the task's ref, a
  `TaskPatch` and `expect_title`) and `CreateEvent` (the `meetings.create`
  request); `Origin` keeps its variants as the source, and `Email` gains
  the account, thread, sender and subject.
- Every write still goes through the outbox and the audit log.

### Operations
| Operation | Scope | Does |
|---|---|---|
| `inbox.list`, `inbox.get` | `inbox:read` | Ready items, newest source first, with snoozed ones flagged; filter by kind, source, project and state |
| `inbox.add` | `inbox:add` | Adds one item (a suggestion, or a meeting note from the watcher) |
| `inbox.accept` | `inbox:review` + the target's write scope | Applies the action, with your edits → done |
| `inbox.dismiss`, `inbox.snooze` | `inbox:review` | Dismissed; or hidden until a time (none: back now) |
| `inbox.handoff`, `inbox.handoff.request` | `inbox:review` | Records the T3 thread and the comment, or asks another machine to start it → processing |
| `inbox.complete` | `inbox:add` + the target's write scope | Applies the changed action of a handed-off item → done |
| `inbox.return` | `inbox:add` | Puts a handed-off item back to ready, with a reason |
| `inbox.push_note`, `inbox.process_note` | `inbox:review` | A note's two steps |
| `inbox.skipped`, `inbox.skip`, `inbox.promote` | `inbox:read`, `inbox:add`, `inbox:review` | The Skipped log, adding to it, and making an item from a skipped email |

- The event `inbox.changed` (id, state, account) tells devices to
  refetch; the hub's minute tick announces items whose snooze ended.
- Scopes: `suggestions:write` implies `inbox:add` and `inbox:read`;
  `suggestions:review` implies `inbox:review` and `inbox:read`. Existing
  tokens keep working, and agents still never get `inbox:review`.
- `suggestions.*`, `atrium suggest` and the MCP tool `create_suggestion`
  stay as aliases until the app, the CLI and MCP have moved, then go.
- The CLI gets `atrium inbox list|get|add|accept|dismiss|snooze|complete|return|skipped`;
  MCP gets `inbox_list`, `inbox_get`, `inbox_add`, `inbox_complete` and
  `inbox_return`; the atrium skill tells agents to add items instead of
  writing.

### The app's Inbox
- Items are grouped by source (the email, the note, the capture, the
  agent), newest source first. Each group folds; a folded group shows its
  count and its items' kinds. Fold state is kept on the device.
- Each item has its kind (New task, Change task, New calendar event,
  Meeting note), its title and what it would do, and its buttons. The
  side pane has the editable fields with the hub's confidence, where it
  came from (the email's passage, the note's summary, the capture), the
  other items from the same source, and its history.
- Filters: All, Suggestions, Meeting notes. At the bottom: a **Snoozed**
  section, folded by default, with **Unsnooze** on each item, then a link
  to the Skipped log.
- The count in the sidebar, the tab bar and Today is ready items that
  aren't snoozed, within the project filter.
- Keys: ↵ accept, H hand off, E dismiss, S snooze, P push, R process,
  J and K move, ← and → fold a source. Every action has Undo (ADR 0018).

### Built here and later
This feature builds the model, the operations, the CLI, MCP and skill,
the app's Inbox with hand-off, the meeting-note item with its buttons,
and the Skipped screen. The push and the processing of a note come with
Meeting notes (M5); until then `inbox.push_note` and
`inbox.process_note` answer 501. Filling the Skipped log comes with
Email (M8).

## Consequences
- One place for everything that waits on you, in one shape. Email and
  meeting notes add sources and kinds, not screens.
- Three items from one email are three decisions; grouping keeps them
  together, and dismissing one doesn't lose the others.
- A handed-off item is out of sight. If its thread is abandoned it stays
  `processing` until someone returns it; `atrium inbox list --state
  processing` finds them.
- Agents get more to do by proposing than by writing, which is the
  point: nothing changes in Notion or a calendar until you accept or
  hand off.
- The suggestions table stays read-only until the aliases go, then it is
  dropped by a later migration.
