# Atrium app

The Atrium app is the dashboard and the capture tool in one Tauri 2 app.
On the Mac (and later Windows) it lives in the menu bar: press the hotkey
on selected text anywhere and a pre-filled "new task" form opens, with the
hub's guesses for project, assignee, priority and due date. A second
hotkey opens [Start chat](../chat.md) on the same capture instead. Its
dashboard window shows Today, the Inbox, Tasks, the Calendar, Review,
project pages and Settings ([ADR 0018](../adr/0018-dashboard-redesign.md)). On Android the dashboard is
the whole app. Only one small crate depends on the OS.

## At a glance

| | |
|---|---|
| Code | [`apps/edge`](../../apps/edge/) ([setup and development](../../apps/edge/README.md)) |
| Track | D (M3 capture, M6 dashboard) |
| Decisions | [0005](../adr/0005-mac-capture.md) capture on the Mac, [0009](../adr/0009-cross-platform-edge-app.md) cross-platform split and capture API, [0013](../adr/0013-dashboard-in-the-app.md) the dashboard in the app, [0014](../adr/0014-start-chat-from-a-capture.md) start chat from a capture, [0018](../adr/0018-dashboard-redesign.md) the dashboard redesign, [0027](../adr/0027-today-widget.md) the Today widget, [0029](../adr/0029-task-order-and-finished-tasks.md) task order and finished tasks, [0031](../adr/0031-meeting-notes.md) meeting notes, [0036](../adr/0036-process-a-note-again.md) processing a note again, [0033](../adr/0033-email-classification.md) email classification, [0037](../adr/0037-every-task-has-a-status.md) every task has a status, [0038](../adr/0038-android-widget-background-refresh.md) the Android widget's background refresh |
| Talks to | the hub's `/v1` API and its event stream, with a per-device token |
| Status | macOS capture, form, offline queue, links, the redesigned dashboard, Start chat (T3), the OpenWhispr watcher and work mail done; project settings on the hub, Android build to verify, Windows backend and Hermes chats open |

## Crates

```mermaid
flowchart TB
  app["app/ (atrium-edge)<br/>Tauri shell: windows, commands, links;<br/>desktop: tray, hotkeys, chat popup"]
  ui["ui/<br/>dashboard (app.html), capture form (index.html),<br/>chat popup (chat.html)"]
  client["client/ (atrium-edge-client)<br/>dashboard store, write queue, live sync,<br/>capture queue, settings; hub API via atrium-client"]
  capture["capture/ (atrium-capture)<br/>Platform trait, trimming, clipboard fallback"]
  mac["macos/<br/>Accessibility API"]
  win["windows/ (planned)<br/>UI Automation"]
  app --> ui
  app --> client
  app --> capture
  capture --> mac
  capture -.-> win
```

Only `capture/`'s backends know the OS. Everything else builds and is
tested on Linux CI too; the Tauri app itself builds on macOS (`edge.yml`)
and for Android with the Android SDK.

## The dashboard

The UI never calls the hub. It calls Tauri commands (`dash_*` in
`app/src/dashboard.rs`) and listens to three events; the logic is in
`atrium-edge-client` ([ADR 0013](../adr/0013-dashboard-in-the-app.md)).

```mermaid
sequenceDiagram
  participant UI as UI (webview)
  participant S as Store (Rust)
  participant H as Hub
  UI->>S: dash_view("today")
  S-->>UI: cached view, at once
  S->>H: GET /v1/today, /v1/tasks, /v1/inbox
  S--)UI: views:changed ["today"] if it differs
  UI->>S: dash_peek("today")
  UI->>S: dash_update_task(ref, {status: done})
  S--)UI: views:changed (shown at once, marked Saving)
  S->>H: PATCH /v1/tasks/{ref} with an idempotency key
  H--)S: task.changed / write.finished (SSE)
  S--)UI: write:settled, views:changed
  Note over S,H: unreachable: the write waits in queue/writes/ and is sent on reconnect
```

| View | Built from |
|---|---|
| `today` | `tasks.today` (the hub's date and user), `inbox.list` (count of ready items not snoozed), `meetings.list` (today's schedule) |
| `tasks` | `projects.list`, then `tasks.list?account=` per account; an account cut at 200 is read again per project (`truncated` when a list still cannot be read whole) |
| `review` | `projects.list`, then `tasks.review?project=&done_days=14` for every project |
| `calendar` | `meetings.list` (today and the next 13 days), `calendar.status` (calendars a New entry can go to) |
| `month:YYYY-MM` | `meetings.list` for the month and a week on each side |
| `inbox` | `inbox.list` (ready items, snoozed ones with their time; ADR 0030) |
| `projects` | `projects.list` |
| `project:<id>` | `tasks.list?project=`, `knowledge.search` (background) |

