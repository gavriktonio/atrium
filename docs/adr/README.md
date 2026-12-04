# Decision records

Each architecture decision record (ADR) captures one significant decision:
the context, what was decided and what follows from it. The pages
elsewhere in the wiki describe how things are now and link to the ADRs
that explain why.

| ADR | Decision | Status | Touches |
|---|---|---|---|
| [0001](0001-systems-of-record.md) | Notion is the source of truth for tasks, projects and meetings; Google Calendar is a projection | Accepted | [Notion](../components/notion.md) |
| [0002](0002-hosting-and-isolation.md) | The hub runs on the VPS as its own `atrium` user, tailnet only | Accepted, amended by 0039 | [Hub](../components/hub.md), [Deploy](../deploy.md) |
| [0003](0003-ai-policy.md) | Local Qwen first, cloud fallback for every job | Accepted, amended by 0008 | [AI](../components/ai-kb.md) |
| [0004](0004-hermes-and-external-surfaces.md) | Hermes becomes an MCP client; its relay and Toggl sync move into Atrium | Accepted | [Clients](../clients.md) |
| [0005](0005-mac-capture.md) | Capture through Atrium's own menu bar app, not Raycast | Accepted, extended by 0009 | [Edge app](../components/edge.md) |
| [0006](0006-language-and-stack.md) | Rust for the hub and edge app, TypeScript for the web UI | Accepted | all |
| [0007](0007-build-and-deploy.md) | CI-built static binary, release symlinks, sandboxed systemd, outbox + audit log in the store | Proposed | [Hub](../components/hub.md), [Deploy](../deploy.md) |
| [0008](0008-subscription-fallback-and-portable-embeddings.md) | ChatGPT subscription via the Codex CLI as fallback; Qwen3-Embedding on any machine | Accepted, amends 0003 | [AI](../components/ai-kb.md) |
| [0009](0009-cross-platform-edge-app.md) | Edge app split by OS dependency; the `/v1` capture API | Accepted, extends 0005, amended by 0030 | [Edge app](../components/edge.md), [Hub](../components/hub.md) |
| [0010](0010-api-access-and-mcp.md) | One service layer for REST and MCP, per-client scoped tokens, agents may write, task cache | Accepted | [Hub](../components/hub.md), [Clients](../clients.md) |
| [0011](0011-rename-to-atrium.md) | lifehub is renamed Atrium | Accepted | all |
| [0012](0012-connection-layer-and-code-mode.md) | Atrium is a connection layer; the operation catalog (OpenAPI) is the contract; agents with a shell use the `atrium` CLI | Accepted, builds on 0010 | [Hub](../components/hub.md), [Client and CLI](../components/cli.md), [Clients](../clients.md) |
| [0013](0013-dashboard-in-the-app.md) | The dashboard is the Atrium app (Tauri) on the desktop and Android, not a PWA; Rust owns cache, writes and live events | Accepted, builds on 0009 and 0012 | [Atrium app](../components/edge.md) |
| [0014](0014-start-chat-from-a-capture.md) | A Start chat popup next to the task form: capture → model + surface → a new T3 thread; Qwen in T3 through Pi; Hermes later | Accepted, builds on 0005 and 0009 | [Chat from a capture](../chat.md), [Atrium app](../components/edge.md) |
| [0015](0015-task-keys.md) | Tasks get short keys (`VOP-42`) assigned and resolved by the hub, per database, never reused; `expect_title` guards updates | Accepted, builds on 0012 | [Hub](../components/hub.md), [Client and CLI](../components/cli.md) |
| [0016](0016-calendars-and-google-projection.md) | Calendars: Notion and Google calendars in one meeting cache, written where they live, Notion entries projected one way into a Google calendar; service account; `meetings.*` | Accepted, amends 0001 | [Calendars and meetings](../components/calendar.md) |
| [0017](0017-rich-tasks.md) | Tasks carry their source status option and every other property; page bodies are read and written as Markdown, block by block; `tasks.body`, `databases.get` | Accepted, builds on 0001 and 0012, amended by 0021 | [Notion](../components/notion.md), [Client and CLI](../components/cli.md) |
| [0018](0018-dashboard-redesign.md) | The dashboard redesign: the Atrium look, three widths, Briefing, Tasks for everyone, Calendar grids, Review, the project filter, Undo on every action; project settings kept on the device behind `PrefsStore` until the hub stores them | Accepted, builds on 0013, amended by 0019 and 0020 | [Atrium app](../components/edge.md) |
| [0019](0019-delete-move-and-app-settings.md) | `tasks.delete` (to Notion's trash) on every surface; moving a task to another project in its database (`project_field`), by dragging in the app; `edge.yaml` and the Accessibility permission in Settings; the status box steps, finished tasks move at once | Accepted, amends 0018 | [Atrium app](../components/edge.md), [Hub](../components/hub.md), [Client and CLI](../components/cli.md) |
| [0020](0020-archived-projects-on-the-hub.md) | Archived projects live on the hub (`projects.update`); every read leaves them out unless `include_archived` or the project is named; the app archives through the hub and hands over its local archives once | Accepted, amends 0018 | [Hub](../components/hub.md), [Atrium app](../components/edge.md), [Client and CLI](../components/cli.md) |
| [0021](0021-rich-page-bodies.md) | Page bodies in Notion-flavored Markdown: toggles, callouts, tables, equations, media by URL, underline, colour and mentions are editable; a Notion-style block editor (`/` menu) in the task pane and the New task popup | Accepted, amends 0017 | [Notion](../components/notion.md), [Atrium app](../components/edge.md) |
| [0022](0022-task-sizes-and-subtasks.md) | Task sizes (Quick, Session, Feature) and Notion's sub-items as parent tasks and subtasks, independent of each other; progress and the next subtask counted on the hub; subtask order is the relation's order; one status icon (shape = size, fill = progress, open count) | Accepted, builds on 0017 and 0018, amended by 0029 | [Notion](../components/notion.md), [Hub](../components/hub.md), [Atrium app](../components/edge.md), [Client and CLI](../components/cli.md) |
| [0023](0023-hand-off-to-t3.md) | Hand a task off to an agent in T3 from the app: model, mode (plan first by default), the project's repository in a new worktree; the app sets it in progress once and the agent asks before marking it done; the thread is kept on the hub (`tasks.handoff`) and opens from every device | Accepted, builds on 0012 and 0014, amended by 0024 | [Atrium app](../components/edge.md), [Hub](../components/hub.md) |
| [0024](0024-hand-off-amendments.md) | Hand-off doesn't bring T3 forward; tasks without a folder run in T3's No project; agents name tasks by title linked to Notion, not by key (first message, skill, MCP instructions, a `url` column in the CLI's tables) | Accepted, amends 0023 | [Hand off to T3](../handoff.md), [Client and CLI](../components/cli.md) |
| [0025](0025-hand-off-to-other-machines.md) | Hand off to any machine through the hub: desktops report their models and repositories, projects name a repository on the hub, the popup (on any device) picks a machine, defaulting to the one you are on; other machines get a job | Accepted, builds on 0023 and 0024 | [Hand off to T3](../handoff.md) |
| [0026](0026-time-tracking-from-toggl.md) | Toggl → Notion time tracking moves from Hermes into a hub job with the same rules: changes since a cursor plus a 14-day window every 30 minutes, 30 days once a week instead of a separate check; writes through the outbox, a mirror for `time_entries.*`; the webhook relay is not moved | Accepted, builds on 0004 | [Time tracking](../components/time-tracking.md) |
| [0027](0027-today-widget.md) | The Today widget (macOS, Android later): Rust builds a snapshot of every filter's board from the dashboard's views; the sandboxed WidgetKit extension draws it and hands taps back as files in the app's data folder (no App Group without a signing team); taps are the app's queued writes; a Swift library in the app reloads the widget | Accepted, builds on 0013, 0018 and 0022, amended by 0038 | [Atrium app](../components/edge.md#the-today-widget) |
| [0028](0028-task-dependencies.md) | Notion's dependencies (`Blocked by` / `Blocking`) as `blocked_by` and `blocking`, in one database; `blocked` worked out on the hub while a blocker is open, the status never changed; loops refused; `unblocked` in Review; rows say what blocks them, finishing a task says what it frees | Accepted, builds on 0022, amended by 0032 | [Notion](../components/notion.md), [Hub](../components/hub.md), [Atrium app](../components/edge.md), [Client and CLI](../components/cli.md) |
| [0029](0029-task-order-and-finished-tasks.md) | Lists order tasks by status and priority, To do as Next, the rest, Someday; subtasks play no part. Finished tasks recede: a folded Done group at the end of every list, searchable; the board keeps Done; Done today open, Review's Recently done folded; Up next on the project page; finished subtasks folded in the pane; finished rows dimmed | Accepted, amends 0022 | [Atrium app](../components/edge.md) |
| [0030](0030-inbox-items.md) | The Inbox holds inbox items: one thing to decide each (a suggestion with one action: new task, change task or new calendar event; or a meeting note to push and process), grouped by source; states ready, processing, done, dismissed, snooze as a time; Accept, Hand off (a T3 thread, the item leaves the Inbox) and Dismiss; `inbox.*`; a Skipped log for email | Accepted, builds on 0010, 0012, 0016, 0018 and 0025, amended by 0031 | [Hub](../components/hub.md), [Atrium app](../components/edge.md), [Client and CLI](../components/cli.md) |
| [0031](0031-meeting-notes.md) | Meeting notes: the app watches OpenWhispr read-only and adds every finished note (past ones too), corrections following until it is pushed; the hub matches the Notion entry the recording overlaps; Push goes under "AI Summary" on it, another entry, or a new Notion entry chosen in the app; Process is the note's hand-off, the note staying in the Inbox until the agent completes it | Accepted, amends 0030, amended by 0036 and 0042 | [Calendars and meetings](../components/calendar.md), [Atrium app](../components/edge.md) |
| [0032](0032-blocked-tasks-in-the-app.md) | Blocked tasks in the pane: a red Waiting for box (blockers with who and when, the last open task down each chain, the Waiting On note), a green Ready to start box, Holding up with "frees it"; a back trail between linked tasks (⌘[); pickers grey out loops and create a new blocker from what is typed; "Waiting for" wording; `tasks.create` takes `blocking`; a `waiting_on` mapping field | Accepted, amends 0028 | [Atrium app](../components/edge.md), [Hub](../components/hub.md), [Notion](../components/notion.md), [Client and CLI](../components/cli.md) |
| [0033](0033-email-classification.md) | Email is classified on the Mac in four steps: header rules and Apple's categories, an embedding scorer (qwen3-embedding plus a head refit from decisions), qwen3.5:4b only when unsure, qwen3.8:27b to write items for actionable mail; Gmail on the hub, work mail in the app with bodies kept on the Mac; `POST /v1/email/classify` on both | Accepted, builds on 0003, 0008 and 0030 | [Email](../components/email.md) |
| [0034](0034-learning-from-dismissals.md) | Dismissing an item can say why (`inbox.feedback`: not for me, handled already, wrong details, automated, and a comment); the email scorer learns the reason as a label and the models read the comments of similar earlier emails as lessons | Accepted, builds on 0030 and 0033 | [Email](../components/email.md#learning) |
| [0035](0035-self-hosted-runners.md) | CI runs on self-hosted runners on the Mac: two arm64 Linux containers in Colima and a macOS LaunchAgent, picked by repository variables that default to them; release builds cross-compile with cargo-zigbuild, Android builds on the Mac; a pre-push hook runs CI's checks first | Accepted, amends 0007 | [CI and the runners](../ci.md) |
| [0036](0036-process-a-note-again.md) | A meeting note can be processed again (another model, say), processed or done; a done note comes back to the Inbox while it runs; the agent takes a fresh look and earlier items stay; a Done section in the app | Accepted, amends 0031 | [Calendars and meetings](../components/calendar.md), [Atrium app](../components/edge.md) |
| [0037](0037-every-task-has-a-status.md) | Every task has a status: the hub and the Notion connector refuse a new task without one, and a change to a task that has none must give one; agents pick it or ask the user; the app sends To do; Review flags `no_status` | Accepted | [Hub](../components/hub.md), [Notion](../components/notion.md), [Atrium app](../components/edge.md), [Client and CLI](../components/cli.md), [Clients](../clients.md) |
| [0038](0038-android-widget-background-refresh.md) | The Android widget refreshes in the background: a WorkManager job every 15 minutes, and one at once after a tap with the app not running, runs Rust's refresh over JNI with or without the app (taps sent through the write queue, views fetched, snapshot written); holds kept in `held.json` | Accepted, amends 0027 | [Atrium app](../components/edge.md#on-android) |
| [0039](0039-shared-calendars.md) | Shared calendars controlled from Notion: a Recurring events database whose rows become occurrence pages 8 weeks ahead (series changes reach every future occurrence except parts changed by hand; removed ones stay removed), and a Calendar connections database whose rows send entries to someone's Google calendar (one-way or two-way: edits go to Notion, deletes hide it for them, new events become entries) or as an ICS subscribe link served by the hub on its one public port (443, TLS from Let's Encrypt, feeds only); the projection becomes the `config` connection | Accepted, amends 0002 and 0016 | [Calendars and meetings](../components/calendar.md) |
| [0040](0040-work-discord-bot.md) | The work Discord bot is Atrium's own (`apps/discord`), not Hermes: a `codex app-server` on the owner's ChatGPT subscription whose only tool is the bot's own `atrium` (a dynamic tool; Codex's tools off and the model patched out of code mode), run by the bot without a shell; deletes wait for a button; the `discord-work` token reaches the work account only; everyone in the server has the same access, in any channel (a thread per question); DMs need the owner's approval per person; runs and tool calls logged per Discord user | Accepted, builds on 0004, 0008, 0010 and 0012, amended by 0043 | [Discord bot](../components/discord.md), [Deploy](../deploy.md#discord-bot) |
| [0041](0041-meeting-bodies.md) | A Notion calendar entry's page body is read (`meetings.body`) and written through `meetings.update` with the task body's code: `append_body`, `body` with `body_version`, and `append_under` to add at the end of a heading's section (an agenda point, once only); Google entries have none; the Discord bot adds points under Agenda | Accepted, amends 0016 and 0017 | [Calendars and meetings](../components/calendar.md#page-bodies) |
| [0042](0042-meeting-attendees-in-openwhispr.md) | The app on the Mac gives an OpenWhispr meeting note with no participants the attendees of the Notion meeting it overlaps, by first name and never with emails, through OpenWhispr's local API (not its database), once per note; the registry reads guests' names from calendar attendees; `people.list` (`atrium people`, `list_people`) is the who's who | Accepted, amends 0031 | [Atrium app](../components/edge.md#meeting-attendees-into-openwhispr), [Calendars and meetings](../components/calendar.md#meeting-notes) |
| [0043](0043-owner-dm-access.md) | The Discord bot uses a second, optional hub token (`discord-owner`, the owner's agents' scopes: every account) only in the owner's own DM with it, deletes confirmed there included; everywhere else, the owner's turns in the server too, it uses `discord-work`, since teammates share those conversations | Accepted, amends 0040 | [Discord bot](../components/discord.md), [Deploy](../deploy.md#discord-bot) |

```mermaid
flowchart LR
  a3["0003 AI policy"] -- "amended by" --> a8["0008 subscription fallback,<br/>portable embeddings"]
  a5["0005 Mac capture"] -- "extended by" --> a9["0009 cross-platform edge app"]
  a4["0004 Hermes"] --> a10["0010 API access and MCP"]
  a9 --> a10
  a10 --> a12["0012 connection layer,<br/>API as the contract"]
  a9 & a12 --> a13["0013 dashboard in the app"]
  a5 & a9 --> a14["0014 start chat<br/>from a capture"]
  a14 & a12 --> a23["0023 hand off<br/>tasks to T3"]
  a23 -- "amended by" --> a24["0024 quiet hand-off,<br/>No project, task names"]
  a23 & a24 --> a25["0025 hand off to<br/>other machines"]
  a4 --> a26["0026 time tracking<br/>from Toggl"]
  a4 & a8 & a12 --> a40["0040 work<br/>Discord bot"]
  a12 --> a15["0015 task keys"]
  a12 --> a17["0017 rich tasks"]
  a17 -- "amended by" --> a21["0021 rich page bodies,<br/>block editor"]
  a13 --> a18["0018 dashboard redesign"]
  a17 & a18 --> a22["0022 task sizes,<br/>subtasks"]
  a13 & a18 & a22 --> a27["0027 Today widget"]
  a22 --> a28["0028 task<br/>dependencies"]
  a28 -- "amended by" --> a32["0032 blocked tasks<br/>in the app"]
  a22 -- "amended by" --> a29["0029 task order,<br/>finished tasks"]
  a12 & a16 & a18 & a25 --> a30["0030 inbox items"]
  a9 -- "amended by" --> a30
  a30 -- "amended by" --> a31["0031 meeting notes"]
  a31 -- "amended by" --> a36["0036 process a<br/>note again"]
  a31 -- "amended by" --> a42["0042 meeting attendees<br/>in OpenWhispr"]
  a12 & a30 --> a37["0037 every task<br/>has a status"]
  a27 -- "amended by" --> a38["0038 Android widget<br/>background refresh"]
  a18 -- "amended by" --> a19["0019 delete, move,<br/>app settings"]
  a18 -- "amended by" --> a20["0020 archived projects<br/>on the hub"]
  a1["0001 systems of record"] -- "amended by" --> a16["0016 calendars,<br/>Google projection"]
  a2 -- "amended by" --> a39
  a16 -- "amended by" --> a39["0039 shared calendars:<br/>series, connections"]
  a16 & a17 -- "amended by" --> a41["0041 meeting<br/>page bodies"]
  a40 -- "amended by" --> a43["0043 owner's DM<br/>reaches every account"]
  a12 --> a16
  a2["0002 hosting"] --> a7["0007 build and deploy"]
```

Questions that are not decided yet are in [Open questions](../open-questions.md).

## Writing one

- Add `NNNN-short-title.md` with the next free number, and list it in this
  table and in [SUMMARY.md](../SUMMARY.md).
- Start with `# NNNN: Title` and a `Status:` line (Proposed, Accepted,
  Superseded by NNNN) with the date.
- Sections: Context, Decision, Consequences. Keep it short.
- An accepted ADR is not rewritten. A later decision gets a new ADR that
  amends or supersedes it, and the old one's status line links to it.
- Update the pages the decision touches, so they describe the new state.
