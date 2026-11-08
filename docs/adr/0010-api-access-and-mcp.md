# 0010: API access, agent writes and MCP

Status: Accepted (2026-11-08). Builds on [0004](0004-hermes-and-external-surfaces.md)
and [0009](0009-cross-platform-edge-app.md).

## Context
ADR 0009 gave the hub an HTTP API (`/v1`) for the capture flow, behind one
bearer token. M4 opens the hub to more clients: Claude Code, Codex and T3
agents on the Mac and the PC, and Hermes on the VPS. They need to read
tasks, write tasks, propose suggestions and search the knowledge base. One
shared token cannot be narrowed, revoked or audited per client, and reading
tasks live from Notion is too slow for an agent's `today` call.

## Decision

### One service layer, two front ends
REST (`/v1/...`) and MCP (`/mcp`) are thin wrappers over the same hub
functions, so they cannot drift apart. Both run in the one hub process,
on the same tailnet-only port.

### MCP over Streamable HTTP
The MCP server uses the official Rust SDK (`rmcp`) at `/mcp`, with the
same bearer tokens as REST. Claude Code, Codex and Hermes all speak HTTP
MCP with a token header, so there is no stdio shim to install on clients.
Browsers are kept out: a request carrying an `Origin` header is refused
unless it is listed in `hub.mcp_allowed_origins` (empty by default). The
Host check is off, because clients reach the hub as `hermes-live:7410`;
the bearer token is what stops DNS rebinding.

### Per-client tokens with scopes
- Tokens are created and revoked with `lifehub-hub token ...` on the VPS.
  The hub stores only a SHA-256 hash (tokens are 256-bit random, so no KDF)
  and a short prefix for display. Revocation takes effect on the next
  request.
- Scopes: `tasks:read[:<account>]`, `tasks:write[:<account>]`,
  `suggestions:write`, `suggestions:review`, `capture`, `search`, `events`
  and `*`. Write does not imply read.
- The old `hub.api_token_env` token keeps working as principal
  `api_token_env` with `*`, so the edge app needs no change.
- Every external write records the principal's name in the audit log.
- Tailscale stays the outer wall: the hub still binds only to the tailnet.

### Agents may write directly; background jobs only suggest
"AI suggests, you confirm" is about work nobody asked for. When you ask an
agent in a conversation to add a task, that request is the confirmation.
So:
- Interactive agents (Claude Code, Codex, T3, Hermes) get `tasks:write`
  for the accounts they should write to (e.g. `tasks:write:personal`) and
  write straight through the outbox.
- Background flows (rules, and email later) get only `suggestions:write`.
  Their output waits as a suggestion until you accept it.
- Reviewing suggestions (`suggestions:review`) is for surfaces where you
  are the one clicking: the edge app now, the dashboard later. Agents do not
  get it.
- Accounts with `writable: false` in the hub config stay read-only
  whatever a token says.
- A suggestion belongs to its draft's account (the target database's, or
  its project's). Only tokens that may read that account see it, in lists,
  reads and events; one with no resolvable account is visible only to tokens
  that can read every account.

### Reads come from a local cache
A background sync copies tasks from every mapped Notion data source into
SQLite every 60 s (incremental by cursor, with a periodic full pass to
catch removals). `today`, `list_tasks` and the dashboard read the cache.
The hub's own writes update it straight away.

`today` means open tasks due today or overdue that are yours: assigned to
`hub.me`, or unassigned in a database that has no assignee field at all.

### Live events
`GET /v1/events` is a Server-Sent Events stream (`events` scope) for the
edge app's notifications and the dashboard: suggestion created or changed,
task changed, write finished.

### Knowledge search
`search_context` searches the knowledge base (FTS5, plus vectors when an
embedder is reachable). Its first source is the Notion project pages, of
all accounts, re-read when they change. Results are filtered by the
accounts a token may read.

## Consequences
- Hermes is registered through its own config, which lifehub never edits
  (see AGENTS.md). [clients.md](../clients.md) has the entry to add.
- Port 7410 has to be allowed in the Tailscale access policy before the Mac
  and PC can connect ([deploy.md](../deploy.md#tailnet-access)).
- Token scopes are coarse on purpose. Anything outside-facing (the work
  Discord) still needs its own ADR (0004).
- Not in M4: `upcoming_events`. There is no calendar source until M5.
