# Roadmap and work breakdown

The first vertical slice is **"add as task" from anywhere on the Mac**
(ADR 0005). Each milestone ends in something usable.

## Parallel tracks

With the core contracts in `crates/core` fixed, M0–M3 run as four parallel
tracks, each in its own worktree and PR:

| Track | Owns | Depends on | Needs from the user |
|---|---|---|---|
| A: M0 hub + deploy | `apps/hub`, `crates/store`, `deploy/` | none | sudo on the VPS for the `lifehub` user |
| B: M1 Notion | `connectors/notion` | none (core only) | Notion integration tokens (personal, work) |
| C: M2 AI + KB | `crates/ai`, `crates/kb` | none (core only) | OpenAI API key; Ollama reachable on the tailnet |
| D: M3 capture | `apps/edge` (+ the `/v1` capture API in `apps/hub`) | none (core only) | Accessibility permission for the app |

Integration afterwards: `guess_task_properties` (B + C) and the form's Submit
(B + D) flow through the hub API (A).

## M0: Foundations
- [x] Confirm the stack (ADR 0006): Rust
- [x] Workspace skeleton: lint/format/test, CI on GitHub, `AGENTS.md`, core contracts
- [x] Config (YAML + schema validation, `--check-config`) and secrets (EnvironmentFile from sops/age on the Mac), with no secrets in the repo
- [x] Hub service: health endpoint, SQLite + migrations, structured logs, graceful shutdown, outbox + audit log
- [x] VPS: `lifehub` Unix user, systemd unit, tailnet-only bind, nightly SQLite backup, deploy script ([deploy.md](deploy.md); provisioning not yet run)
- [x] Release builds: static musl binary from CI on tags

## M1: Notion connectivity
- [x] Thin Notion client for API 2025-09-03 (data sources), with multiple workspaces/tokens and rate limiting
- [x] Project discovery: crawl project pages → child task/calendar databases → project registry
- [x] Schema introspection + mapping engine (two-way value maps, Notion users, passthrough)
- [ ] Mapping wizard (CLI): AI drafts the mapping YAML, the human reviews it (heuristic draft done: `notion-dev draft-mapping`)
- [x] Incremental sync into the canonical store (local task cache, every 60 s, hourly full pass for removals); outbox + audit log for writes
- [x] CLI: `lifehub-hub tasks today|list|sync`, `lifehub-hub notion create-task`

## M2: AI layer + knowledge base foundation
- [x] AI router: Qwen over tailnet → cloud fallback (ChatGPT subscription via Codex, or OpenAI API); structured output; prompt templates in the repo (ADR 0008)
- [x] Knowledge base core: document model, ingestion interface (any source can push docs), chunking, FTS5 + `sqlite-vec`, embeddings provider (Qwen3-Embedding-0.6B on the Mac/PC, ADR 0008)
- [x] First ingestion source: the Notion project pages, every account (`lifehub-hub kb ingest|search|stats`)
- [x] Jobs: `guess_task_properties(selection, context, source_app)` → project, database, assignee, priority, due, title
- [ ] Eval set built from real captures (harness + 14 invented cases done; add real, anonymised captures)

## M3: Capture anywhere (first user-facing slice)
Split so a Windows backend can follow (ADR 0009).
- [ ] Spike: AX selection + surrounding text in OpenWhispr, Notion, Chrome/Safari, Mail, a native editor (`probe` done; results to fill in [capture-probe.md](capture-probe.md))
- [x] Edge app (menubar): global hotkey, AX capture, clipboard fallback, app/window/URL metadata
- [x] Suggestion form: guessed fields as editable dropdowns (project, database, assignee, priority, due) → Submit → Notion
- [x] Hub side: `/v1` capture API (form options, captures → suggestions, accept/dismiss), registry + people from Notion, background outbox flush
- [x] `lifehub://capture` URL scheme (Services menu item deferred, ADR 0009)
- [x] Offline behaviour: queue captures when the hub is unreachable
- [ ] Windows capture backend (UI Automation) and its probe run

## M4: API, MCP, T3 and Hermes
Decisions in [ADR 0010](adr/0010-api-access-and-mcp.md); setup in [clients.md](clients.md).
- [x] Per-client tokens with scopes (`lifehub-hub token create|list|revoke`); the M3 token keeps working
- [x] REST task routes + SSE `/v1/events`, one service layer shared with MCP
- [x] MCP server at `/mcp` (Streamable HTTP): `today`, `list_tasks`, `get_task`, `list_projects`, `create_task`, `update_task`, `create_suggestion`, `search_context`
- [x] T3 skill (`integrations/skills/lifehub`)
- [ ] Register it in Claude Code / Codex on the Mac and PC (needs port 7410 in the tailnet policy, and a token per client)
- [ ] Hermes `mcp_servers` entry pointing at lifehub (the user adds it; lifehub never edits Hermes's config)
- [ ] `upcoming_events`: waits for a calendar source (M5)

## M5: Meetings
- [ ] Edge app: OpenWhispr watcher (read-only DB)
- [ ] Note → calendar event → Notion meeting page (create it if missing; Notion is the source of truth)
- [ ] Review screen: one click to push notes; action items → the same suggestion form as M3
- [ ] Google Calendar connector: project Notion meetings into the personal Google calendar as time blocks (one-way)

## M6: Dashboard v1 (PWA)
- [ ] Today (tasks by deadline across databases, meetings, pending suggestions), Inbox/Triage, Projects
- [ ] Usable on the phone over Tailscale

## M7: Migrate from Hermes
- [ ] Notion Tasks webhook relay → lifehub (adds a narrow public ingress)
- [ ] Toggl → Notion time-tracking sync → lifehub job
- [ ] Turn off the Hermes versions once lifehub's are verified

## M8: Email
- [ ] Personal Gmail connector (history polling; Pub/Sub pull later)
- [ ] Importance scoring + task suggestions → notifications + triage

## M9: More knowledge sources
- [ ] Meeting notes, email summaries, repo docs, PDFs, a Markdown notes folder

## Later
Raycast extension, widgets, work Discord (own ADR), more capture paths
(share sheet, screenshot OCR, voice), more connectors, a rules UI, weekly
review.
