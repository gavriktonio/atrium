# Hub

The hub is the always-on service on the VPS: one Rust binary, `atrium-hub`,
under systemd as the `atrium` user. It owns the credentials, the SQLite
store, sync, the write path, the REST + SSE API and the MCP server. Every
other surface is a client of it: Atrium's core is a connection layer, and
its operation catalog is the contract ([ADR 0012](../adr/0012-connection-layer-and-code-mode.md)).

## At a glance

| | |
|---|---|
| Code | [`apps/hub`](../../apps/hub/), [`crates/store`](../../crates/store/) |
| Track | A (M0 foundations, M4 API and MCP) |
| Decisions | [0002](../adr/0002-hosting-and-isolation.md) hosting, [0007](../adr/0007-build-and-deploy.md) build, deploy and write path, [0009](../adr/0009-cross-platform-edge-app.md) capture API, [0010](../adr/0010-api-access-and-mcp.md) tokens and MCP, [0012](../adr/0012-connection-layer-and-code-mode.md) operation catalog, [0037](../adr/0037-every-task-has-a-status.md) every task has a status |
| Runs at | `http://hermes-live:7410` (tailnet only); `/health`, `/v1`, `/v1/openapi.json`, `/mcp` |
| Operate it | [Deploy runbook](../deploy.md) |
| Status | Running: sync, task cache, capture API, REST, SSE, MCP, knowledge ingest; calendars built, to be set up ([calendars](calendar.md)) |

## Inside the process

```mermaid
flowchart TB
  ops["Operation catalog<br/>ops.rs → /v1/openapi.json"]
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
    sug[("inbox items, Skipped log<br/>inbox.rs")]
    meet[("meeting cache<br/>meetings.rs")]
    kb[("knowledge base<br/>knowledge/ → atrium-kb")]
    outbox[("outbox + audit log<br/>atrium-store")]
    tt[("time entries mirror<br/>time_tracking.rs")]
    msgs[("messages<br/>messages.rs")]
    lj[("local-only jobs<br/>local_jobs.rs")]
  end
  subgraph bg["Background loops (serve)"]
    sync["task sync, 60 s<br/>sync.rs"]
    rr["registry refresh, 30 min"]
    flush["outbox flush, 1 min"]
    ingest["knowledge crawl, 6 h;<br/>edits every 5 min"]
    cal["calendars, 60 s<br/>calendar.rs"]
    time["time tracking, 30 min<br/>time_tracking.rs"]
    wake["snoozed items waking, 1 min<br/>service/inbox.rs"]
    mail["Gmail, Pub/Sub pull<br/>gmail.rs"]
    jobs["local-only jobs, when the Mac answers<br/>local_jobs.rs → classify.rs"]
  end
  ops -. "mounts" .-> rest & sse
  ops -. "names" .-> mcp
  rest & mcp & sse --> auth --> svc
  svc --> cache & reg & sug & kb & outbox & meet
  sync --> cache
  rr --> reg
  flush --> outbox
  ingest --> kb
  cal --> meet & outbox
  time --> tt & outbox
  wake --> sug
  mail --> msgs & lj
  jobs --> lj & sug
  jobs -- "local only" --> ollama["the Mac's Ollama"]
  mail -- "read-only" --> gmail["Gmail"]
  time -- "read" --> toggl["Toggl Track"]
  outbox -- "notion.rs, calendar.rs" --> notion["Notion"]
  outbox -- "calendar.rs" --> google["Google Calendar"]
  sync -- "read-only" --> notion
  cal -- "read" --> notion & google
```

REST and MCP are thin wrappers over the same `service` functions, so they
cannot drift apart ([ADR 0010](../adr/0010-api-access-and-mcp.md)).
Which operations exist is decided in one place, the operation catalog
(below). SQLite
runs off the async runtime (`db.rs`), because a long knowledge-base
transaction would otherwise stall every task on that worker.

## Operation catalog

[`ops.rs`](../../apps/hub/src/ops.rs) lists every `/v1` operation: its id
(`<resource>.<verb>`, e.g. `tasks.list`), method and path, scope, effect
(`read`, `local` or `external`, the last going through the outbox) and its
query, body and answer types ([ADR 0012](../adr/0012-connection-layer-and-code-mode.md)).

- `api::routes` mounts exactly these operations. Each id maps to one
  handler in `api::handler`, and a test calls every operation to check it
  is routed.
