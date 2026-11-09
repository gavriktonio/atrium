# Hub

The hub is the always-on service on the VPS: one Rust binary, `atrium-hub`,
under systemd as the `atrium` user. It owns the credentials, the SQLite
store, sync, the write path, the REST + SSE API and the MCP server. Every
other surface is a client of it.

## At a glance

| | |
|---|---|
| Code | [`apps/hub`](../../apps/hub/), [`crates/store`](../../crates/store/) |
| Track | A (M0 foundations, M4 API and MCP) |
| Decisions | [0002](../adr/0002-hosting-and-isolation.md) hosting, [0007](../adr/0007-build-and-deploy.md) build, deploy and write path, [0009](../adr/0009-cross-platform-edge-app.md) capture API, [0010](../adr/0010-api-access-and-mcp.md) tokens and MCP |
| Runs at | `http://hermes-live:7410` (tailnet only); `/health`, `/v1`, `/mcp` |
| Operate it | [Deploy runbook](../deploy.md) |
| Status | Running: sync, task cache, capture API, REST, SSE, MCP, knowledge ingest |

## Inside the process

```mermaid
flowchart TB
  subgraph front["Front ends"]
    rest["REST /v1<br/>api.rs"]
    sse["SSE /v1/events<br/>events.rs"]
    mcp["MCP /mcp<br/>mcp.rs"]
  end
  auth["Bearer token → Principal<br/>tokens.rs"]
  svc["Service layer<br/>service.rs<br/>scopes, account allow-lists"]
  subgraph state["SQLite (WAL), one file"]
    cache[("task cache<br/>tasks.rs")]
    reg[("registry + people<br/>registry.rs")]
    sug[("suggestions<br/>suggestions.rs")]
    kb[("knowledge base<br/>knowledge.rs → atrium-kb")]
    outbox[("outbox + audit log<br/>atrium-store")]
  end
  subgraph bg["Background loops (serve)"]
    sync["task sync, 60 s<br/>sync.rs"]
    rr["registry refresh, 30 min"]
    flush["outbox flush, 1 min"]
    ingest["knowledge ingest, 6 h"]
  end
  rest & mcp & sse --> auth --> svc
  svc --> cache & reg & sug & kb & outbox
  sync --> cache
  rr --> reg
  flush --> outbox
  ingest --> kb
  outbox -- "notion.rs" --> notion["Notion"]
  sync -- "read-only" --> notion
```

REST and MCP are thin wrappers over the same `service` functions, so they
cannot drift apart ([ADR 0010](../adr/0010-api-access-and-mcp.md)). SQLite
runs off the async runtime (`db.rs`), because a long knowledge-base
transaction would otherwise stall every task on that worker.

## Read path

Reads never wait for Notion. `sync.rs` copies every task of every mapped
data source into the local cache every 60 s, incrementally by cursor, with
an hourly full pass that catches deleted and trashed pages. `today`,
`list_tasks` and the dashboard read the cache. Sync is read-only, so
read-only accounts are synced too.

## Write path

Every write to an external system goes through the outbox, whoever asked
for it ([AGENTS.md](../../AGENTS.md) rule, [ADR 0007](../adr/0007-build-and-deploy.md)).

```mermaid
sequenceDiagram
  participant C as Client (agent, edge app)
  participant S as Service layer
  participant O as Outbox
  participant N as Notion
  participant A as Audit log
  C->>S: create_task / update_task / accept suggestion
  S->>S: check scope and writable account
  S->>O: enqueue(idempotency key)
  O->>N: send (worker holds a lease)
  alt sent
    O->>A: audit row, same transaction
    O-->>S: sent → cache updated, write.finished event
  else Notion slow or failing
    O-->>S: queued, retried every minute
  end
  S-->>C: sent / queued / failed
```

Enqueueing the same key twice is a no-op, and the Notion connector makes the
create itself idempotent ([Notion connector](notion.md#idempotent-creates)).
Writes wait up to 20 s for Notion before answering `queued`.

## Access

- **Tokens**: one per client, created with `atrium-hub token create`,
  stored as a SHA-256 hash. Scopes are listed in the [glossary](../glossary.md#scope);
  setup per client is in [Connecting clients](../clients.md).
- **Accounts**: `writable: false` in the hub config keeps an account
  read-only whatever a token says.
- **Network**: the hub refuses to bind anything other than loopback or
  Tailscale addresses. Tailscale is the outer wall.

## Data it owns

Each module registers its own migrations in `atrium-store`, named
`<module>/NNNN_name` and applied once, in order. They are append-only.

| Migrations | Module |
|---|---|
| `hub/0001_audit_log`, `hub/0002_outbox` | `atrium-store` (outbox, audit) |
| `tasks/0001_cache`, `tasks/0002_local_seq` | task cache |
| `registry/0001_snapshot`, `registry/0002_assignees` | registry and people |
| `suggestions/0001_init`, `suggestions/0002_decided_by` | suggestions |
| `tokens/0001_init` | tokens |
| `knowledge/0001_pages`, `kb/0001_init` | knowledge base |
| `notion/0001_idempotency` | Notion idempotency store |

## CLI

`atrium-hub` with no subcommand serves. Other subcommands, run on the VPS as
`atrium` ([how](../deploy.md#running-hub-commands-on-the-vps)):

| Command | What |
|---|---|
| `--check-config` | validate config and secrets (the deploy gate) |
| `backup`, `verify <file>` | online backup; integrity check of a copy |
| `token create\|list\|revoke` | client tokens |
| `tasks today\|list\|sync` | the task cache |
| `notion discover\|draft-mapping\|tasks\|create-task` | Notion: discovery, mapping drafts, tasks; writes go through the outbox |
| `registry` | what the capture form will offer |
| `kb ingest\|search\|stats` | the knowledge base |

## Related

- [Connecting clients](../clients.md): every REST route, MCP tool and event
- [Deploy runbook](../deploy.md): build, provision, deploy, back up
- [Notion connector](notion.md), [AI and knowledge base](ai-kb.md)
- API types: [`crates/core/src/api.rs`](../../crates/core/src/api.rs)
