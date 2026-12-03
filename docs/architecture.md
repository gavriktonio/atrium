# Architecture

How Atrium fits together: where each part runs, the concepts shared by
every module, and the security model. The decisions behind it are in the
[decision records](adr/README.md); terms are in the [glossary](glossary.md).

## Topology

```mermaid
flowchart LR
  subgraph sor["Systems of record"]
    np["Notion personal"]
    nw["Notion work"]
    gc["Google Calendar"]
    gm["Gmail"]
  end
  subgraph vps["VPS hermes-live (tailnet only)"]
    subgraph hub["Atrium hub"]
      conn["connectors"] --> sync["sync engine"] --> store[("store (SQLite)")]
      store --> bus["event bus / rules"]
      ai["AI router"]
      kb["knowledge index<br/>FTS5 + vectors"]
      svc["service layer"]
      outbox["outbox + audit log"]
      rest["REST + SSE /v1"]
      mcp["MCP /mcp"]
    end
    hermes["Hermes (client)"]
    discord["Discord bot<br/>Codex + atrium CLI"]
  end
  subgraph mac["Mac (antons-macbook-pro)"]
    edge["Atrium app<br/>dashboard, capture hotkey,<br/>OpenWhispr and work-mail watchers"]
    ollama["Ollama<br/>qwen3.8:27b, qwen3-embedding"]
    ow[("OpenWhispr DB<br/>read-only")]
    agents["Claude Code, Codex, T3"]
  end
  pc["Windows PC<br/>Ollama, agents"]
  phone["Android phone<br/>Atrium app (dashboard)"]
  cloud["ChatGPT via Codex,<br/>or OpenAI API"]

  np & nw <--> conn
  gc <--> conn
  gm -- "read-only, Pub/Sub pull" --> conn
  outbox --> np & nw & gc
  svc --> store & outbox & kb
  rest & mcp --> svc
  edge -- "/v1" --> rest
  edge -.-> ow
  agents -- "/mcp" --> mcp
  pc -- "/mcp" --> mcp
  hermes -- "/mcp" --> mcp
  discord -- "/v1 (CLI), work only" --> rest
  discord -. "agent" .-> cloud
  phone -- "/v1 (Tailscale)" --> rest
  ai --> ollama
  ai -. "fallback" .-> cloud
  kb -- "embeddings" --> ollama
  classDef planned stroke-dasharray: 5 5
```

Dashed: planned, not built yet. Each part has its own page: the
[hub](components/hub.md), the [Notion connector](components/notion.md),
[AI and the knowledge base](components/ai-kb.md),
[calendars](components/calendar.md) and the [Atrium app](components/edge.md).

The hub owns credentials, sync state and the API. The Mac contributes local
compute (Qwen), local data (OpenWhispr) and desktop surfaces. When the Mac is
offline, the hub keeps syncing; AI jobs either fall back to the cloud or wait
in a queue, depending on their privacy class.

## Main flows