- `GET /v1/openapi.json` (any valid token) and `atrium-hub openapi` give
  the catalog as OpenAPI 3.1, with JSON Schemas generated from the
  `crates/core` types (`schemars`, the core's `schema` feature).
- [`docs/api/openapi.json`](../api/openapi.json) is the checked-in copy. A
  test fails when it is stale. Regenerate it with
  `ATRIUM_UPDATE_OPENAPI=1 cargo test -p atrium-hub openapi`.
- Each MCP tool names its operation in `_meta` (`atrium/operation`). The
  [`atrium` CLI](cli.md) reads the document to list (`atrium ops`) and call
  (`atrium call <id>`) any operation.

To add an operation: write the service function and handler, add the
entry to `OPS` and an arm to `api::handler`, then regenerate the copy.
Pick a resource name and verbs that match the existing ones. The names
reserved for the next domains are listed in the ADR.

## Read path

Reads never wait for Notion. `sync.rs` copies every task of every mapped
data source into the local cache every 60 s, incrementally by cursor, with
an hourly full pass that catches deleted and trashed pages. `today`,
`list_tasks`, `review_tasks` and the dashboard read the cache. Sync is
read-only, so read-only accounts are synced too. Calendar entries have
their own cache, synced the same way ([calendars](calendar.md)).

Each pass also stores the database's status options and property
descriptions with its sync state, for `projects.list`, `databases.get`
and the checks on task writes. One read does wait for Notion:
`tasks.body`, because page bodies are not cached
([ADR 0017](../adr/0017-rich-tasks.md)).

`tasks.review` (`GET /v1/tasks/review?project=`) reviews one project's
list from the cached fields alone. It flags open tasks that are
`overdue`, `stale` (no edit for 30 days), `unassigned` (only in databases
whose mapping has an assignee field), `idle_priority` (urgent or high, no
edit for 14 days), `idle_in_progress` (no edit for 14 days), `blocked`
(by its status, or by an open task it is blocked by), `unblocked` (see
[Dependencies](#dependencies)) or `no_status` (no status at all; see
[Every task has a status](#every-task-has-a-status)).
It also counts open tasks by status and those without a due date, lists
each person's open tasks, and lists tasks done or cancelled in the last
14 days. The day limits are query parameters (`stale_days`, `idle_days`,
`done_days`), counted in `hub.timezone`. The cache holds only each task's
last edit, with no history, so "stale" means "not edited" and "recently
done" means "edited recently while done". It leaves duplicates and
matching tasks to notes to the agent.

The knowledge base is read from the hub's own index, never from Notion:
`knowledge.search`, `knowledge.list`, `knowledge.get` and
`knowledge.sources` (scope `search`, the caller's readable accounts;
[AI and knowledge base](ai-kb.md#reading)). `knowledge.refresh` (`POST
/v1/knowledge/refresh`, effect `local`) crawls a document, a source or
everything now. Search and list parse their own query strings
(`api/knowledge.rs`), because `source` and `where` repeat.

### Parent tasks and subtasks
A task's size and Notion sub-items are fields
([ADR 0022](../adr/0022-task-sizes-and-subtasks.md)). `service/family.rs`
follows each task's subtask tree in the cache (at most 32 levels, loops
cut) and gives every task read its `parent`, `subtasks` (in Notion's
order, done ones included), `progress` (done of all the tasks at the ends
of the tree) and `next` subtask. It counts here because clients read only
open tasks. `tasks.list` takes `size`, `parent` (that task's subtasks, in
order) and `top_level`.

- `tasks.create` with `parent` puts the subtask in its parent's database
  and project; `tasks.update` takes `size` (`null` clears it), `parent`
  (`null` detaches) and `subtasks` (the whole list, in order). A task in
  another database, or one that would become its own subtask, is refused
  before anything is queued; so is a database whose mapping has no size
  or sub-items (`size_field`, `subtask_field` in `projects.list`).
- After its own write, `Cache::upsert_linked` makes both sides of the
  relation agree, as Notion does (the old parent lets go of a moved task,
  the new one lists it last, a replaced subtask loses its parent), and
  the hub announces `task.changed` for each task that changed and every
  task above, so devices read their progress again.

### Dependencies
Notion's dependency relation maps to `blocked_by` and `blocking`
([ADR 0028](../adr/0028-task-dependencies.md)). `service/dependencies.rs`
gives every task read its `blocked_by` and `blocking` links (done ones
included) and `blocked`: true while a task it is blocked by is open. The
status is never changed. `tasks.list` takes `blocked` (`true` or `false`,
one `json_each` join in the cache).

- `tasks.create` and `tasks.update` take `blocked_by` (the whole list).
  A blocker in another database, the task itself, or one that waits for
  the task through its own blockers is refused before anything is queued;
  so is a database without `dependency_field`. `tasks.create` also takes
  `blocking`, the tasks that wait for the new one, refused the same way
  when one is in another database or would close a loop with its
  `blocked_by` ([ADR 0032](../adr/0032-blocked-tasks-in-the-app.md)).
- `Cache::upsert_linked` keeps both sides in step after the hub's own
  write, and finishing or reopening a task announces `task.changed` for
  the tasks it blocks.
- A sync does the same for every page it fetches (`Cache::apply`). Notion
  fills in the other side of a dependency without counting it as an edit,
  so an incremental pass never fetches that task; without this it would
  keep its old side until the hourly full sync. A hub write made since the
  pass started wins, as for any synced page.
- `tasks.review` counts a task an open task blocks as blocked and flags
  it `blocked`; `unblocked` flags a task whose status is blocked though
  everything it waited for is finished.

### Archived projects
A project the user archived is hidden, never changed in Notion
([ADR 0020](../adr/0020-archived-projects-on-the-hub.md)). `projects.rs`
keeps the ids; `projects.update` (`PATCH /v1/projects/{project}`,
`tasks:write` for every account of the project) archives and restores,
and announces `project.changed`. `service::hidden_projects` is the one
rule: `projects.list`, `tasks.list`, `meetings.list` and
`knowledge.search` and `knowledge.list` leave archived projects (their
databases, tasks, entries and pages) out unless `include_archived=true` or
`project=` names one. Every knowledge-base read takes `service::knowledge_scope`
(readable accounts, archived projects out) the same way.
`tasks.today`, `form_options.get` and the capture model's
project list always leave them out. Reads by ref or id (`tasks.get`,
`tasks.review`, `databases.get`, `knowledge.get`) find them.

### Knowledge writes
`service/knowledge/write.rs` holds the knowledge write operations
([ADR 0040](../adr/0040-knowledge-sources.md)) in three tiers: safe
(`knowledge.create`, `knowledge.append`), risky (`knowledge.update`,
`knowledge.move`, with `expect_title` and, for a body, the version
`knowledge.body` gave) and destructive (`knowledge.delete`, one document
to Notion's trash). Before anything is queued they check the scope
`knowledge:write:<account>`, a writable account, a target inside the
knowledge base (a source, a document, or a database the crawl knows;
never a task or calendar database), row properties against the
database's schema, and the title the agent expects. `knowledge/write.rs`
queues the write (`knowledge-write:<account>`, actions
`knowledge.create|append|update|move|delete`), sends it through
`NotionWrites` (the hub's Notion clients), records the audit entry with
the token's name, and re-indexes the page at once. The request waits up
to the send timeout and answers `sent`, `queued` or `failed`; a
background job retries queued writes every minute. A create with an
unclear outcome is looked for under its parent before anything is
repeated, and an append with one is not repeated.

### Hand-offs
The Atrium app hands a task off to an agent in T3 and records the thread
here, so every device can open it ([ADR 0023](../adr/0023-hand-off-to-t3.md)).
`handoffs.rs` keeps each hand-off; `tasks.handoff`
(`POST /v1/tasks/{ref}/handoff`, `tasks:write` for the task's account)
records one with the thread's id, an `https://` link, the model and the
branch, and announces `task.changed`. Every task the hub returns carries
its latest hand-off as `thread`. Notion is not changed.

Machines (desktops with the Atrium app and T3) report themselves every
minute (`handoff.machines.report`: models, repositories, last use), and
`handoff.machines` lists them. Any device asks one to hand a task off with
`tasks.handoff.request`; the machine claims the job, starts the thread and
finishes it with the thread or the error (`handoff.jobs.*`), and each step
is announced as `handoff.changed`. Unclaimed jobs fail after ten minutes,
unfinished claimed ones after five. A project's repository for
hand-offs (`projects.update` `repo`, `base`) is kept here too
([ADR 0025](../adr/0025-hand-off-to-other-machines.md)).

### Task keys
Each cached task also gets a key, `<prefix>-<n>` (`VOP-42`), which every
operation that takes a ref also accepts ([ADR 0015](../adr/0015-task-keys.md)).
`tasks.rs` keeps them in tables the cache never deletes from:
`task_keys` (a number and the latest title per task), `task_key_spaces`
(the next number per database, and whether it is numbered yet) and
`task_key_prefixes` (each database's prefix and old aliases).

- A database is numbered at the end of its first full pass, oldest task
  first by Notion's `created_time`. After that, `upsert_row` gives each
  new task the next number in the same transaction, whether sync or the
  hub's own write brought it.
- Numbers are never reused. A deleted task keeps its key, which then
  answers 404 with its last title.
- Before each sync pass the hub gives every mapped database, writable or
  read-only, a prefix: the mapping's `key_prefix`, else the one it has,
  else one derived from its name. Problems (an invalid or taken
  `key_prefix`) are logged; the current prefix stays.
- `service::resolve` turns a ref, key, Notion page URL or page id into
  the task's source. Keys, URLs and page ids only find tasks in accounts
  the caller may read or write. The outbox, audit log and events keep
  full refs.
- `tasks.update` and `tasks.delete` refuse with 409, before queueing
  anything, when `expect_title` is set and the task's title does not
  contain it.
- `tasks.update` with `project` moves a task to another project in its
  database. The database must map a project property Atrium can write
  (`project_field` in `projects.list`), and the project must be in the
  same workspace. Otherwise it is refused with 409 ([ADR 0019](../adr/0019-delete-move-and-app-settings.md)).
- `tasks.delete` queues `task.delete`: the page goes to Notion's trash,
  the cached task is dropped and `task.changed` is announced.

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
  C->>S: create_task / update_task / delete_task / accept suggestion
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

### Every task has a status
Where a task's database has a status (its mapping writes `status`, shown
as `status_field` in the registry), every task has one
([ADR 0037](../adr/0037-every-task-has-a-status.md)):

- `check_draft` refuses a new task without `status` or `status_option`:
  `tasks.create`, accepting a suggestion, and `inbox.add` /
  `suggestions.create` once the database is known. The 400 lists the
  statuses and tells an agent to ask the user when unsure. A suggestion
  without a database waits without one.
- `tasks.update` refuses a change to a task that has no status (made in
  Notion) unless it gives one. A status can't be cleared, and the status
  property can't be written through `properties`.
- The Notion connector refuses a draft without one when it builds the
  page, behind every path, the admin `notion create-task` included.
- The hub's own suggestions start as `todo`: a capture's, and one made
  from an email.

Calendar writes use the same outbox under `notion-calendar:<account>` and
`google:<account>` (the projection to Google too), sent by `calendar.rs`
([calendars](calendar.md)).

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
| `suggestions/0001_init`, `suggestions/0002_decided_by` | suggestions, read-only since `inbox/0002` copied them into inbox items |
| `inbox/0001_init`, `inbox/0002_from_suggestions` | inbox items and the Skipped log ([ADR 0030](../adr/0030-inbox-items.md)) |
| `tokens/0001_init` | tokens |
| `knowledge/0001_pages`, `knowledge/0002_sources`, `kb/0001_init`, `kb/0002_document_meta` | knowledge base: crawl state, sources and cursors; documents, chunks, structure ([ADR 0040](../adr/0040-knowledge-sources.md)) |
| `notion/0001_idempotency` | Notion idempotency store |
| `meetings/0001_cache`, `meetings/0002_projection` | meeting cache and the Google projection ([calendars](calendar.md)) |
| `projects/0001_archived` | archived projects |
| `handoffs/0001_init`, `handoffs/0002_machines` | tasks handed off to T3 threads; machines, project repositories and hand-off jobs |
| `time/0001_init` | the Toggl entries mirror and the sync cursor ([time tracking](time-tracking.md)) |

## CLI

`atrium-hub` with no subcommand serves. Other subcommands, run on the VPS as
`atrium` ([how](../deploy.md#running-hub-commands-on-the-vps)):

| Command | What |
|---|---|
| `--check-config` | validate config, secrets and mapping files (the deploy gate) |
| `openapi` | print the OpenAPI document (needs no config) |
| `backup`, `verify <file>` | online backup; integrity check of a copy |
| `token create\|list\|grant\|revoke` | client tokens; `grant` adds scopes to an existing one |
| `tasks today\|list\|sync` | the task cache |
| `notion discover\|draft-mapping\|tasks\|create-task` | Notion: discovery, mapping drafts, tasks; writes go through the outbox |
| `registry` | what the capture form will offer |
| `kb ingest\|sources\|search\|get\|list\|refresh\|stats` | the knowledge base: crawl, sources, search with filters, one document, listings, refresh now ([AI and knowledge base](ai-kb.md#knowledge-base)) |
| `calendar sync\|status\|list\|project\|flush` | calendars and the Google projection ([calendars](calendar.md)) |
| `time sync [--dry-run] [--days N]\|status` | Toggl → Notion time tracking ([time tracking](time-tracking.md)) |

## Related

- [Connecting clients](../clients.md): every REST route, MCP tool and event
- [Client and CLI](cli.md): `atrium-client` and the `atrium` command
- [OpenAPI document](../api/openapi.json): the contract, generated from the catalog
- [Deploy runbook](../deploy.md): build, provision, deploy, back up
- [Notion connector](notion.md), [AI and knowledge base](ai-kb.md), [Calendars and meetings](calendar.md)
- API types: [`crates/core/src/api.rs`](../../crates/core/src/api.rs)