The screens derive from these: Today, Tasks and the project pages filter
`tasks` (with Review's recently done tasks and the tasks finished here
today) by the project filter and by Mine / Others / Everyone; the
Calendar merges the month views it shows.

- Unconfirmed writes are applied on top of the cached answers whenever a
  view is read, so a refresh does not undo them; a refused write is
  reverted by dropping it, and the UI shows the hub's reason.
- Every action says what it did, with Undo for seven seconds and ⌘Z
  behind it. A × on the message's left, away from Undo, dismisses it
  (⌘Z still undoes). Undo is the inverse write (`dash_update_task` with the old
  values, an entry created again after a delete, a created task deleted).
  Deleting a task (`dash_delete_task`, to Notion's trash) and accepting,
  dismissing or snoozing an inbox item have no inverse on the hub, so they are held
  (`hold_ms`) and sent when the message goes; `dash_cancel` takes one back
  unsent. `write:settled` carries the ref a create made.
- A task moves to another project with `dash_update_task` and `project`,
  only where its database has `project_field` ([ADR 0019](../adr/0019-delete-move-and-app-settings.md)).
  Dragging a row or card onto a project in the sidebar (or onto a project
  group) does it; while a task is dragged, the projects it cannot go to
  are greyed out with the reason. "Move to project…" does the same from
  the menu, the pane and the M key.
- The status icon steps a task forward (To do → In progress → Done) and
  Shift-click steps back. A task finished here moves at once to Done
  today, to the folded Done group at the end of a list, or to the
  board's Done column.
- **Order** ([ADR 0029](../adr/0029-task-order-and-finished-tasks.md)):
  a list's groups and the board's columns follow the Display menu's sort
  (priority by default); To do puts the Next status first and Someday
  last, whatever its database calls the rest (`todoRank` in
  `ui/app/model.js`). Having subtasks plays no part.
- **Finished tasks recede** (ADR 0029): a list ends with one Done group
  (tasks finished in the last 14 days, most recent first), folded unless
  the list is searched or filtered by status Done; a search also finds
  older ones. The board keeps its Done column. Today's Done today is
  open; Review's Recently done is folded; the project page shows Up next
  (the first to-dos) instead of recently done tasks; the pane folds a
  task's finished subtasks into one line after the open ones. Finished
  rows, cards and subtasks are struck through and dimmed.
- **Sizes and subtasks** ([ADR 0022](../adr/0022-task-sizes-and-subtasks.md)):
  a task's status icon (`ui/app/sizes.js`) has its size's shape (bolt,
  block, mountain, a dashed circle without one), fills from the bottom as
  it gets done and, on a parent task, shows how many subtasks are open. A
  parent row shows "d/n subtasks", a progress bar and "Next: …"; a click
  on the row (or →/←) folds its open subtasks under it, its title opens
  it, and its icon marks it done once every subtask is. On a touch screen
  a tap on the row opens it like any task, a chevron at the row's end
  (with the open count) folds it, and "d/n" sits beside the progress bar. A list never
  repeats a subtask whose parent it shows; a subtask alone names its
  parent. A parent task sits in its status group like any other task, the
  board shows a parent as one card, and the pane has a Size chip, the
  parent in its crumb and a Subtasks section (`ui/app/subtasks.js`): drag to reorder
  (`dash_update_task` with `subtasks`), add one inline, add an existing
  task, turn the notes' to-dos into subtasks. Finishing a parent's last
  open subtask offers to finish the parent. The row menu has "Make a
  subtask of…", "Add subtasks" and "Move out of its parent". When the
  task's database has a size field, the status menu (from the Status or
  the Size chip, or S) is a grid: each status line shows its icon in every
  size, Quick, Session, Feature and none, then its name. A click on an icon
  sets the status and the size together; one on the name changes only the
  status. ←/→ walk a line's icons, ↑/↓ keep to the column.
