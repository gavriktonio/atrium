# Prior art and research (2026-11-08)

## Off-the-shelf
| Tool | What it covers | Why it falls short here |
|---|---|---|
| Morgen / Akiflow / Sunsama / Motion | Unified tasks + calendar, some Notion sync | Closed, cloud AI, little control over property mapping. Morgen still targeted the pre-2025-09 Notion API, so no multi-source databases (as of 2026-03). |
| Notion Calendar | Shows Notion date databases next to Google Calendar | A view only. No sync into Google Calendar events, no AI pipeline. |
| CaleNotion | Self-hosted Notion DB → calendar feed | One-way, no AI. Useful reference for date-database mapping. |
| Open Assistant (open-assistant.org) | Self-hosted assistant: calendar, notes, tasks, Ollama | Source-available (BSL 1.1), not extensible in the needed way. Worth a look for ideas. |
| n8n / Activepieces / Windmill | Workflow automation with Notion/Google nodes | Fine for ad-hoc automations, poor as the core domain model and UI. Could still hang off lifehub's webhooks later. |
| Hermes Agent (already on the VPS) | Chat agent with Discord/Telegram gateways, a native MCP client, skills, cron | A strong chat surface. Should be a *client* of lifehub, not the place where its data lives. |

Conclusion: build a thin custom core (domain model, mappings, sync, API/MCP,
UI) and reuse existing pieces at the edges: official SDKs, OpenWhispr, Ollama,
Hermes, sqlite-vec.

## Integration facts
- **Notion API 2025-09-03**: a database is a container of *data sources*, and
  queries go to `/v1/data_sources/{id}/query`. Each workspace needs its own
  integration token, about 3 req/s per integration, and webhooks need a
  public HTTPS endpoint.
- **Google Calendar**: incremental sync tokens; push channels also need a
  public HTTPS endpoint, so poll first.
- **Gmail**: `users.watch` → Pub/Sub (renew at least daily, otherwise it
  expires silently after 7 days) plus `history.list`. A Pub/Sub *pull*
  subscription avoids exposing an endpoint.
- **OpenWhispr 1.11 (local)**: data in
  `~/Library/Application Support/open-whispr/transcriptions.db` (SQLite).
  The `notes` table has `transcript`, `content`, `enhanced_content`,
  `calendar_event_id`, `participants` and `folder_id`, and OpenWhispr syncs
  Google calendars itself (`calendar_events`). The cloud REST API/MCP
  (mcp.openwhispr.com) needs cloud sync, so read the local DB read-only.
  Its schema is unversioned and may change between app updates.
- **Selected text on macOS**: the Accessibility API (`AXSelectedText`, plus
  `AXValue` of the focused element for surrounding context) works in most
  native apps. Use simulated ⌘C with clipboard restore as a fallback.
  Browsers need an extension for good context. Options: Raycast extension
  (`getSelectedText`, built-in forms), Hammerspoon, a small Swift menubar
  app, or a macOS Service/Shortcut.
- **Local model**: `qwen3.8:27b-dflash2-nvfp4` on Ollama (MLX runner,
  tools/vision/thinking) on an M4 Max with 64 GB. Ollama listens only on
  127.0.0.1 today.
- **Knowledge bases**: Basic Memory (Markdown + MCP), Graphiti (temporal
  graph), Khoj. Start with FTS5 + sqlite-vec inside the hub, and revisit if
  graph-style queries prove necessary.

## Existing Hermes deployment (from the Hermes Setup repo + live VPS, 2026-11-08)
- `second-brain` is a private distribution of Nous `hermes-agent`. Gateways
  run under systemd and tools in Docker sandboxes. A second instance,
  `Izabella`, runs alongside it with separate homes. Caddy serves dashboards
  restricted to the tailnet.
- **VPS resources are tight**: Ubuntu 24.04, 2 vCPU, about 3.6 GiB RAM,
  28 GB disk free, with two gateways and three dashboards already running.
- Model: `openai-codex` / `gpt-6-sol` via ChatGPT OAuth, with no fallback
  configured and `privacy.redact_pii: false`. Anything Hermes reads goes to
  the cloud.
- Already running: a Notion Tasks v2 → Hermes webhook relay (verifies Notion
  signatures), Google Workspace tooling (Gmail/Calendar/Drive/Tasks), and a
  half-hourly Toggl → Notion sync cron.
- Discord: a single-user `DISCORD_ALLOWED_USERS` allowlist, but
  `require_mention: false`, no channel restriction and not DM-only. Replies
  in a shared channel are visible to everyone there.
- Interfaces: a bearer-token self-invoke API (`POST /v1/runs`, loopback
  :8765) whose token grants broad agent power. Hermes can consume MCP
  servers (none configured yet).

## Sources
- https://developers.notion.com/docs/upgrade-guide-2025-09-03
- https://www.morgen.so/guides/using-morgen-with-notion-after-database-changes
- https://github.com/AdventureX-RGE/CaleNotion
- https://open-assistant.org/
- https://docs.openwhispr.com/integrations/mcp
- https://developers.google.com/gmail/api/guides/push
- https://hermes-agent.nousresearch.com/docs/ko/user-guide/features/mcp
- https://jacar.es/en/activepieces-windmill-vs-n8n-comparison/
- https://gityeop.github.io/OnText/blog/selected-text-actions-mac
- https://hjarni.com/blog/best-mcp-memory-server.md
