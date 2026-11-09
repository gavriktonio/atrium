# Architecture (draft)

Status: decisions recorded in [adr/](adr/).

## Topology

```
                 ┌──────────────────────── VPS: hermes-live (tailnet) ────────────────────────┐
                 │                                                                              │
 Notion (personal)◄──┐   ┌──────────────────────── lifehub hub ───────────────────────────┐     │
 Notion (work)  ◄────┼──►│ connectors ─► sync engine ─► store (SQLite) ─► event bus/rules  │     │
 Google Calendar◄────┤   │                    │                │                           │     │
 Gmail          ◄────┘   │  AI router ◄───────┴── context / knowledge index (FTS + vectors)│     │
                         │      │                                                           │     │
                         │  REST + SSE API      MCP server       web dashboard (PWA)       │     │
                         └──────┼─────────────────┼──────────────────┼──────────────────────┘     │
                 │              │                 │                  │        Hermes (client) ◄──┤
                 └──────────────┼─────────────────┼──────────────────┼──────────────────────────┘
                                │ tailnet         │                  │
        ┌───────── Mac (antons-macbook-pro) ──────┼───────┐   phone / any browser on tailnet
        │ edge agent:                             │       │
        │  • OpenWhispr watcher (read-only SQLite)│       │
        │  • capture hotkey (selected text + ctx) │       │
        │  • notifications                        │       │
        │ Ollama: qwen3.8:27b  ◄── AI router ─────┘       │
        │ T3 Code agents ──► MCP                          │
        └─────────────────────────────────────────────────┘
```

The hub owns credentials, sync state and the API. The Mac contributes local
compute (Qwen), local data (OpenWhispr) and desktop surfaces. When the Mac is
offline, the hub keeps syncing; AI jobs either fall back to the cloud or wait
in a queue, depending on their privacy class.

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

- `id`, config schema (zod), auth method
- capabilities: `tasks.read`, `tasks.write`, `events.read`, `events.write`,
  `messages.read`, `notes.read`, `notes.write`, `notify`, ...
- sync strategy: webhook, poll with cursor, or push from the edge agent

The core never imports a specific connector. Planned first connectors:
`notion` (multi-workspace, multi-database), `google-calendar` (multi-account),
`gmail`, `openwhispr` (on the edge agent). Later: `discord`, `toggl`,
`linear`, `github`, ...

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
passthrough: ["Sprint", "Estimate"]  # shown in UI, not normalised
```

Value maps work in both directions, so creating a task with `priority: high`
writes `P1` into that database. A mapping wizard can introspect a database's
schema and let the AI draft the mapping for you to review.

### Sync engine and store
- SQLite (WAL) on the VPS: a cache of canonical entities, the link table,
  sync cursors, an outbox for writes (retries, idempotency keys) and an audit
  log of everything the hub wrote anywhere.
- Notion: poll each data source by `last_edited_time` every 30–60 s (rate
  limit is about 3 req/s per integration). Webhooks are an optional speed-up
  later, since they need a public HTTPS endpoint.
- Google Calendar: incremental sync tokens.
- Gmail: `history.list` with a stored `historyId`. A Pub/Sub *pull*
  subscription can add near-real-time without a public endpoint.
- Loop prevention for two-way calendar sync: link table + etags + a
  "last written by lifehub" marker.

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
  the vectors on the VPS, or upgrade the VPS. The hub itself (Node + SQLite)
  should stay under about 200 MB RSS.

### Context and knowledge
- **Project registry**: discovered automatically from Notion project pages
  and their child task/calendar databases (ADR 0001), plus overrides in
  `config/projects.yaml` for aliases, keywords, people, repos. Every project with aliases,
  keywords, people, its Notion task target (database + relation value),
  repos and folders. This matters most for guessing properties well.
- **People directory**: names, aliases, emails, Notion user ids, Discord ids.
  A project's people are who its task databases can take as assignee; the
  capture form and `guess_task_properties` only assign from that list.
  Notion's user list leaves out guests, so the hub also collects the users
  already assigned to tasks in each writable task database. They are cached
  in SQLite and rescanned incrementally (only pages edited since the last
  scan). A guest is offered only in the projects they were assigned in.
- **Index**: SQLite FTS5 + `sqlite-vec` over Notion pages, meeting notes,
  email summaries, repo docs and a lifehub-owned Markdown notes folder.
  Exposed as a `search_context` tool to the AI router and over MCP.

### Surfaces
- **REST + SSE API** (all surfaces use it).
- **MCP server** with scoped tokens, for T3 Code agents, Claude/Codex and
  Hermes.
- **Web dashboard (PWA)**: Today, Inbox/Triage, Meeting review, Projects,
  Settings/Mappings. Reachable on any tailnet device, including the Pixel.
- **Capture (edge app)**: global hotkey → selected text + surrounding context →
  suggestion form (guessed project/assignee/priority/due as dropdowns) →
  Submit. macOS first, Windows later behind the same `Platform` trait
  (ADR 0009). It talks to the hub's `/v1` API (`lifehub_core::api`).
- Later: Discord, widgets, voice (OpenWhispr dictation → command).

### Security model
- The hub is reachable only over Tailscale. No public ports, unless webhooks
  are added later, and then only a narrow ingress path.
- Secrets are encrypted at rest (sops+age or a systemd credential store),
  never in the repo.
- API/MCP clients get tokens with scopes split by domain and workspace
  (`tasks:read:personal`, `tasks:write:work`, `email:read`, ...). Hermes and
  any Discord surface get the narrowest scope that works.
- Audit log of every external write, with undo where the target supports it.

## Stack
Rust (ADR 0006): tokio, axum, rusqlite (+ FTS5, sqlite-vec), reqwest, serde,
rmcp for MCP, and Tauri 2 for the Mac edge app. The web dashboard is
TypeScript, with types generated from the Rust API. The hub is a single
binary under systemd as the `lifehub` user. See `AGENTS.md` for the
workspace layout.
