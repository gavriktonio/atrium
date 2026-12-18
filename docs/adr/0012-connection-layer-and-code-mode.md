# 0012: A connection layer, with the API as the contract

Status: Accepted (2026-11-09). Builds on [0010](0010-api-access-and-mcp.md).
Reaffirmed at the [MCP discovery review](#mcp-discovery-review) (2026-12-18).

## Context
Atrium should be a connection layer: one place where agents and
non-agents (the edge app, the dashboard, scripts, Shortcuts) read and write
what it manages: tasks now, and later meetings, time tracking, email and
notes. The systems of record stay where they are ([0001](0001-systems-of-record.md)).

ADR 0010 gave the hub one service layer behind REST and MCP. But the REST
routes, the route table in `crates/core/src/api.rs`, the MCP tools and the
docs were all written by hand, so each new domain would need changes in four
places that could drift apart.

Cloudflare's [Code Mode](https://blog.cloudflare.com/code-mode/) found that
agents do better writing code against a typed API than calling many MCP
tools one by one. Code also chains calls without sending every intermediate
result through the model's context. Cloudflare's own MCP server
([2026](https://cfl.re/4rZwWJp)) cut its whole API down
to two tools, `search` and `execute`: the agent searches the OpenAPI
document and sends code that runs in a sandbox on the server.

Atrium's main agents (Claude Code, Codex, T3) already have a sandbox: their
shell. Its API is small (18 operations), so the token saving Cloudflare
gets from its thousands of endpoints does not apply yet.

## Decision

### The core connects; policy stays in the core
The hub is a connection layer. Every client, agent or not, goes through
the same operations, and the policy lives in the service layer whatever the
front end: scopes, account allow-lists, `writable: false`, the outbox and
audit log, and "background jobs only suggest".

### The operation catalog is the contract
`apps/hub/src/ops.rs` lists every `/v1` operation with its id, method,
path, scope, effect (read, local or external) and request and response
types. Everything else is derived from it:

- The router mounts exactly the catalog's operations. An operation without
  a handler fails every test, and a route outside the catalog cannot exist.
- `GET /v1/openapi.json` (any valid token) and `atrium-hub openapi` serve
  it as OpenAPI 3.1. The JSON Schemas come from the `crates/core` types
  through `schemars`, behind the core's optional `schema` feature.
- A copy lives at [`docs/api/openapi.json`](../api/openapi.json). A test
  fails when it is out of date, so a change to the API shows up in review
  as a diff of the contract.
- Each MCP tool names its operation in `_meta` (`atrium/operation`), and a
  test checks that it exists and agrees on read-only.

### One resource model
- Operation ids are `<resource>.<verb>`. The verbs are `list`, `get`,
  `create` and `update`, plus named actions (`suggestions.accept`) and
  views (`tasks.today`). Routes are `/v1/<resource>[/{id}[/<action>]]`.
- Things are named by opaque ref strings, which clients pass back
  unchanged.
- Writes to external systems take an `idempotency_key` and answer
  `sent`, `queued` or `failed` (`WriteResult`).
- New list operations answer `{ "<resource>": [...], "truncated": bool }`.
  `suggestions.list` keeps its bare array for the edge app.
- Names reserved for the next domains: `meetings` (M5), `time_entries`
  (M7), `messages` (M8) and `notes`. `/v1/events` stays the live change
  stream (`events.stream`), so calendar items are `meetings`, not `events`.

### Code mode through the shell first
- `crates/client` (`atrium-client`) is the typed Rust client. The edge app
  uses it, and so does the CLI.
- `apps/cli` is the `atrium` command, for agents with a shell, scripts and
  people. It has shortcuts for the common operations and prints the hub's
  JSON, so it pipes into `jq`. `atrium ops` and `atrium ops <id>` read the
  live OpenAPI document to discover operations and their types, which is
  Code Mode's `search`. `atrium call <id> key=value ...` calls any
  operation, which is its `execute` for a shell, so a new hub operation
  needs no CLI release.
- The agent skill tells agents with a shell to use the CLI for anything
  that chains or loops over results. MCP stays for agents without a shell
  (Hermes, unless it has a terminal tool, and phone clients) and for single
  quick calls.

### Not now
- An MCP server cut down to `search` and `call`. Revisit when the catalog
  reaches about 30 operations or the tool list starts crowding agents'
  context.
- Running agent-written code on the hub (an embedded JS sandbox such as
  `rquickjs`). Revisit only if an agent without a shell needs to chain
  calls. If it is built, its bindings call the service layer with the
  caller's principal, so scopes, the outbox and the audit log apply as for
  any other front end.

## Consequences
- Adding an operation means a service function, a handler, a catalog entry
  and a regenerated `docs/api/openapi.json`. The CLI and `atrium call` pick
  it up without changes.
- `crates/core` gains an optional `schema` feature (`JsonSchema` derives on
  the API types). Clients leave it off.
- The MCP tool inputs use the core enums directly (no copies only for the
  schema).
- Releases ship the `atrium` CLI for Linux next to the hub. On the Mac and
  the PC it is installed with `cargo install --path apps/cli`.
- The dashboard (M6) can generate its TypeScript types from
  `docs/api/openapi.json`.

## MCP discovery review

**Keep the named MCP tools** (TAS-233, 2026-12-18). We passed the
30-operation checkpoint, but adding a REST route leaves `tools/list`
unchanged. Add a tool when a client needs that operation directly.

At `c68b21b`, the [OpenAPI document](../api/openapi.json) has 59 distinct
`operationId` values. [`TOOL_OPS`](../../apps/hub/src/mcp.rs) maps 25 tools
to 25 of those operations (14 reads, 4 local changes, 7 external writes).
The other 34 include the event stream, machine reports and Inbox review.

### Discovery cost

We measured the text offline at that revision in UTF-8 bytes and
`o200k_base` tokens.

| What the client could show the model | Bytes | Tokens |
|---|---:|---:|
| All 25 MCP names and descriptions | 10,907 | 2,533 |
| `today` name and description alone | 335 | 73 |
| All 59 summaries in `atrium --compact ops` | 13,486 | 3,490 |
| Six summaries in `atrium --compact ops meetings.` | 1,315 | 352 |

For MCP, take the string values from `tools()` in order, as a compact
JSON array of `{name, description}` objects without a trailing newline.
This excludes annotations, metadata and the input schemas (137 top-level
fields across the tools). For the CLI, render the checked-in spec as
[one JSON line per operation](../../apps/cli/src/main.rs), keys sorted.
These are context estimates. A client can defer tools, and the CLI
fetches the full spec even when it prints only six rows.

### Who needs discovery

- Claude Code, Codex and T3 can use CLI shortcuts or `atrium ops <id>`
  and `atrium call <id>`. Pipelines can filter intermediate results before
  the model sees them. [Hermes](../clients.md#hermes-cli-and-skill) also
  has the CLI in its terminal.
- A client with only MCP can call `today` directly. A generic `search`
  could defer most schemas, but an unfamiliar operation would take a
  lookup and a `call`. A single `call` tool would lose per-operation
  input schemas at discovery and prevent clients from approving `today`
  separately from `delete_task` by tool name. Existing callers would
  need to migrate.
- [Discord](0040-work-discord-bot.md) gives its agent no shell. The bot
  runs an allow-listed CLI and holds deletes for confirmation. It has no
  dependency on MCP discovery.

### Permissions and when to revisit

Every authenticated token sees the same list. Read-only and destructive
hints help clients decide what to prompt for. The service checks the
caller's scopes, account access and writability. Agents can propose via
`inbox_add`, while `inbox.accept` requires `inbox:review` and the target's
write scope ([0030](0030-inbox-items.md)). Any future `search` and `call`
must share an explicit list of allowed operations. Validate each call
against its operation and use the same service path with the caller's
identity, including the outbox and audit log for external writes.

The [clients we support](../clients.md) have no documented problem with
the current tool list. Revisit if a client hits a tool limit, loses useful
context to schemas or regularly needs operations outside the set. Compare
deferred discovery with named tools on the same tasks, counting prompt
tokens, round trips and wrong calls. A generic `call` still returns each
intermediate result to the model. Keep code execution off the hub unless
a client without a shell demonstrates a need to chain calls there.
