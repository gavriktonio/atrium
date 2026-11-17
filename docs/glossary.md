# Glossary

Terms that recur across the code and the wiki, with where to read more.

## Account

One configured workspace of a connector, e.g. the Notion accounts
`personal` and `work`. Scopes and `writable: false` apply per account.
See [Hub](components/hub.md).

## Archived project

A project the user hid. The hub keeps the flag (`projects.update`), and
every read leaves the project, its tasks, calendar entries and pages out
unless asked for with `include_archived` or by naming it. Notion is not
changed. See [ADR 0020](adr/0020-archived-projects-on-the-hub.md).

## Audit log

One row for every write Atrium made to an external system, with the
principal that asked for it. Written in the same transaction that
completes an outbox entry (`atrium_store::audit`, [ADR 0007](adr/0007-build-and-deploy.md)).

## Canonical model

The connector-independent types in `crates/core/src/model.rs`: `Task`,
`TaskDraft`, `Project`, `Person` and `Event` today (`Suggestion` is in
`suggestion.rs`); `Note`, `Message` and `Link` are planned. Each keeps its
`source`, the raw payload and `extra` fields.
See [Architecture](architecture.md#canonical-model).

## Blocked

An open task that cannot go ahead: its status says so (set by hand), or a
task it is [blocked by](#dependency) is still open (worked out by the hub,
`blocked` on a task read; [ADR 0028](adr/0028-task-dependencies.md)).
The app says such a task is "waiting for" its blockers, and "ready to
start" when its status says blocked but they are all done
([ADR 0032](adr/0032-blocked-tasks-in-the-app.md)).

## Capability

What a connector can do (`tasks.read`, `tasks.write`, `events.read`, ...),
declared in its manifest and implemented as traits in
`crates/core/src/connector.rs`.

## Capture

Selected text plus the text around it, the app, the window and the URL,
sent by the edge app to `POST /v1/captures`. It becomes a suggestion.
See [Edge app](components/edge.md).

## Connection

A row of a Calendar connections database in Notion (or the config's
projection) that sends Notion calendar entries to one calendar:
someone's Google calendar, one-way or two-way, or a subscribe link. See
[calendars](components/calendar.md#calendar-connections) and
[ADR 0039](adr/0039-shared-calendars.md).

## Data source

Notion API 2025-09-03 term: a database contains one or more data
sources, and queries go to a data source. Each mapped data source has a
mapping file. See [Notion connector](components/notion.md).

## Dependency

One task has to be finished before another: Notion's `Blocked by` /
`Blocking` relation, in one database. A task is [blocked](#blocked) while
a task it is blocked by is open ([ADR 0028](adr/0028-task-dependencies.md)).

## Discovery

Finding projects and their task and calendar databases by climbing from
each data source to the top-most page above it. See
[Notion structure](notion-structure.md).

## CLI

`atrium`, the hub's API from a shell, for agents with a shell, scripts and
people. `atrium ops` lists operations and `atrium call <id>` calls any of
them. See [Client and CLI](components/cli.md).

## Edge app

The menu bar app on the Mac (later Windows): hotkey capture, the
suggestion form, the offline queue. See [Edge app](components/edge.md).

## Embedding space

One embedding model at one size, named `<model>@<dimensions>`
(`qwen3-embedding-0.6b@1024`). Vectors are only compared within a space;
several endpoints can serve it. See
[ADR 0008](adr/0008-subscription-fallback-and-portable-embeddings.md).

## Hand-off

Giving a task to an agent in T3 from the Atrium app: a new thread, in the
project's repository on its own branch when it has one, on any machine
with the app (a *machine*, which reports itself to the hub). Another
machine gets it as a *job* through the hub. The hub keeps the thread as
the task's `thread`, so every device can open it. See
[ADR 0023](adr/0023-hand-off-to-t3.md) and [0025](adr/0025-hand-off-to-other-machines.md).
An [inbox item](#inbox-item) can be handed off too: the agent applies it
with the changes in your comment ([ADR 0030](adr/0030-inbox-items.md)).

## Hermes

The chat agent that also runs on the VPS. Atrium never touches its files;
Hermes is a client of Atrium over MCP
([ADR 0004](adr/0004-hermes-and-external-surfaces.md)).

## Idempotency key

A key attached to every write so a retry never writes twice, e.g.
`suggestion:<id>:create_task`. In Notion it is stored in an `atrium_id`
property or an `atrium-key:` marker paragraph.

## Inbox item

One thing in the Inbox waiting for you to decide: a suggestion (one
action: create a task, change a task, create a calendar event) or a
meeting note to push to Notion and process. Items from the same source
(an email, a note, a capture, an agent) are grouped. States: ready,
processing (handed off), done, dismissed; snooze is a time, not a state.
See [ADR 0030](adr/0030-inbox-items.md).

## Key

A task's short name, `<prefix>-<n>` (`VOP-42`): a prefix per task database
and a number the hub counts up per database and never reuses. Accepted
wherever a [ref](#ref) is. See [ADR 0015](adr/0015-task-keys.md).

## Mapping

A YAML file (`config/mappings/*.yaml`) that maps one data source's
properties and values to the canonical model, in both directions. See
[Architecture](architecture.md#property-mapping).

## Page body

The content of a task's Notion page below its properties: notes,
checklists, links. Read with `tasks.body` as Markdown and written with
`body` or `append_body` in `tasks.update`; a body with blocks Markdown
cannot hold is read-only ([ADR 0017](adr/0017-rich-tasks.md)).

## Meeting

A calendar entry, from a Notion calendar database or a shown Google
calendar: a meeting, time off, a deadline or something else (its `kind`).
The API calls them `meetings` ([calendars](components/calendar.md)).

## Occurrence

One page a [series](#series) made in its calendar, for one date. Changing
it changes that occurrence only; trashing it removes it for good.

## Operation

One thing the hub's API can do, named `<resource>.<verb>` (`tasks.list`,
`suggestions.accept`). The operation catalog (`apps/hub/src/ops.rs`) lists
them all with their scope and effect. The routes, `GET /v1/openapi.json`,
the MCP tools and `atrium call` all follow from it
([ADR 0012](adr/0012-connection-layer-and-code-mode.md)). See
[Hub](components/hub.md#operation-catalog).

## Outbox

The single write path to external systems: writes are enqueued with an
idempotency key, retried by a worker with a lease and completed with an
audit row (`atrium_store::outbox`). See [Hub](components/hub.md#write-path).

## Parent task

A task with [subtasks](#subtask), whatever its [size](#size). It shows
how many of its subtasks are done and which one is next; the hub counts
them over the whole subtask tree ([ADR 0022](adr/0022-task-sizes-and-subtasks.md)).

## Principal

Who is calling the hub: the name of the token used. Every external write
records it in the audit log.

## Privacy class

Set per AI job: `local-only` or `cloud-ok`. Every job defaults to
`cloud-ok` today ([ADR 0003](adr/0003-ai-policy.md)).

## Projection

The one-way copy of Notion calendar entries into a Google calendar that
Atrium owns, set up in the hub's config. Edits made there are overwritten
([calendars](components/calendar.md#the-projection)). It is the
[connection](#connection) named `config`.

## Ref

A stable reference: a task is `<connector>:<account>:<database>:<id>`, a
database `<connector>:<account>:<database>`. Clients pass them back
unchanged; a task's [key](#key) works too. See [Connecting clients](clients.md#mcp-tools).

## Registry

The hub's project registry and people directory, built from Notion and
kept in SQLite so the capture form works from the last known lists.

## Series

A recurring calendar entry: a row of a Recurring events database in
Notion with a first occurrence and a rule (`Repeat`, `Until`, or an
`RRULE`). Atrium makes its [occurrences](#occurrence) some weeks ahead
([calendars](components/calendar.md#recurring-series)).

## Size

A task's own effort: Quick (under 30 minutes), Session (one 1–3 hour
block) or Feature (several sessions). The `Size` select in Notion, the
shape of the task's status icon in the app. It says nothing about
subtasks ([ADR 0022](adr/0022-task-sizes-and-subtasks.md)).

## Skipped log

Email the classifier found nothing to do in, kept 30 days with why it was
skipped. A miss can be promoted to an [inbox item](#inbox-item)
([ADR 0030](adr/0030-inbox-items.md)).

## Status option

A task database's own name for a status (`In review`, `Waiting for
feedback`), next to the canonical status it means (`in_progress`,
`blocked`, ...). Tasks carry it as `status_option`, databases list theirs
as `statuses` ([ADR 0017](adr/0017-rich-tasks.md)).

## Scope

What a token may do: `tasks:read[:<account>]`, `tasks:write[:<account>]`,
`suggestions:write`, `suggestions:review`, `inbox:read`, `inbox:add`,
`inbox:review`, `capture`, `search`, `events`,
`meetings:read[:<account>]`, `meetings:write[:<account>]`, `*`. Write does
not imply read ([ADR 0010](adr/0010-api-access-and-mcp.md), [ADR 0016](adr/0016-calendars-and-google-projection.md)).

## Subtask

A task under a [parent task](#parent-task): one of Notion's sub-items
(`Parent item` / `Sub-items`), so always in its parent's database, kept
in the order Notion lists them. A subtask can have subtasks of its own.

## Subscribe link

An ICS feed of a [connection](#connection)'s entries
(`https://…/ics/<token>.ics`) that any calendar app can subscribe to,
read-only. The token is the only secret.

## Suggestion

An [inbox item](#inbox-item) that proposes one action, with the AI's
guess kept next to the draft you submit. Accepting one writes through the
outbox.

## Tailnet

The Tailscale network that is the hub's outer wall. The hub binds only to
loopback or Tailscale addresses ([deploy](deploy.md#tailnet-access)).

## Task cache

Every task of every mapped data source, copied into SQLite every 60 s so
reads never wait for Notion. Notion stays the source of truth.

## Track

A parallel line of work with its own directories, e.g. track B owns
`connectors/notion` for M1. See [Roadmap](roadmap.md#parallel-tracks).
