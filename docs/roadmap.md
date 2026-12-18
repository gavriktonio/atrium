# Roadmap and work breakdown

The first vertical slice is **"add as task" from anywhere on the Mac**
([ADR 0005](adr/0005-mac-capture.md)). Each milestone ends in something
usable. The checkboxes below are the source of truth for status; the
[plan overview](plan.html) shows the same plan as one page.

```mermaid
flowchart LR
  m0["M0 Foundations"]:::done
  m1["M1 Notion"]:::most
  m2["M2 AI + KB"]:::most
  m3["M3 Capture"]:::most
  m4["M4 API, MCP"]:::most
  m4b["M4b Connection layer"]:::most
  m5["M5 Meetings"]:::most
  m6["M6 Dashboard"]:::most
  m7["M7 Migrate from Hermes"]:::todo
  m8["M8 Email"]:::most
  m9["M9 More knowledge"]:::todo
  m0 --> m1 & m2 & m3
  m1 & m2 --> m3
  m1 --> m4
  m3 --> m5
  m4 --> m4b
  m4b --> m5 & m6 & m7 & m8
  m2 --> m9
  classDef done fill:#def3e7,stroke:#1d7a4c,color:#16202c
  classDef most fill:#e4ebfb,stroke:#2650c0,color:#16202c
  classDef todo fill:#f4f6f9,stroke:#8a96a6,color:#16202c,stroke-dasharray: 5 5
```

Green: done. Blue: mostly done, items open below. Dashed: not started.
Arrows show what each milestone builds on.

## Parallel tracks

With the core contracts in `crates/core` fixed, M0–M3 run as four parallel
tracks, each in its own worktree and PR:

| Track | Owns | Depends on | Needs from the user |
|---|---|---|---|
| A: M0 hub + deploy ([hub](components/hub.md)) | `apps/hub`, `crates/store`, `deploy/` | none | sudo on the VPS for the `atrium` user |
| B: M1 Notion ([connector](components/notion.md)) | `connectors/notion` | none (core only) | Notion integration tokens (personal, work) |
| C: M2 AI + KB ([page](components/ai-kb.md)) | `crates/ai`, `crates/kb` | none (core only) | OpenAI API key; Ollama reachable on the tailnet |
| D: M3 capture ([edge app](components/edge.md)) | `apps/edge` (+ the `/v1` capture API in `apps/hub`) | none (core only) | Accessibility permission for the app |

Integration afterwards: `guess_task_properties` (B + C) and the form's Submit
(B + D) flow through the hub API (A).

## M0: Foundations
- [x] Confirm the stack (ADR 0006): Rust
- [x] Workspace skeleton: lint/format/test, CI on GitHub, `AGENTS.md`, core contracts
- [x] Config (YAML + schema validation, `--check-config`) and secrets (EnvironmentFile from sops/age on the Mac), with no secrets in the repo
- [x] Hub service: health endpoint, SQLite + migrations, structured logs, graceful shutdown, outbox + audit log
- [x] VPS: `atrium` Unix user, systemd unit, tailnet-only bind, nightly SQLite backup, deploy script ([deploy.md](deploy.md); provisioning not yet run)
- [x] Release builds: static musl binary from CI on tags