| Flow | Where it is described |
|---|---|
| Capture → suggestion → Notion task | [Edge app: a capture, end to end](components/edge.md#a-capture-end-to-end) |
| OpenWhispr note → Inbox → Notion meeting page | [Calendars and meetings: meeting notes](components/calendar.md#meeting-notes) |
| Any write to an external system | [Hub: write path](components/hub.md#write-path) |
| Reads (`today`, `list_tasks`) | [Hub: read path](components/hub.md#read-path) |
| Calendars: sync, writes, the Google projection | [Calendars and meetings](components/calendar.md) |
| Recurring series, calendar connections, two-way edits, subscribe links | [Calendars and meetings](components/calendar.md#recurring-series) |
| AI jobs and fallback | [AI router](components/ai-kb.md#ai-router) |
| Knowledge ingest and search | [Knowledge base](components/ai-kb.md#knowledge-base) |

## Core concepts

### Canonical model
`Task`, `Event`, `Project`, `Person`, `Note` (meeting notes, docs), `Message`
(email, chat), `Suggestion` (an AI-proposed action awaiting confirmation) and
`Link` (one entity's identity across systems, e.g. a Notion meeting page ↔ a
Google Calendar event ↔ an OpenWhispr note).

Every canonical entity keeps its `source` (connector, account, database), the
raw source payload, and `extra` for source-specific fields the canonical model
does not cover. Nothing is lost by normalising.

### Connectors
A connector is a package exporting a manifest:

- `id`, config schema (serde types, checked by `--check-config`), auth method
- capabilities: `tasks.read`, `tasks.write`, `events.read`, `events.write`,
  `messages.read`, `notes.read`, `notes.write`, `notify`, ...
- sync strategy: webhook, poll with cursor, or push from the edge agent

The core never imports a specific connector. Planned first connectors:
`notion` (multi-workspace, multi-database), `google-calendar` (multi-account),
`gmail`, `openwhispr` (on the edge agent), and `toggl` (read-only, for
[time tracking](components/time-tracking.md)). Later: `discord`, `linear`,
`github`, ...

### Property mapping
Each Notion data source gets a declarative mapping file:

```yaml
# config/mappings/work-tasks.yaml
source: notion:work/<data_source_id>
fields:
  title:    { property: "Name" }
  status:   { property: "Stage", values: { "Backlog": todo, "Doing": in_progress, "Done ✅": done } }
  priority: { property: "Prio",  values: { "P0": urgent, "P1": high, "P2": medium, "P3": low } }
  due:      { property: "Deadline" }
  project:  { property: "Project", relation: projects }   # relation → canonical Project
  assignee: { property: "Owner", people: true }
  size:     { property: "Size" }           # optional: quick, session, feature (ADR 0022)
  parent:   { property: "Parent item" }    # optional: the sub-item relation,
  subtasks: { property: "Sub-items" }      #   both sides, in Notion's order
  blocked_by: { property: "Blocked by" }   # optional: the dependency relation,
  blocking:   { property: "Blocking" }     #   both sides (ADR 0028)
  waiting_on: { property: "Waiting On" }   # optional: text it waits for (ADR 0032)
passthrough: ["Sprint", "Estimate"]  # shown in UI, not normalised
pinned: ["Sprint"]                   # optional: shown on every task, even when empty
```

Value maps work in both directions, so creating a task with `priority: high`
writes `P1` into that database. A task also keeps its status option's own
name, every unmapped property (readable and writable by name), and its
page body as Markdown ([ADR 0017](adr/0017-rich-tasks.md)). The app shows
the unmapped properties a task has a value for; `pinned` ones show on every
task, so they are filled in without looking for them. A mapping wizard can introspect a database's
schema and let the AI draft the mapping for you to review.

### Sync engine and store
- SQLite (WAL) on the VPS: a cache of canonical entities, the link table,
  sync cursors, an outbox for writes (retries, idempotency keys) and an audit
  log of everything the hub wrote anywhere.
- Notion: poll each data source by `last_edited_time` every 30–60 s (rate
  limit is about 3 req/s per integration). Webhooks are an optional speed-up
  later, since they need a public HTTPS endpoint.
- Google Calendar: shown calendars are read whole in a window around
  today every 5 minutes; Notion entries are projected one way into an
  Atrium-owned calendar ([calendars](components/calendar.md)).
- Gmail ([email](components/email.md)): `history.list` from a stored
  `historyId`, woken by a Pub/Sub *pull* subscription: near-real-time
  without a public endpoint.
- Calendar connections send Notion entries to other people's Google
  calendars or as subscribe links; a two-way connection takes edits made
  there back to Notion, and recurring series in Notion become occurrence
  pages ([ADR 0039](adr/0039-shared-calendars.md)). The projection
  overwrites edits made to its own calendar (ADR 0016).

### Event bus and rules
Connectors emit domain events (`task.created`, `event.ended`,
`note.captured`, `message.received`). Rules subscribe to them, e.g. "meeting
note captured → build a meeting-review suggestion". Rules are code at first,
with config/UI later.

### AI router
- Providers: Ollama on the Mac over the tailnet (`qwen3.8:27b`, needs
  `OLLAMA_HOST` bound to the tailnet interface, since it is 127.0.0.1-only
  today), the ChatGPT subscription via the Codex CLI as fallback (or the
  OpenAI API with a key), and room for others (ADR 0008).
- Each job declares a **privacy class** (`local-only`, `cloud-ok`) and a
  **difficulty**. The router picks a provider, or queues the job until the
  Mac is reachable.
- Jobs use structured output (JSON schema), prompt templates versioned in
  the repo, and a small eval set (real past examples) to catch regressions
  when prompts or models change.
- Embeddings: Qwen3-Embedding-0.6B, served by a list of endpoints for one
  embedding space (Mac, desktop PC, later VPS CPU or a cloud host; ADR 0008).
  Chunks stay keyword-searchable while no endpoint is reachable and are
  backfilled later.
- Embeddings for the knowledge index should work when the Mac is asleep.
  The VPS has only 2 vCPU and about 3.6 GiB RAM, already shared with Hermes,
  so either use a tiny CPU embedding model there, embed on the Mac and store
  the vectors on the VPS, or upgrade the VPS. The hub itself (Rust + SQLite)
  should stay well under its 256 MB `MemoryMax`.

### Context and knowledge
- **Project registry**: discovered automatically from Notion project pages
  and their child task/calendar databases (ADR 0001). A project is named
  after its page; `project_names` on the Notion account in the hub config
  renames it by page id without changing Notion (its id follows the new
  name). Repositories are set on the hub (`atrium projects repo`); overrides in
  `config/projects.yaml` for aliases, keywords and people are planned. Every project with aliases,
  keywords, people, its Notion task target (database + relation value),
  repos and folders. This matters most for guessing properties well.
- **People directory**: names, aliases, emails, Notion user ids, Discord ids.
  A project's people are who its task databases can take as assignee; the
  capture form and `guess_task_properties` only assign from that list.
  Notion's user list leaves out guests, so the hub also collects the users
  already assigned to tasks in each writable task database, and the
  attendees of each Notion calendar. They are cached in SQLite and
  rescanned incrementally (only pages edited since the last scan). A guest
  is offered only in the projects they were assigned in; one found only
  in meetings just gets a name. `people.list` (`atrium people`) is the
  who's who for agents and the app (ADR 0042).
- **Index**: SQLite FTS5 + `sqlite-vec` over Notion pages, meeting notes,
  email summaries, repo docs and a atrium-owned Markdown notes folder.
  Exposed as a `search_context` tool to the AI router and over MCP.

### Surfaces
Atrium's core is a connection layer: agents and non-agents read and write
what it manages through the same operations, and the policy (scopes, the
outbox, the audit log, read-only accounts) is enforced in the core whatever
the front end. The hub's operation catalog is the contract
([ADR 0012](adr/0012-connection-layer-and-code-mode.md)).

- **REST + SSE API** (all surfaces use it), described by
  `GET /v1/openapi.json`, which is generated from the catalog.
- **`atrium` CLI** for agents with a shell (Claude Code, Codex, T3), scripts
  and people: shortcuts, plus `atrium ops` / `atrium call <id>` for any
  operation. This is Code Mode through the shell: agents write pipelines
  instead of one tool call per step.
- **MCP server** with scoped tokens, for agents without a shell (and quick
  single calls); each tool wraps one catalog operation.
- **Dashboard (the Atrium app)**: Today (a Briefing with the day),
  Tasks, Calendar, Inbox/Triage, Review, project pages, and later Meeting
  review ([ADR 0018](adr/0018-dashboard-redesign.md)), in the same Tauri app as capture: a window on the desktop,
  the whole app on Android ([ADR 0013](adr/0013-dashboard-in-the-app.md)).
  It reads cached views and writes through Rust, never the hub directly.
- **Capture (edge app)**: global hotkey → selected text + surrounding context →
  suggestion form (guessed project/assignee/priority/due as dropdowns) →
  Submit. macOS first, Windows later behind the same `Platform` trait
  (ADR 0009). It talks to the hub's `/v1` API (`atrium_core::api`).
- **Discord bot** in the team's work server: an agent on a Codex
  app-server whose one tool, `atrium`, the bot runs with a work-only token
  ([Discord bot](components/discord.md), [ADR 0040](adr/0040-work-discord-bot.md)).
- Later: widgets, voice (OpenWhispr dictation → command).

### Security model
- The hub's API and MCP are reachable only over Tailscale. The one public
  port is the subscribe-link listener ([ADR 0039](adr/0039-shared-calendars.md)):
  port 443 with TLS, serving nothing but `GET /ics/<token>.ics`, rate
  limited, tokens kept as hashes.
- Secrets are encrypted at rest (sops+age or a systemd credential store),
  never in the repo.
- API/MCP clients get tokens with scopes split by domain and workspace
  (`tasks:read:personal`, `tasks:write:work`, `email:read`, ...). Hermes and
  any Discord surface get the narrowest scope that works.
- Audit log of every external write, with undo where the target supports it.

## Stack
Rust (ADR 0006): tokio, axum, rusqlite (+ FTS5, sqlite-vec), reqwest, serde,
rmcp for MCP, and Tauri 2 for the Atrium app (desktop and Android). The
app's UI is JavaScript checked by TypeScript (`@ts-check`, Preact + htm),
with types generated from the Rust API. The hub is a single
binary under systemd as the `atrium` user. See `AGENTS.md` for the
workspace layout.