- **Dependencies** ([ADR 0028](../adr/0028-task-dependencies.md),
  [ADR 0032](../adr/0032-blocked-tasks-in-the-app.md),
  `ui/app/blockers.js`): a task an open task blocks has the blocked
  outline on its icon and says "Waiting for *title*" (+ how many more) on
  its row and card, which opens that task. A task others wait for says
  "holds up *n*", and one whose status says blocked though its blockers
  are done says "Ready to start". In the pane, a red Waiting for box lists
  the open blockers with their status, people and due date. When a blocker
  waits too, the box names the last open task down that chain. The box
  also holds the database's `waiting_on` note ("Not a task", edited in
  place) and the done blockers, with Add (**B**) and "Not blocked any
  more". A green Ready to start box offers Start and Move to To do, and a
  Holding up box marks the tasks this one is the last open blocker of
  ("frees it"). Without any, a line of links. On the desktop, a task
  opened from a pane's links keeps a trail, walked back with the bar's
  back button or ⌘[. The row menu has "Blocked by…", "Blocks…" and "Not
  blocked by anything". The pickers list siblings first, grey out tasks
  that would loop with the reason, and turn what is typed into a new task
  that blocks or waits for this one (`blocking` / `blocked_by` on
  `dash_create_task`), or, in the pane, into the Waiting On note. Today's
  Waiting section, the project page's count, the lists' Blocked filter and
  group, and Review include them. Today does not offer a blocked task as
  next. Finishing a task says what it frees and offers to start it. The
  client's store shows a new blocker, a new task made to block others,
  and a blocker finished, at once.
- Search (⌘K) and the task lists' filter match a task's title or its key
  (`TAS-12`); an exact key comes first in ⌘K, which also shows the key
  beside the project.
- New task writes `tasks.create` (`dash_create_task`), with the page body
  written under the title in the block editor; the task shows as a
  placeholder (`new:<key>`) until the hub answers, pinned under "Just
  added".
- Every task has a status
  ([ADR 0037](../adr/0037-every-task-has-a-status.md)). The app sends
  `todo` for a new task, a subtask, the capture form and an accepted
  suggestion that has none (the New task sheet sends its preset status
  when it has one; `Dashboard::create_task`, `Dashboard::accept` and the
  form's `submit` fill it in otherwise). It shows a task without a status
  as To do, so a change to one sends `todo` with it. Review lists them
  under No status.
- Hub events carry ids: a changed task is fetched with `tasks.get` and
  patched into every view that has it; a sync pass refetches the views
  that show that database; `inbox.changed` refetches the Inbox and
  Today's count.
- The Inbox ([ADR 0030](../adr/0030-inbox-items.md), `ui/app/inbox.js`):
  items grouped by source (an email, a note, a capture, an agent), each
  group folding, with a kind tag (New task, Change task, New calendar
  event, Meeting note). Accept writes what the item shows, with the
  pane's edits (`dash_accept` with the edited action); Hand off opens the
  hand-off popup with *What should change* (`dash_handoff_item`); Dismiss
  and Snooze (`dash_dismiss`, `dash_snooze`) have Undo. An email's item
  shows the whole email under *Where it came from* (`dash_email`), the
  sentence that asked for it highlighted: work mail read from Apple Mail
  on the Mac, with the sentence kept there; Gmail from the hub
  (`messages.get`, scope `messages:read`) while its body is kept. *Open
  the email* opens Gmail in the browser, or the message in Apple Mail
  (`message:` links, Mac only). For an email's
  item, "Dismissed" has *Give a reason*: a popup with four reasons and a
  note that stays until sent or cancelled, sent with `dash_feedback` and
  learnt from by the email classifier
  ([ADR 0034](../adr/0034-learning-from-dismissals.md)). A meeting note
  has a *Goes to* picker, on the card and in the pane, and Push to
  Notion (`dash_push_note`) and Process, each ticked once done
  ([ADR 0031](../adr/0031-meeting-notes.md)). The picker lists the
  Notion entries that day, the matched one chosen, and *Create a new
  calendar entry* (chosen when nothing matched); the choice is kept on
  the device until the note is pushed. Push goes to the chosen entry.
  *Create a new calendar entry* opens the New entry sheet filled from
  the note, to name it and choose its calendar, time, kind and project
  (Notion calendars only); adding it pushes the note. With nothing
  matched the button reads Add to Notion and opens the same sheet. The pane shows the
  summary formatted (headings, lists, bold), under *Where it came from*;
  the card a one-line preview. Process opens the hand-off popup
  with *Anything to look out for*; the note stays, "Processing…", until
  the agent completes it. A processed note has Process again, to have an
  agent (another model, say) read it afresh
  ([ADR 0036](../adr/0036-process-a-note-again.md)). An item processing
  made shows, under *Where it came from*, the note's title (which opens
  the note), the passage of the summary it comes from (`excerpt`, which
  the agent gives with `--quote`; the card shows it too), and the whole
  summary folded, that passage marked. Snoozed items sit in a folded section at the bottom and don't
  count, and so do the meeting notes done in the last 14 days (Done),
  to process again. The Skipped log (`dash_skipped`, `dash_promote`) is reached from
  the bottom of the list. Keys: ↵ accept, H hand off, E dismiss, S
  snooze, P push, R process (again).
- The task pane (`ui/app/task.js`) has the project and parent task in
  its crumb, each with a ▾ to change it (Move to project…, Make a subtask
  of…), and Done, Hand off and ⋯ (the row menu) beside it. Under the
  title, chips without labels show the status, priority, size, due date
  and people; only the ones set appear, and + adds the rest (with the P, D
  and A keys of the row menu). An empty Subtasks or Dependencies section is
  a line of links (Add subtasks, Blocked by…, Blocks a task…).
- The pane also reads the task's details from the hub when it opens
  (`dash_task_details`: `tasks.get`, `tasks.body` and `databases.get`).
  It shows the database's own status options; every other property with
  a value as Details, edited in place (a choice or date opens a menu, text
  is typed into the line; empty ones are under +), with Notion's names in
  sentence case ("Earliest Start" reads "Starts"); and the page body to
  edit (saved with its version) or, when Notion has blocks the dialect
  cannot hold, to read and add to ([ADR 0017](../adr/0017-rich-tasks.md)).
  Offline it shows the cached task and says what it could not read.
- Bodies are edited with a Notion-style block editor (`notes.js`, over the
  dialect in `blocks.js`; [ADR 0021](../adr/0021-rich-page-bodies.md)):
  `/` opens a menu of block types, Markdown at the start of a line makes
  a block (`# `, `- `, `[] `, `> ` for a toggle, `" ` for a quote), Enter
  splits, Backspace undoes, Tab nests, and ⌘B, ⌘I, ⌘U, ⌘E, ⌘⇧S and ⌘K
  format the selection. The handle beside a block turns it into another
  type, moves, duplicates or deletes it. "Edit as Markdown" edits the text
  itself.
- Blocks can be selected whole, as in Notion: a drag that leaves its block
  (inside one it selects text), ⇧-click, ⇧↑/⇧↓ at a block's first or last
  line, ⌘A twice, or the handle's Select (on a touch screen, taps then
  grow or shrink the selection; long press still selects text). Selected
  blocks copy and cut as Markdown (⌘C, ⌘X), are replaced by a paste, and
  delete (⌫), nest (Tab, ⇧Tab) and duplicate (⌘D) together; ↑/↓ and ⇧↑/⇧↓
  move and grow the selection, Enter edits it, Esc or a click elsewhere
  leaves it. A bar under the blocks has the same actions.