## M1: Notion connectivity
- [x] Thin Notion client for API 2025-09-03 (data sources), with multiple workspaces/tokens and rate limiting
- [x] Project discovery: crawl project pages → child task/calendar databases → project registry
- [x] Schema introspection + mapping engine (two-way value maps, Notion users, passthrough)
- [ ] Mapping wizard (CLI): AI drafts the mapping YAML, the human reviews it (heuristic draft done: `notion-dev draft-mapping`)
- [x] Incremental sync into the canonical store (local task cache, every 60 s, hourly full pass for removals); outbox + audit log for writes
- [x] CLI: `atrium-hub tasks today|list|sync`, `atrium-hub notion create-task`
- [x] Task sizes and sub-items ([ADR 0022](adr/0022-task-sizes-and-subtasks.md)): `size`, `parent` and `subtasks` mapping fields, read and written (subtask order through the relation; unverified that Notion keeps it)
- [x] Task dependencies ([ADR 0028](adr/0028-task-dependencies.md)): `blocked_by` and `blocking` mapping fields (Notion's dependency relation), `blocked` worked out on the hub, loops refused, `unblocked` in reviews
- [x] Rich tasks ([ADR 0017](adr/0017-rich-tasks.md)): every status option, every other property (read and write by name, `databases.get`), page bodies as Markdown (`tasks.body`, replace block by block, append)
- [ ] Rich tasks, later: filter `tasks.list` by status option or property; edit read-only bodies' supported blocks around the others; relations shown by title

## M2: AI layer + knowledge base foundation
- [x] AI router: Qwen over tailnet → cloud fallback (ChatGPT subscription via Codex, or OpenAI API); structured output; prompt templates in the repo (ADR 0008)
- [x] Knowledge base core: document model, ingestion interface (any source can push docs), chunking, FTS5 + `sqlite-vec`, embeddings provider (Qwen3-Embedding-0.6B on the Mac/PC, ADR 0008)
- [x] First ingestion source: the Notion project pages, every account (`atrium-hub kb ingest|search|stats`)
- [x] Jobs: `guess_task_properties(selection, context, source_app)` → project, database, assignee, priority, due, title
- [ ] Eval set built from real captures (harness + 14 invented cases done; add real, anonymised captures)

## M3: Capture anywhere (first user-facing slice)
Split so a Windows backend can follow (ADR 0009).
- [ ] Spike: AX selection + surrounding text in OpenWhispr, Notion, Chrome/Safari, Mail, a native editor (`probe` done; results to fill in [capture-probe.md](capture-probe.md))
- [x] Edge app (menubar): global hotkey, AX capture, clipboard fallback, app/window/URL metadata
- [x] Suggestion form: guessed fields as editable dropdowns (project, database, assignee, priority, due) → Submit → Notion
- [x] Hub side: `/v1` capture API (form options, captures → suggestions, accept/dismiss), registry + people from Notion, background outbox flush
- [x] `atrium://capture` URL scheme (Services menu item deferred, ADR 0009)
- [x] Offline behaviour: queue captures when the hub is unreachable
- [ ] Windows capture backend (UI Automation) and its probe run
- [x] Start chat from a capture: popup with model + surface → a new T3 thread; Qwen in T3 through Pi ([ADR 0014](adr/0014-start-chat-from-a-capture.md))
- [ ] Start chat on Hermes (Discord): needs a kickoff Hermes keeps as one session, and a model choice (own ADR)

## M4: API, MCP, T3 and Hermes
Decisions in [ADR 0010](adr/0010-api-access-and-mcp.md); setup in [clients.md](clients.md).
- [x] Per-client tokens with scopes (`atrium-hub token create|list|revoke`); the M3 token keeps working
- [x] REST task routes + SSE `/v1/events`, one service layer shared with MCP
- [x] MCP server at `/mcp` (Streamable HTTP): `today`, `list_tasks`, `review_tasks`, `get_task`, `get_task_body`, `get_database`, `list_projects`, `create_task`, `update_task`, `create_suggestion`, `search_context`
- [x] T3 skill (`integrations/skills/atrium`)
- [ ] Register it in Claude Code / Codex on the Mac and PC (needs port 7410 in the tailnet policy, and a token per client)
- [ ] Optional [MCP registration for Hermes](clients.md#hermes)
- [x] `upcoming_events`: as `meetings.list` and the MCP tool `list_meetings` (ADR 0016)

## M4b: Connection layer and code mode
Atrium's core is a connection layer for agents and non-agents alike, and
its operation catalog is the contract ([ADR 0012](adr/0012-connection-layer-and-code-mode.md)).
- [x] Operation catalog (`apps/hub/src/ops.rs`): ids `<resource>.<verb>`, scope, effect, types; the router mounts exactly these
- [x] OpenAPI 3.1 at `GET /v1/openapi.json` and `atrium-hub openapi`, schemas from the core types (`schema` feature); checked-in copy [`docs/api/openapi.json`](api/openapi.json) kept current by a test
- [x] MCP tools name their operation in `_meta`; the schema-only enum copies are gone
- [x] `atrium-client` (`crates/client`): one typed client, used by the edge app
- [x] `atrium` CLI (`apps/cli`): shortcuts, `ops` and `call <id>` for any operation, `events`; built for Linux in releases
- [x] Skill: agents with a shell use the CLI, MCP otherwise
- [x] CLI and skill on the Mac for Claude Code and Codex (token `agents-mac`, in the keychain)
- [ ] CLI and skill on the PC
- [x] [CLI and skill for Hermes](clients.md#hermes-cli-and-skill) in the owner's terminal sandboxes
- [x] `meetings.*` and `calendar.status` in the catalog (ADR 0016)
- [ ] New domains as catalog resources: `time_entries.*` (M7); `messages.*` (M8) done
- [x] Reassess MCP `search` + `call` after passing 30 operations (TAS-233). [Keep named tools](adr/0012-connection-layer-and-code-mode.md#mcp-discovery-review) for common calls and use the CLI for chaining. No hub sandbox.

## M5: Meetings
Calendars are in ([ADR 0016](adr/0016-calendars-and-google-projection.md),
[Calendars and meetings](components/calendar.md)).
- [x] Notion calendar databases synced into a meeting cache (`entity: events` mappings, time zone per calendar)
- [x] Google Calendar connector (service account): shown calendars read, written where `writable`
- [x] Project Notion entries into a Google calendar Atrium owns (one way, outbox, drift check, mass-delete guard)
- [x] `meetings.list|get|create|update|delete` and `calendar.status`; scopes `meetings:read|write`; `atrium meetings`; MCP tools
- [x] Meeting page bodies ([ADR 0041](adr/0041-meeting-bodies.md)): `meetings.body`, body writes on `meetings.update` with `append_under` (an agenda point), `atrium meetings body`, `get_meeting_body`; the page in the app's meeting pane
- [x] The app: Schedule on Today, Calendar view with New entry, edit and delete
- [ ] Set up on the VPS: service account, the "Atrium" calendar, the TRL Calendar mapping, `writable: true` for work ([runbook](deploy.md#google-calendar))
- [x] Edge app: OpenWhispr watcher (read-only DB), past notes too, corrections followed until pushed ([ADR 0031](adr/0031-meeting-notes.md))
- [x] Note → calendar event → Notion meeting page (matched by time; created in a calendar the user picks if missing; Notion is the source of truth)
- [x] Meeting notes as inbox items: Push to Notion (under AI Summary) and Process (an agent adds one item per action) ([ADR 0030](adr/0030-inbox-items.md), [ADR 0031](adr/0031-meeting-notes.md))
- [x] Notion meeting attendees into OpenWhispr notes by name, for speaker labels; `people.list` as the who's who ([ADR 0042](adr/0042-meeting-attendees-in-openwhispr.md))
- [x] Recurring series from a Notion database, made as occurrence pages 8 weeks ahead ([ADR 0039](adr/0039-shared-calendars.md))
- [x] Calendar connections from a Notion database: Google calendars (one-way or two-way) and ICS subscribe links; the projection becomes one of them (ADR 0039)
- [ ] Set up on the VPS: the Recurring events and Calendar connections databases in the work workspace, `calendars:` in the config, port 443 for subscribe links ([runbook](deploy.md#shared-calendars))
- [ ] Later: Outlook/Microsoft 365 and CalDAV connections, invitations and RSVP (needs OAuth as the user)

## M6: Dashboard v1 (the Atrium app)
The dashboard is part of the Tauri app, on the desktop and Android, not a
PWA ([ADR 0013](adr/0013-dashboard-in-the-app.md)).
- [x] TypeScript types generated from `docs/api/openapi.json`; `tsc` in CI
- [x] Store, write queue and live sync in `atrium-edge-client` (cache first, optimistic writes, SSE → refetch), tested against a fake hub
- [x] Today (overdue, today, next 7 days, pending suggestions), Inbox/Triage, Projects, task and suggestion panes, quick add
- [x] Desktop: dashboard window (tray → Open Atrium, `atrium://open`); `tasks.update` takes `assignees`
- [x] Pairing: `atrium-hub token create --qr`, `atrium://pair` links, token in the keychain or the app's private folder
- [ ] Android build verified on the emulator and a phone (`cargo tauri android build`), then a CI job that builds the APK
- [x] Meetings on Today and a Calendar view (`meetings.list`, ADR 0016)
- [x] Redesign ([ADR 0018](adr/0018-dashboard-redesign.md)): the Atrium look, Briefing, Tasks for everyone (list and board), Calendar week, month and agenda, Review, project pages, project filter, ⌘K, New task with a typed line, Undo on every action, Settings
- [x] Delete tasks on every surface (`tasks.delete`), move them between projects by dragging (`project_field`), the app's settings and the Accessibility permission in Settings, a status box that steps ([ADR 0019](adr/0019-delete-move-and-app-settings.md))
- [x] Archived projects kept on the hub and hidden from every read unless asked for ([ADR 0020](adr/0020-archived-projects-on-the-hub.md))
- [x] Hand off a task to an agent in T3 (model, plan first by default, the project's repository in a new worktree), the thread kept on the hub and opened from every device ([ADR 0023](adr/0023-hand-off-to-t3.md), [guide](handoff.md))
- [x] Hand off from any device to any machine with the app, through the hub; projects name a repository, machines report theirs ([ADR 0025](adr/0025-hand-off-to-other-machines.md))
- [x] Task sizes and subtasks ([ADR 0022](adr/0022-task-sizes-and-subtasks.md)): one status icon (shape = size, fill = progress), parent tasks folding their subtasks in every list, the board and the pane, progress and next subtask from the hub, reorder by dragging, to-dos into subtasks
- [x] Task dependencies ([ADR 0028](adr/0028-task-dependencies.md)): rows say what blocks them, the pane lists both sides, blocked tasks in Today, Review and the lists' Blocked filter, finishing a task says what it frees
- [x] Task pane redesign and blocked tasks ([ADR 0032](adr/0032-blocked-tasks-in-the-app.md)): header chips and quiet Details; Waiting for, Ready to start and Holding up in the pane; a back trail between linked tasks; pickers that create a new blocker; `tasks.create` takes `blocking`; a `waiting_on` mapping field
- [ ] Project settings (aliases, icons, groups) stored on the hub, so every device shares them; checklist counts on list rows; each database's statuses as board columns; what "Still relevant" stores; snooze; a "Not sent · Retry" state from the outbox
- [x] Inbox v2 ([ADR 0030](adr/0030-inbox-items.md)): inbox items (one action each, grouped by source), `inbox.*` in the API, CLI and MCP, the app's Inbox with Hand off, Snoozed and the Skipped log
  - [x] The hub: inbox items, `inbox.*` operations and scopes, suggestions copied in and kept as aliases, the Skipped log
  - [x] `atrium inbox ...`, the MCP tools `inbox_list`, `inbox_get`, `inbox_add`, `inbox_complete`, `inbox_return`, and the skill
  - [x] The app's Inbox: grouped by source and folding, Accept with edits, Snoozed, meeting-note steps, the Skipped log
  - [x] Hand off an item with a comment, here or on another machine (`inbox.handoff.request`)
- [ ] Windows build of the app
- [x] The Today widget on macOS and Android ([ADR 0027](adr/0027-today-widget.md)): the day beside the tasks that matter now, a tap steps a task, one filter shared with the window
- [x] The Android widget refreshes in the background every 15 minutes and sends its taps without the app ([ADR 0038](adr/0038-android-widget-background-refresh.md))
- [ ] Later: Android share target, push notifications (needs an ADR)

## M7: Migrate from Hermes
- [x] Notion Tasks webhook relay: not moved. Hermes's relay only forwarded tasks delegated to Crisp, a property that is gone, and it was already off; Atrium's 30–60 s poll covers the rest, so no public ingress
- [x] Toggl → Notion time-tracking sync → Atrium job ([ADR 0026](adr/0026-time-tracking-from-toggl.md), [time tracking](components/time-tracking.md))
- [ ] `time_entries.*` operations for reads (TAS-229)
- [x] Turn off the Hermes versions once Atrium's are verified: Toggl jobs paused, the relay's public Caddy route removed (2026-11-11)

## M8: Email
Both mailboxes become inbox items, classified on the Mac only ([email](components/email.md)).
- [x] Local-only AI jobs wait for the Mac in a persistent queue on the hub; `local_jobs.status`
- [x] Personal Gmail connector: OAuth as the user, Pub/Sub pull, history cursor, 90-day bodies; `messages.list|get`
- [ ] Set up Gmail on the VPS ([runbook](deploy.md#gmail))
- [x] Classifier ([ADR 0033](adr/0033-email-classification.md)): rules, an embedding scorer that learns from decisions, a small model when unsure, the 27b for actionable mail; one inbox item per action, the rest to the Skipped log; `email.classify` on the hub and the Mac; an invented eval set
- [x] Probe Apple Mail's local store for the work account ([findings](apple-mail-probe.md))
- [x] Work email from Apple Mail in the app on the Mac; bodies stay on the Mac
- [ ] Turn on work mail in the app (Settings → Capture and keys → Work mail, Full Disk Access)
- [ ] Sort obvious Gmail on the VPS while the Mac is off (ADR 0033, later)
- [ ] Notifications for important email

## Work Discord bot
Atrium's own bot in the team's server ([ADR 0040](adr/0040-work-discord-bot.md),
[Discord bot](components/discord.md)).
- [x] `apps/discord`: a `codex app-server` on the ChatGPT subscription whose only tool is the bot's `atrium` (the CLI, run by the bot: no shell, an allow-list, every event checked); Codex's own tools off and the model patched out of code mode; deletes wait for a button
- [x] Answers mentions in every channel of the configured servers, in a thread per question; DMs approved by the owner per person with buttons
- [x] Work-only token `discord-work`; per-person hourly limit, two answers at a time; runs and tool calls logged per Discord user
- [x] Set up on the VPS: the Discord application, the token, Codex signed in, the service ([runbook](deploy.md#discord-bot)); live since 2026-11-18
- [x] "Add to the next meeting" by asking the bot: `meetings.body` allowed, a rule to add a short point under Agenda (TAS-364, [ADR 0041](adr/0041-meeting-bodies.md))
- [x] The owner's DM reaches every account with an optional `discord-owner` token; the server stays work-only ([ADR 0043](adr/0043-owner-dm-access.md))
- [ ] "Add to meeting" message command with a menu of upcoming meetings (TAS-364); the hub side is done
- [ ] Slash commands, task cards with buttons; the person who asked in the hub's audit log

## M9: More knowledge sources
- [ ] Meeting notes, email summaries, repo docs, PDFs, a Markdown notes folder

## Later
Raycast extension, widgets, more capture paths
(share sheet, screenshot OCR, voice), more connectors, a rules UI, weekly
review.
