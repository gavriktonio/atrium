# Roadmap and work breakdown

Each milestone ends in something usable. Milestones 0–2 are the foundation.
After those, the order of 3–9 should follow whichever pain point matters
most (see open questions).

## M0: Foundations
- [ ] Monorepo skeleton (pnpm, TS, lint/format, vitest), `AGENTS.md`
- [ ] Config loading (YAML + zod) and secrets handling (sops/age)
- [ ] Hub "hello" service: health endpoint, SQLite + migrations, structured logs
- [ ] Deploy pipeline to `hermes-live`: Docker Compose, tailnet-only bind, backups of the SQLite file
- [ ] ADRs: stack, store, security model, AI privacy policy

## M1: Connectivity layer (tasks + calendar)
- [ ] Connector SDK: manifest, capabilities, sync strategies, outbox
- [ ] Notion connector: multiple workspaces/tokens, discover data sources, introspect schemas, read and write pages
- [ ] Mapping engine: two-way value maps, relation/people resolution, passthrough fields
- [ ] Mapping wizard (CLI first): introspect a database, AI drafts the YAML, human reviews
- [ ] Google Calendar connector: multiple accounts, incremental sync, create/update events
- [ ] Canonical store + link table; CLI: `lifehub tasks today`, `lifehub events upcoming`

## M2: API, MCP and T3 integration
- [ ] REST + SSE API with scoped tokens
- [ ] MCP server: `list_tasks`, `create_task`, `update_task`, `today`, `upcoming_events`, `search_context`, `create_suggestion`
- [ ] Register the MCP server in Claude Code and Codex on the Mac and PC; add a T3 skill ("add a task for this project")

## M3: AI layer
- [ ] Router: Ollama over tailnet + OpenAI fallback, privacy classes, a queue for local-only jobs
- [ ] Project registry + people directory
- [ ] Jobs: extract action items, guess task properties, classify email
- [ ] Eval harness with real examples

## M4: Dashboard v1
- [ ] Today: tasks due/scheduled across all databases, meetings, pending suggestions
- [ ] Inbox/Triage: confirm, edit or dismiss suggestions
- [ ] Quick add with AI-guessed properties
- [ ] PWA install on phone

## M5: Meetings (OpenWhispr → Notion)
- [ ] Edge agent: watch the OpenWhispr DB read-only for new or updated notes
- [ ] Match note → calendar event (`calendar_event_id`) → Notion meeting page (link table, or a title/time match)
- [ ] Meeting review screen: one click "append notes to Notion page"; action items as checkboxes with guessed project/assignee/due/priority dropdowns; Submit creates tasks and links them to the meeting page
- [ ] Notification on the Mac when a review is ready

## M6: Calendar sync
- [ ] Work Notion meetings DB ↔ Google Calendar (direction per source, loop prevention)
- [ ] Create meetings from lifehub into either system
- [ ] Optional: time-block tasks into Google Calendar

## M7: Capture anywhere (Mac)
- [ ] Global hotkey: selected text + surrounding context (Accessibility API, clipboard fallback, browser extension for web pages)
- [ ] Native suggestion form with dropdowns → Submit

## M8: Email
- [ ] Gmail connector (history polling, Pub/Sub pull later)
- [ ] Importance scoring + "suggest task" → notifications + triage inbox
- [ ] Daily digest

## M9: Knowledge base
- [ ] Indexer: Notion pages, meeting notes, email summaries, repo docs, a Markdown notes folder
- [ ] FTS5 + sqlite-vec hybrid search; `search_context` tool used by AI jobs

## M10: Hermes and Discord
- [ ] Hermes as an MCP client with a narrow token
- [ ] Discord surface: owner-only, DM-only, read-mostly; write actions need confirmation

## Later
Widgets, Toggl time tracking, more connectors, a rules UI, voice commands,
and a weekly review.