- Calendar entries are created, changed and deleted the same way
  (`dash_create_meeting`, `dash_update_meeting`, `dash_delete_meeting`): a
  new entry shows as a placeholder until the hub answers, and
  `meetings.changed` refetches Today and the Calendar. In Week, an entry
  that can be changed drags to another time or day (snapping to 15
  minutes; by touch after a long press, Esc cancels), and its top and
  bottom edges drag to a new start or end; in Month and Week's all-day
  row, entries drag to another day and keep their times. A token without
  `meetings:read` (an older pairing) gets the views without calendar
  entries; the Calendar says how to grant the scope
  ([calendars](calendar.md#access)).
- A Notion entry's pane shows its page (`dash_meeting_body`, read from
  the hub each time the entry changes), read-only, with a box that adds a
  point at the end of its Agenda section
  ([ADR 0041](../adr/0041-meeting-bodies.md)). Google entries have no
  page.
- Hand off (the pane, `H`, ⌘K, on every device) gives a task to an agent
  in T3 on a machine (`dash_handoff` in `app/src/handoff.rs`, the message
  and branch in `client/src/handoff.rs`). On a desktop the app is a
  machine itself (`app/src/machine.rs`): it reports its models and
  repositories to the hub every minute, starts its own hand-offs with
  `t3 thread start`, and runs the jobs other devices ask of it. Another
  machine gets a job through the hub. A task with a `thread` shows
  **Open in T3** on every device ([Hand off to T3](../handoff.md),
  [ADR 0025](../adr/0025-hand-off-to-other-machines.md)).
- Phones close the event stream in the background; the app reconnects and
  refreshes when it comes back to the front.

### The app's settings
`edge.yaml` (the hotkeys, how much text a capture reads, Start chat, the
hand-off folders, the meeting-note watcher, work mail, the hub address) is read and saved with `dash_settings` and
`dash_save_settings`, from Settings → Capture and keys and Connection. A
save is validated, written, and applied at once: the hotkeys are
registered again (the old ones come back if a new one is taken) and the
menu bar menu names them; a new hub address reconnects with the same
token. `dash_accessibility` reads the macOS Accessibility permission, and
with `ask` shows macOS's prompt and opens System Settings. The menu bar's
**Settings…** opens the dashboard at Settings → Capture and keys
(`app.html#settings/capture`, or a `route` event to an open window).

### Preferences
How projects are shown (alias, icon, colour, group) and the display
settings (theme, rows, Today's sections, week start, calendars shown, the
project filter and Today's Mine / Others / Everyone, both shared with the
[Today widget](#the-today-widget)) are read and saved with `dash_prefs` and
`dash_save_prefs` (`prefs:changed` follows). They live in `prefs.json`
in the app's data folder, behind the `PrefsStore` trait
(`client/src/prefs.rs`), until the hub can store them for every device
([ADR 0018](../adr/0018-dashboard-redesign.md)). Nothing there changes
Notion.

### Archived projects
Archiving is kept on the hub, so every device and agent hides the same
projects ([ADR 0020](../adr/0020-archived-projects-on-the-hub.md)).
Settings → Projects archives and restores with `dash_archive_project`, a
queued write (`projects.update`) that shows at once, waits while offline
and has Undo. The Projects view is read with `include_archived=true`, so
Settings can list archived projects; every other view gets what the hub
returns, without them, and the screens hide archived projects as well.
`project.changed` refreshes every view, and reaches tokens that read the
project's tasks or its calendar entries. On start, projects still marked
archived in `prefs.json` (from before) are queued for the hub on disk,
then cleared from the file.

### Layout
Three widths from the window's width: the phone under 700 px (tabs, menus
as bottom sheets), an icon rail to 1100 px, the full sidebar above. The
pane docks from 1180 px (on Today from where two columns still fit) and
otherwise lies over the list; on Calendar it lies over the grid, on the
side away from the open day. The look's colours and fonts are in
`ui/tokens.css`, shared with the capture form and the chat popup.

A tap or click outside a menu, sheet or the pane over the list only
closes it; it does not also act on what lies underneath (with a mouse, a
click on another row still opens that row). A tap beside the New task,
New entry or Hand off sheet leaves it open once something is typed.

On a touch screen (`TOUCH` in `ui/app/parts.js`):
- Controls that show on hover (Start, Set a date, Assign, a quiet
  priority) stay hidden; each row has ⋯ for its menu, as does a long
  press.
- A swipe right on an open task marks it done; a swipe left opens its
  date menu.
- A pull down from the top of a screen reads everything from the hub
  again (`ui/app/pull.js`).

On the phone:
- The back button closes the topmost menu, sheet or search first, then
  the pane. A pane opened from another pane is its own step back.
- A round New button sits above the tabs (a new entry on Calendar).
  Search fills the screen from the top. Date menus have "Pick a date…"
  for the system's date picker. Sheets that take several choices end in
  Done; tapping a greyed line says why.
- Bottom sheets and the pane's footer keep clear of the gesture bar. The
  Android activity lifts the web view above the keyboard, since edge to
  edge the window no longer resizes for it (`MainActivity.kt`).

### Pairing a device

On the VPS (see [deploy.md](../deploy.md#running-hub-commands-on-the-vps)):

```sh
atrium-hub token create pixel \
  --scope tasks:read --scope tasks:write:personal --scope tasks:write:work \
  --scope suggestions:review --scope capture --scope events --scope search \
  --scope meetings:read --scope meetings:write:personal --scope meetings:write:work \
  --qr http://hermes-live:7410
```

Scan the QR code with the phone's camera, or paste the
`atrium://pair?hub=…&token=…` link under **Connection**. The app checks the
hub and the token, then keeps the token in the keychain (macOS, Windows)
or in its private data folder (Android). The phone reaches the hub through
the Tailscale app.

## The Today widget

A desktop widget on macOS 14 and later, in medium, large and extra large,
and a home-screen widget on Android ([ADR 0027](../adr/0027-today-widget.md);
[on Android](#on-android) says what differs there). On the medium one, on the left is the day: the
weekday, the date, and the next two or three calendar entries still to
come or running, with a countdown to the next one. On the right are the
first three tasks of Today's lists: overdue, due today, in progress, then
up next (high-priority to-dos without a date). Each row has its status
icon, its project's colour, the title, "Overdue" or "Today", and "d/n" on a
parent task. With no entries left today, or without calendar access, the
date moves into a header line and four tasks fill the width, each with its
project. The footer has "+N more", "as of HH:MM" when the data is old, and
two chips for the filter: one cycles Everything → each account → each
group of projects, the other switches between Mine and Everyone. The
filter is the app's own: the window's project filter and Today's Mine /
Others / Everyone (`ui.focus` and `ui.todayScope` in the
[preferences](#preferences)), shown the same in the window and every
widget. A filter picked in the window that is none of the widget's steps
(some projects one by one) shows on the widget under the window's name
for it, and the chip goes on from there.

The large widget puts the date and the chips in a header line, the next
three entries side by side under it (one alone takes the whole width),
and the tasks with their project below. The extra large one is the
medium layout with room: five entries in the day column and the tasks
with their project. Without entries left, both show the tasks across the
width. How many tasks show depends on the height macOS gives the widget
(up to eight); in the day column, one or two entries let their titles
wrap.

Taps:
- On a status icon: steps the task (To do → In progress → Done). A task
  finished from the widget stays struck through in its place for 15
  minutes, and a second tap takes it back. A parent task's icon opens it.
- On a row: opens the task in the app (`atrium://open?task=<ref>`).
- Anywhere else: opens Today (`atrium://open?screen=today`).

```mermaid
sequenceDiagram
  participant W as Widget (WidgetKit extension)
  participant F as widget/ in the app's data folder
  participant A as App (Rust)
  participant H as Hub
  A->>F: today.json (every filter's board, Mine and Everyone)
  A->>W: reload (libAtriumWidget.dylib → WidgetCenter)
  W->>F: read today.json, state.json, actions/
  Note over W: a chip tap writes state.json and redraws at once
  W->>F: then a Darwin notification
  A->>F: takes the choice into prefs.json (the window follows), today.json names it
  W->>F: icon tap: actions/<n>.json, then a Darwin notification
  W->>W: redraws with the tap applied
  A->>F: takes the tap
  A->>H: PATCH /v1/tasks/{ref} (queued write, idempotency key)
  A->>F: today.json again, then a reload
```

- What the widget shows is worked out in `client/src/widget.rs`, with the
  rules of Today (`ui/app/today.js`, `ui/app/model.js`); the app's side is
  in `app/src/widget.rs`. The Swift code (`widget/macos/`) only draws the
  snapshot.
- The extension is sandboxed and reaches only
  `~/Library/Application Support/dev.atrium.edge/widget/`, by a temporary
  exception in its entitlements. Without a signing team there is no App
  Group, and a build with another identifier would need another path.
- The app writes the snapshot a second after the views, the connection or
  the preferences change, and once a minute. It asks WidgetKit to reload
  only when what the widget shows has changed, at most every 20 seconds,
  and at once after a tap. The widget redraws every minute for the
  countdown and reads the snapshot again after 15 minutes.
- When the app is not running, the widget keeps its last snapshot and says
  "as of"; taps wait in `actions/` until the app starts. Not paired, it
  says "Open Atrium to connect".
- In the dimmed desktop rendering, colour drops away: labels get outlines,
  done tasks stay struck through, and the icons keep their shape and fill.

Building and installing it: [App README](../../apps/edge/README.md#the-today-widget).

### On Android

A home-screen widget, 4×2 by default and resizable. It reads the same
snapshot, and its taps and chips do what they do on macOS; the drawing
and the wiring differ:

- With entries left today and at least 250 dp of width, the day column
  (weekday, date, the next entries) sits beside the tasks, with "+N
  more", "as of" and the chips below them. Otherwise the date and the
  chips head the tasks across the width. As many rows show as fit the
  height (up to eight); the project shows from 260 dp of width (420
  beside the day column). From Android 12 the portrait and landscape
  sizes each get their own layout.
- No countdown: entries say "10:30 – 11:00" (the next one's start in
  the accent), or "now · until 11:00" while they run. The widget is drawn again when an entry starts or ends
  (an inexact alarm, so while the phone is awake), when the snapshot gets
  old, after each background refresh, and every 30 minutes.
- The widget (Kotlin, in `app/gen/android/app/src/main/java/dev/atrium/edge/widget/`) runs in the
  app's process and reads `widget/` in the app's data folder directly.
  Rust asks for a redraw by writing `widget/reload`, which a
  `FileObserver` started with the activity answers (in place of
  `WidgetCenter`). A tap writes its file as on macOS, draws it at once and
  calls `WidgetBridge.wake()`, a JNI function in the Rust library (in
  place of the Darwin notification); the widget then keeps the process
  awake for six seconds, so the write can reach the hub before Android
  freezes the app in the background.
- **It refreshes in the background** ([ADR 0038](../adr/0038-android-widget-background-refresh.md)),
  so it keeps up without opening the app. A WorkManager job
  (`RefreshWorker`) runs every 15 minutes while a widget is on the home
  screen and there is a network. It calls `WidgetBridge.refresh(dataDir)`,
  a JNI function that loads the Rust library if the activity has not.
  With the app running in the process, its dashboard sends the queued
  writes and fetches Today, Tasks and Projects, and its loop writes the
  snapshot. Without it, a dashboard over the same cache, queue, token and
  preferences does that once, with no window (`widget::refresh`). A run
  stops after 45 seconds. The job then draws every widget.
- When Android has stopped the app, there is no Rust in the process to
  wake (`WidgetBridge.wake()` answers false): the widget draws taps and
  filter changes over its last snapshot and asks for a background run at
  once, which takes them, sends them through the write queue and fetches.
  A task finished from the widget keeps its place across runs: the holds
  are kept in `widget/held.json`. A row tapped then still
  opens its task: the link arrives before the page listens for `route`,
  so Rust keeps it for 20 seconds and the page takes it when it starts
  (`dash_take_route`).
- Colours follow the system's dark theme: from Android 12 the launcher
  switches them itself; the status icons are bitmaps and switch at the
  next drawing.

```mermaid
sequenceDiagram
  participant W as Widget (AppWidgetProvider, Kotlin)
  participant F as widget/ in the app's data folder
  participant A as App (Rust)
  participant H as Hub
  A->>F: today.json, then reload
  F--)W: FileObserver: reload
  W->>F: read today.json, state.json, actions/
  W->>F: icon tap: actions/<n>.json
  W->>W: draws the tap at once
  W->>A: WidgetBridge.wake() (JNI)
  A->>F: takes the tap
  A->>H: PATCH /v1/tasks/{ref} (queued write, idempotency key)
  A->>F: today.json again, then reload
```

Without the app running, the background job does the app's part:

```mermaid
sequenceDiagram
  participant J as RefreshWorker (every 15 min, or after a tap)
  participant R as Rust (WidgetBridge.refresh)
  participant F as widget/ and the app's cache
  participant H as Hub
  J->>R: refresh(dataDir), loading the library
  R->>F: takes actions/ and state.json, writes today.json
  R->>H: queued writes, then GET today, tasks, projects
  R->>F: today.json again
  R-->>J: written
  J->>J: draws every Today widget
```

## A capture, end to end

```mermaid
sequenceDiagram
  actor U as You
  participant E as Edge app
  participant H as Hub
  participant AI as AI router
  participant N as Notion
  U->>E: hotkey (Ctrl+Alt+T) on selected text
  E->>E: selection + 1,500 chars each side,<br/>app, window, URL (AX, or ⌘C fallback)
  E->>U: form opens at once
  E->>H: POST /v1/captures
  H->>AI: guess_task_properties
  AI-->>H: project, database, assignee, priority, due, title
  H-->>E: suggestion with guesses → fields fill in
  U->>E: edit, Submit
  E->>H: POST /v1/suggestions/{id}/accept
  H->>N: create task through the outbox
  Note over E,H: hub unreachable → the form uses cached lists<br/>and Submit queues locally, sent within a minute of reconnecting
```

Other ways in: the menu bar's **Capture selection**, `atrium://capture`
(for Raycast, Shortcuts, Stream Deck), `atrium://capture?text=…&url=…` with
given text, and `atrium://review` for the next pending suggestion.
`atrium://chat` and `atrium://chat?text=…` open [Start chat](../chat.md)
instead of the task form. On
Android, `atrium://capture?text=…` becomes a quick add.

## Meeting notes from OpenWhispr

On the desktop the app watches OpenWhispr's database
(`client/src/openwhispr.rs`, [ADR 0031](../adr/0031-meeting-notes.md)):

- Every minute it opens the database read-only and reads the notes that
  have a transcript and a summary and aren't deleted, those from before
  the app ran too.
- Each new or edited note goes to `inbox.add` as a meeting note, keyed
  `openwhispr:<note>`; `openwhispr-seen.json` in the app's data folder
  remembers which version went. The hub matches its Notion entry and
  refreshes the item with each edit until it is pushed.
- `meeting_notes` in `edge.yaml` (Settings → Capture and keys → Meeting
  notes) turns it off or points at another database. Without the
  database, as on a machine without OpenWhispr, it does nothing; a
  database that isn't shaped like OpenWhispr's is logged once and left
  alone.
- `cargo run -p atrium-edge-client --example openwhispr` reads the
  database the same way and prints the Notion entry each note matches,
  from the hub's `meetings.list`, without adding anything.

### Meeting attendees into OpenWhispr

In the same pass, a note being recorded, or just recorded, gets the
attendees of the Notion meeting it overlaps as its participants
(`client/src/openwhispr_attendees.rs`, [ADR 0042](../adr/0042-meeting-attendees-in-openwhispr.md)),
so OpenWhispr expects the right number of speakers and offers their names
when a speaker is labelled.

```mermaid
sequenceDiagram
  participant W as OpenWhispr
  participant A as Atrium app (every minute)
  participant H as Hub
  A->>W: meeting notes of the last 24 h (database, read-only)
  A->>H: meetings.list around them, people.list
  A->>A: the Notion meeting each note overlaps; its attendees but you, by first name
  A->>W: PATCH /v1/notes/{id} participants (local API)
```

- Only meeting notes with nobody but you among their participants: a list
  OpenWhispr took from a calendar invite is left alone.
- Names only, no emails: the first name, or the full name when two
  attendees share one (OpenWhispr's voice profiles go by first names).
  Attendees the hub has no name for are left out.
- Each note once: `openwhispr-attendees.json` in the app's data folder
  remembers the notes filled, so a participant you remove stays removed. A
  note with no meeting yet is tried again while it is recent.
- The write goes through OpenWhispr's local API, whose port and token it
  writes to `~/.openwhispr/cli-bridge.json` while it runs; the database is
  never written. Without OpenWhispr running, nothing happens.
- `meeting_notes.attendees` in `edge.yaml` (Settings → Meeting notes →
  *Give notes their meeting's attendees*) turns it off.

## Work mail from Apple Mail

The work Microsoft 365 account can't be read from the hub, so the app on
the Mac reads it from Apple Mail's store and classifies it here
(`client/src/workmail.rs`, the `mail` feature; [email](email.md),
[ADR 0033](../adr/0033-email-classification.md)):

- Every minute it reads new rows of the chosen account's Inbox
  (`client/src/applemail.rs`, read-only; the store's layout is in the
  [Apple Mail probe](../apple-mail-probe.md)). A cursor in
  `workmail.sqlite` in the app's data folder moves past each message once
  the hub has its items or its skip, so each is handled once and mail that
  came while the Mac was off is read at the next start. The first run
  reads `backfill_days` (3).
- Each email goes through the shared pipeline on the Mac's Ollama: rules
  (Apple Mail's own categories and the bulk-mail headers), the scorer,
  the small model when unsure, the 27b for actionable mail.
- **Bodies never leave the Mac.** The hub gets one item per ask (title,
  sender, date, a one-line reason) through `inbox.add`, or for skipped
  mail the sender, subject, date and why through `inbox.skip`. The
  scorer's embeddings and labels stay in `workmail.sqlite`; it refits from
  what the user did with the items and the Skipped log on the hub.
- While Ollama doesn't answer, mail waits in the store; while the hub
  can't be reached, the cursor stays. A message that fails three times is
  logged as skipped.
- The same classifier answers other tools at
  `POST http://127.0.0.1:7412/v1/email/classify` (an email as JSON in, the
  decision out; nothing stored; no token, like Ollama, and 403 to web
  pages). `work_mail.endpoint` moves or turns it off.
- Settings → Capture and keys → Work mail turns it on, picks the account
  (`dash_work_mail` lists Mail's accounts with their names from macOS),
  shows the watcher's state, and asks for **Full Disk Access**
  (`dash_full_disk_access` opens System Settings there; macOS has no prompt
  for it). The models and the endpoint are read when the app starts.
- `cargo run -p atrium-edge-client --features mail --example workmail -- <account> [days]`
  classifies recent mail the same way and prints the labels only, without
  sending anything.

## The Ollama gate
The hub reaches the Mac's Ollama (AI guesses, Gmail classification)
through a gate in the app, never Ollama's own port: Ollama takes no token,
and whoever reaches it could also create, copy, delete or pull models.
The gate ([`ollama_gate.rs`](../../apps/edge/client/src/ollama_gate.rs))
listens on `127.0.0.1:11435` and passes on only `GET /api/tags`,
`GET /api/ps`, `POST /api/chat` and `POST /api/embed`. It answers 403 to
everything else and to web pages (an `Origin`, or a `Host` that is a
name). `tailscale serve` publishes it on the tailnet
([deploy](../deploy.md#ai-on-the-mac)). `ollama_gate` in `edge.yaml`
(`listen`, `ollama_url`) moves it or turns it off with an empty `listen`;
it is read when the app starts.

## What capture can read

How much surrounding text an app exposes decides the quality of the
guesses. The [capture probe](../capture-probe.md) measures it per app and
holds the results table.

## Related

- [App README](../../apps/edge/README.md): setup, Android, signing, development, the fake hub
- [Hub](hub.md): the `/v1` capture routes and the outbox
- [AI and knowledge base](ai-kb.md): how the guesses are made
