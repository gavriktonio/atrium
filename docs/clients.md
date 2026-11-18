# Connecting clients

How Claude Code, Codex, T3 agents and Hermes connect to the hub: the
`atrium` CLI for agents with a shell, the MCP server for the rest, and the
REST API underneath both. The decisions behind it are in
[ADR 0010](adr/0010-api-access-and-mcp.md) and
[ADR 0012](adr/0012-connection-layer-and-code-mode.md).

| | |
|---|---|
| MCP endpoint | `http://hermes-live:7410/mcp` (Streamable HTTP) |
| REST base | `http://hermes-live:7410/v1` |
| Contract | `GET /v1/openapi.json` ([copy in the repo](api/openapi.json)) |
| CLI | `atrium` ([Client and CLI](components/cli.md)) |
| Auth | `Authorization: Bearer <token>`, one token per client |
| Reachable from | the tailnet only |

## 1. Allow port 7410 on the tailnet (once)
Other machines time out on 7410 until the Tailscale access policy allows
it. See [deploy.md](deploy.md#tailnet-access). Check from the Mac:

```sh
curl -fsS http://hermes-live:7410/health
```

## 2. Create a token per client
On the VPS, as the `atrium` user (see [deploy.md](deploy.md#running-hub-commands-on-the-vps)
for the full `runuser` incantation):

```sh
atrium-hub token create agents-mac \
  --scope tasks:read --scope tasks:write:personal --scope tasks:write:work \
  --scope inbox:add --scope inbox:read --scope search
```

It prints the token once. Store it in the client machine's keychain or a
git-ignored env file, never in a repo.

Suggested tokens:

| Client | Name | Scopes |
|---|---|---|
| Claude Code, Codex and T3 on the Mac | `agents-mac` | `tasks:read tasks:write:personal tasks:write:work inbox:add inbox:read search meetings:read meetings:write:personal meetings:write:work` |
| Claude Code / Codex on the PC | `agents-pc` | same |
| Hermes | `hermes` | same (ADR 0004: Hermes is owner-only, so a normal token) |
| Edge app | (the `hub.api_token_env` token) | `*` |
| Background jobs that should only propose | e.g. `rules` | `tasks:read inbox:add` |

Agents never get `inbox:review` (or `suggestions:review`): accepting an
inbox item is for you, in the app. An agent writes from the Inbox only
when you hand an item off to it, with `inbox.complete`
([ADR 0030](adr/0030-inbox-items.md)). The older `suggestions:write` and
`suggestions:review` cover `inbox:add` and `inbox:review`, so existing
tokens keep working; `inbox:add` and `inbox:review` each cover
`inbox:read`.

```sh
atrium-hub token list
atrium-hub token grant agents-mac --scope meetings:read --scope meetings:write:work
atrium-hub token revoke agents-pc
```

### Writing to the knowledge base

Agents write knowledge pages only with `knowledge:write:<account>` (or
`knowledge:write` for every account), [ADR 0040](adr/0040-knowledge-sources.md).
No other scope covers it, `tasks:write` included, so no existing token
gains it by itself; only `*` (the edge app's `hub.api_token_env` token)
has it already. Grant it to the agents that should write:

```sh
atrium-hub token grant agents-mac --scope knowledge:write:personal
atrium-hub token grant hermes --scope knowledge:write:personal --scope knowledge:write:work
```

A read-only account (`writable: false`) refuses knowledge writes whatever
the token says. Finding the document to write needs `tasks:read` (or the
write scope) for its account; reading a body for editing needs `search`.

## 3. Install the CLI (agents with a shell)
Claude Code, Codex and T3 agents can run shell commands, and for anything
that chains or loops over results the CLI works better than MCP: the agent
writes one pipeline instead of making one tool call per step.

```sh
cargo install --locked --path apps/cli
security add-generic-password -U -a "$USER" -s atrium-mcp -w   # macOS: paste the token
atrium today
atrium ops                # everything the hub can do
```

The CLI reads the token from `ATRIUM_TOKEN`, else the macOS keychain item
`atrium-mcp`, else `~/.config/atrium/token`. The fallbacks matter for
Codex, whose shells drop env vars named like secrets. For MCP's
`${ATRIUM_TOKEN}` header, also export it in `~/.zshrc`:
`export ATRIUM_TOKEN="$(security find-generic-password -s atrium-mcp -w 2>/dev/null)"`.

Codex runs commands in a sandbox without network access, so it asks to run
`atrium` outside it. Allow commands starting with `atrium` once and it
stops asking.

Details and examples are in [Client and CLI](components/cli.md). With the
skill installed (step 5), agents use the CLI, so MCP (step 4) is optional:
add it for clients without a shell.

## 4. Register the MCP server

### Claude Code (and T3 threads running Claude)
```sh
export ATRIUM_TOKEN=...   # e.g. from the keychain in ~/.zshrc:
# export ATRIUM_TOKEN="$(security find-generic-password -s atrium-mcp -w)"
claude mcp add --scope user --transport http atrium http://hermes-live:7410/mcp \
  --header 'Authorization: Bearer ${ATRIUM_TOKEN}'
claude mcp list
```

The single quotes keep `${ATRIUM_TOKEN}` literal, so Claude Code expands
it at start-up and the token is not written into `~/.claude.json`.

### Codex (and T3 threads running Codex)
In `~/.codex/config.toml`:

```toml
[mcp_servers.atrium]
url = "http://hermes-live:7410/mcp"
bearer_token_env_var = "ATRIUM_TOKEN"
```

### The PC
Same as above with the PC's own token. On Windows, set `ATRIUM_TOKEN` as
a user environment variable.

### Hermes
Optional: Hermes already uses the CLI and the skill
([step 5](#hermes-cli-and-skill)). Atrium never edits Hermes's files
(AGENTS.md), so add this yourself. Hermes
runs on the same VPS, so it reaches the hub on the tailnet address. In
Hermes's config, under `mcp_servers`:

```yaml
mcp_servers:
  atrium:
    url: "http://100.67.16.14:7410/mcp"
    headers:
      Authorization: "Bearer ${ATRIUM_TOKEN}"
```

Put the `hermes` token in Hermes's own secrets as `ATRIUM_TOKEN`, then
restart Hermes. Check the exact keys against the Hermes version you run:
some versions want the header value written out rather than taken from an
env var.

## 5. Install the skill
The skill tells agents when to reach for Atrium (a task, a deadline, "what's
on today", project context) and how to use the `atrium` CLI for it. Link
it into Claude Code's and Codex's skills folders (T3 threads use the same
folders):

```sh
ln -sfn "$PWD/integrations/skills/atrium" ~/.claude/skills/atrium
ln -sfn "$PWD/integrations/skills/atrium" ~/.codex/skills/atrium
```

### Hermes (CLI and skill)
Hermes's `second-brain` profile (the owner's; leave the other profiles
alone) runs its terminal in persistent Docker
sandboxes. They can reach the hub by tailnet IP but cannot resolve
`hermes-live`. Changing `docker_volumes` would recreate those containers
and lose the bot's browser logins, so the binary travels with the skill,
whose folder Hermes already mounts into every sandbox. Do this by hand
(Atrium never edits Hermes's files on its own):

1. Build the CLI: `cargo zigbuild --release --locked --target x86_64-unknown-linux-musl -p atrium-cli`
   (or take `atrium-x86_64-linux-musl` from a release).
2. Copy `SKILL.md` to
   `/opt/hermes/instances/second-brain/root-home/.hermes/profiles/second-brain/skills/productivity/atrium/`
   and the binary to `scripts/atrium` next to it, owned by `hermes`. Copy,
   don't symlink: a symlink under `skills/` changes how Hermes mounts it.
   Also install the binary as `/usr/local/bin/atrium` on the host.
3. Pin the skill so the curator never archives it:
   `hermes -p second-brain curator pin atrium` (as `hermes`, with the
   instance's `HOME` and `HERMES_HOME`).
4. Put the `hermes` token in the instance `.env` and the profile `.env` as
   `ATRIUM_TOKEN`. In the profile's `config.yaml`, under `terminal:`, add
   `ATRIUM_TOKEN` to `env_passthrough` and `docker_forward_env`, and
   `ATRIUM_URL: http://100.67.16.14:7410` to `docker_env`. None of these
   change the container fingerprint.
5. In each running sandbox, put the CLI on PATH:
   `docker exec <container> ln -sfn /root/.hermes/skills/productivity/atrium/scripts/atrium /usr/local/bin/atrium`.
   A sandbox created later lacks the link; the skill then tells Hermes to
   run `scripts/atrium` from the skill's folder.
6. Restart the gateway: `systemctl --user -M hermes@ restart hermes-instance@second-brain`.

To update the CLI or the skill, repeat steps 1, 2 and 5 (the link already
points at the new binary).

## MCP tools

The server is stateless (no MCP sessions) and answers with JSON. Its
instructions tell agents what Atrium is, that `today` gives today's date
and time zone, and that some accounts are read-only. Each tool wraps one
operation of the hub's catalog and names it in its `_meta`
(`atrium/operation`). The tools cover the common operations; the CLI and
REST reach all of them.

| Tool | Scope | Arguments | What it does |
|---|---|---|---|
| `today` | `tasks:read` | none | Your open tasks due today or overdue, across every account the token may read, plus today's date, the time zone and your person id |
| `list_tasks` | `tasks:read` | `account`, `project`, `assignee` (person id or `me`), `due_on_or_before`, `due_on_or_after`, `include_done`, `include_archived`, `text`, `size`, `parent` (its subtasks, in order), `top_level`, `blocked` (`true`: an open task blocks it; `false`: ready to start), `limit` (default 50, max 200) | Tasks matching the filters, soonest due first, each with its `size`, `parent`, `subtasks`, `progress`, `next`, `blocked_by`, `blocking` and `blocked`; `truncated` says more matched |
| `review_tasks` | `tasks:read:<account>` | `project`, `stale_days` (default 30), `idle_days` (default 14), `done_days` (default 14) | What in one project's tasks needs attention: open tasks flagged `overdue`, `stale`, `unassigned`, `idle_priority`, `idle_in_progress`, `blocked` (by its status or an open blocker), `unblocked` or `no_status`; counts; each person's open tasks; recently done tasks |
| `get_task` | `tasks:read:<account>` | `ref`: the task's key (`VOP-42`), ref, Notion URL or page id | One task, with `status_option` and its database's other `properties` |
| `get_task_body` | `tasks:read:<account>` | `ref` | The page body as Markdown, whether `update_task` can replace it (`editable`, else a `reason`) and its `version` |
| `get_database` | `tasks:read:<account>` | `ref`: a database ref | Every property of a task database: `type`, the `field` it fills, `writable`, `options` |
| `list_projects` | `tasks:read` | `include_archived` | Projects, their task databases (with `ref`, `writable`, `project_field` and `statuses`) and assignable people |
| `update_project` | `tasks:write:<account>` | `project`, `archived` | Archives (`true`) or restores (`false`) a project: hidden from every device and agent, Notion unchanged |
| `create_task` | `tasks:write:<account>` | `title`, `database` (a ref) or `project`, `status` or `status_option` (required), `priority`, `due`, `assignees`, `size`, `parent` (a subtask, in its parent's database), `blocked_by` (tasks in its database to finish first), `blocking` (tasks in its database that wait for it), `properties`, `body`, `source_link`, `idempotency_key` | Creates a task the user asked for, through the outbox |
| `update_task` | `tasks:write:<account>` | `ref` (key or ref), `title`, `status` or `status_option`, `priority`, `due`, `clear_due`, `assignees`, `project`, `size` or `clear_size`, `parent` or `clear_parent`, `subtasks` (in order), `blocked_by` (the whole list; `[]` clears it), `properties`, `body` (with `body_version`) or `append_body`, `idempotency_key`, `expect_title` | Changes a task; with `expect_title`, only if its title contains that text. `project` moves it, only where its database has `project_field`; size and subtasks only where it has `size_field` and `subtask_field`, blockers where it has `dependency_field` |
| `delete_task` | `tasks:write:<account>` | `ref`, `expect_title`, `idempotency_key` | Deletes a task (Notion: to the trash, where it can be restored) |
| `create_suggestion` | `suggestions:write` | as `create_task`, with `database` and `project` optional; `status` or `status_option` required once either is given | Proposes a task the user did not ask for; it waits for review in the app (an alias of `inbox_add`) |
| `inbox_list` | `inbox:read` | `state`, `kind`, `source_key`, `limit` | What waits in the Inbox, newest first ([ADR 0030](adr/0030-inbox-items.md)) |
| `inbox_get` | `inbox:read` | `id` | One item, with its action, source and `handoff.comment` |
| `inbox_add` | `inbox:add` | one `action` (`create_task`, `update_task` or `create_event`) or a `note`, `title`, `source`, `source_key`, `guesses`, `idempotency_key` | Proposes one thing the user did not ask for; three things make three items with the same `source_key` |
| `inbox_complete` | `inbox:add` + the target's write scope | `id`, `action` (changed, same kind) | Applies an item handed off to the agent, through the outbox |
| `inbox_return` | `inbox:add` | `id`, `reason` | Gives a handed-off item back to the Inbox |
| `search_context` | `search` | `query`, `limit` (default 5, max 20), filters: `project`, `sources` (ids or names), `under` (a path or document), `properties` (`Name=Value`), `parent`, `top_level`, `kind` (`page`, `row`), `database`, `include_archived` | Searches the knowledge base (the Notion pages and databases of every [knowledge source](components/ai-kb.md#knowledge-sources)); the best section of each document with its `document_id`, path, source and properties |
| `get_document` | `search` | `document` (id, Notion URL or page id), `section` | One knowledge document whole: Markdown (or one section), properties, path, parent, children, headings |
| `list_documents` | `search` | the filters of `search_context`, `offset`, `limit` (default 50, max 200) | Knowledge documents in path order, paged (`next_offset`) |
| `list_knowledge_sources` | `search` | none | The knowledge sources: purpose, state, document count, last crawl |
| `refresh_knowledge` | `search` | `source` or `document` (neither: everything the token reads) | Reads them from Notion again now; changes only Atrium's index |
| `get_knowledge_body` | `search` | `document` (id, Notion URL or page id) | A knowledge document's body for editing: `editable`, `reason`, `version` |
| `create_knowledge_page` | `knowledge:write:<account>` | `under` (a source id, a document, or a database inside a source), `title`, `body`, `properties` (rows: by name, existing options only), `idempotency_key` | **Safe.** A new page or row, through the outbox; searchable at once |
| `append_to_knowledge_page` | `knowledge:write:<account>` | `document`, `markdown`, `idempotency_key` | **Safe.** Adds Markdown at the end of the body |
| `update_knowledge_page` | `knowledge:write:<account>` | `document`, `expect_title` (required), `title`, `properties`, `body` with `body_version`, `idempotency_key` | **Risky, ask first.** Replaces the body (refused if it changed since it was read, or is not editable), changes the title or a row's properties |
| `move_knowledge_page` | `knowledge:write:<account>` | `document`, `under` (a page source or a document, same account), `expect_title`, `idempotency_key` | **Risky, ask first.** Moves a page (not a row, not a source's root) |
| `delete_knowledge_page` | `knowledge:write:<account>` | `document`, `expect_title`, `with_children`, `idempotency_key` | **Destructive, always ask.** One document to Notion's trash; refused for a source's root and, without `with_children`, for a document with sub-pages |
| `list_meetings` | `meetings:read` | `from`, `to` (dates, default the next 7 days), `account`, `project`, `kind`, `calendar`, `text`, `include_archived`, `limit` | Calendar entries from Notion calendars and shown Google calendars |
| `list_calendars` | `meetings:read` | none | Calendars: `ref`, name, account, time zone, `writable`, optional `fields`; the projection |
| `create_meeting` | `meetings:write:<account>` | `title`, `calendar` (a ref), `start`/`end` (RFC 3339 with offset) or `date`/`end_date`, `timezone`, `kind`, `project`, `attendees`, `location`, `body`, `idempotency_key` | Creates an entry the user asked for, through the outbox; nobody is invited |
| `update_meeting` | `meetings:write:<account>` | `ref`, any of the fields above, `clear_project`, `clear_location` | Changes an entry (not recurring Google events or invitations) |
| `delete_meeting` | `meetings:write:<account>` | `ref`, `idempotency_key` | Deletes an entry (Notion: to the trash) |

- Dates are `YYYY-MM-DD`. Statuses: `todo`, `in_progress`, `blocked`,
  `done`, `cancelled`; `status_option` names one of a database's own
  `statuses` instead. Priorities: `urgent`, `high`, `medium`, `low`.
- `properties` takes values as `get_task` shows them, by property name;
  `null` clears one. Select values must be existing options.
- A task's `ref` is `<connector>:<account>:<database>:<id>`, e.g.
  `notion:personal:d5000000-…:c0000000-…`; a database's is
  `<connector>:<account>:<database>`. Pass them back unchanged.
- Every task has a status ([ADR 0037](adr/0037-every-task-has-a-status.md)):
  `create_task`, `create_suggestion` and `inbox_add` for a known database
  refuse a task without `status` or `status_option`, and `update_task`
  refuses a change to a task with no status unless it gives one. Agents
  pick the status from what the user said and ask when they are not sure.
- `create_task`, `update_task` and `delete_task` answer `sent` (with the task), `queued`
  (with the outbox id; the hub keeps retrying) or `failed` (with an error).
  They wait up to 20 s for Notion. Retrying with the same `idempotency_key`
  never writes twice; without one, every call is a new write.
- Results only include accounts the token may read; `tasks:read` without an
  account covers all of them. Some accounts are read-only in the hub config
  (`writable: false`): writes there are refused whatever the token says, and
  `list_projects` marks their databases `writable: false`.
- Projects the user archived, and their tasks, calendar entries and pages,
  are left out of every list and search unless `include_archived` is set
  or `project` names one; `today` always leaves them out. Projects come
  with `archived` ([ADR 0020](adr/0020-archived-projects-on-the-hub.md)).
- Refusals (a missing scope, a read-only account, bad arguments) come back
  as tool errors with a message, not as protocol errors.
- Knowledge writes come in three tiers, named in each tool's description
  and annotations: create and append are safe; update and move need the
  user's yes in the conversation; delete is asked every time, one document
  at a time. The hub cannot know whether the user agreed: it enforces
  `expect_title`, body versions, the knowledge base's boundaries (never a
  task or calendar database, never a source's root) and the scopes, and
  the agent does the asking. Nothing changes a database's schema or the
  sources, and nothing deletes in bulk. They answer `sent`, `queued` or
  `failed` like task writes.

## REST
Every operation is under `/v1`, for the edge app, the dashboard, scripts
and the CLI. `GET /v1/openapi.json` describes all of them (OpenAPI 3.1,
generated from the hub's operation catalog). Its copy in the repo is
[`docs/api/openapi.json`](api/openapi.json), and `atrium ops` lists them.
The Rust types live in `crates/core/src/api.rs`. The common routes:

| Route | Scope | Body / query | Answer |
|---|---|---|---|
| `GET /v1/today` | `tasks:read` | | `TodayResponse` |
| `GET /v1/tasks` | `tasks:read` | `?account=&project=&assignee=&due_on_or_before=&due_on_or_after=&include_done=&include_archived=&text=&limit=` | `TaskList` |
| `GET /v1/tasks/{ref}` | `tasks:read:<account>` | | `TaskItem` |
| `POST /v1/tasks` | `tasks:write:<account>` | `CreateTaskRequest` | `WriteResult` |
| `PATCH /v1/tasks/{ref}` | `tasks:write:<account>` | `UpdateTaskRequest` | `WriteResult` |
| `GET /v1/projects` | `tasks:read` | `?include_archived=` | `ProjectsResponse` |
| `PATCH /v1/projects/{project}` | `tasks:write:<account>` | `UpdateProjectRequest` (`archived`) | `ProjectInfo` |
| `GET /v1/meetings` | `meetings:read` | `?from=&to=&account=&project=&kind=&calendar=&text=&include_archived=&limit=` | `MeetingList` |
| `GET /v1/meetings/{ref}` | `meetings:read:<account>` | | `MeetingItem` |
| `POST /v1/meetings` | `meetings:write:<account>` | `CreateMeetingRequest` | `MeetingWriteResult` |
| `PATCH /v1/meetings/{ref}` | `meetings:write:<account>` | `UpdateMeetingRequest` | `MeetingWriteResult` |
| `DELETE /v1/meetings/{ref}` | `meetings:write:<account>` | `?idempotency_key=` | `MeetingWriteResult` |
| `GET /v1/calendar-status` | `meetings:read` | | `CalendarStatus` |
| `GET /v1/messages` | `messages:read` | `?account=&text=&before=&limit=` | `MessageList` |
| `GET /v1/messages/{ref}` | `messages:read:<account>` | | `MessageItem` (with `body`) |
| `GET /v1/local-jobs` | `inbox:read` | | `LocalJobsStatus` |
| `POST /v1/email/classify` | `inbox:add` | `Email` | `Decision` (503 while the Mac is away) |
| `GET /v1/inbox` | `inbox:read` | `?state=&kind=&source_key=&hide_snoozed=&limit=` | `InboxItem[]` |
| `GET /v1/inbox/{id}` | `inbox:read` | | `InboxItem` |
| `POST /v1/inbox` | `inbox:add` | `AddInboxItemRequest` (one `action`, or a `note`) | `InboxItem` |
| `POST /v1/inbox/{id}/accept` | `inbox:review` + the target's write scope | `AcceptItemRequest` | `InboxDecision` |
| `POST /v1/inbox/{id}/complete` | `inbox:add` + the target's write scope | `CompleteItemRequest` | `InboxDecision` |
| `POST /v1/inbox/{id}/return` | `inbox:add` | `ReturnItemRequest` (`reason`) | `InboxItem` |
| `POST /v1/inbox/{id}/dismiss`, `/snooze`, `/handoff` | `inbox:review` | none, `SnoozeRequest`, `InboxHandoffRequest` | `InboxItem` |
| `POST /v1/inbox/{id}/handoff/request` | `inbox:review` | `HandoffJobRequest` (`note`: what to change) | `HandoffJob` (with `item`) |
| `GET /v1/inbox/skipped`, `POST /v1/inbox/skipped` | `inbox:read`, `inbox:add` | `?days=&limit=`, `SkipEmailRequest` | `SkippedEmail[]`, `SkippedEmail` |
| `POST /v1/suggestions` | `suggestions:write` | `CreateSuggestionRequest` | `Suggestion` (an alias of `inbox.add`) |
| `GET /v1/search` | `search` | `?q=&project=&include_archived=&limit=` | `SearchResponse` |
| `GET /v1/knowledge/documents/{document}/body` | `search` | | `KnowledgeBody` |
| `POST /v1/knowledge/documents` | `knowledge:write:<account>` | `CreateKnowledgeRequest` | `KnowledgeWriteResult` |
| `POST /v1/knowledge/documents/{document}/append` | `knowledge:write:<account>` | `AppendKnowledgeRequest` | `KnowledgeWriteResult` |
| `PATCH /v1/knowledge/documents/{document}` | `knowledge:write:<account>` | `UpdateKnowledgeRequest` | `KnowledgeWriteResult` |
| `POST /v1/knowledge/documents/{document}/move` | `knowledge:write:<account>` | `MoveKnowledgeRequest` | `KnowledgeWriteResult` |
| `DELETE /v1/knowledge/documents/{document}` | `knowledge:write:<account>` | `?expect_title=&with_children=&idempotency_key=` | `KnowledgeWriteResult` |
| `GET /v1/sync-status` | `tasks:read` | | sync state per task database |
| `GET /v1/events` | `events` | | Server-Sent Events |
| `GET /v1/openapi.json` | any token | | the OpenAPI document |

Errors are `{"error": "..."}` with 400 (bad input), 401 (bad token), 403
(missing scope), 404 (unknown task), 409 (read-only account or a database
the hub cannot write to) or 503 (knowledge base unavailable).

```sh
curl -fsS -H "Authorization: Bearer $ATRIUM_TOKEN" http://hermes-live:7410/v1/today
curl -fsS -H "Authorization: Bearer $ATRIUM_TOKEN" -H 'Content-Type: application/json' \
  -d '{"title":"Renew the passport","project":"home","due":"2026-12-01"}' \
  http://hermes-live:7410/v1/tasks
```

### Events
`GET /v1/events` streams one SSE message per event; `event:` is the type
and `data:` the JSON. Events carry ids, not content, and a token only gets
events of accounts it may read (events without an account go to every
`events` token):

| Event | Data |
|---|---|
| `suggestion.created` | `id`, `account` (of the draft's database, or null) |
| `suggestion.updated` | `id`, `status` (`accepted`/`dismissed`), `account` |
| `inbox.changed` | `id`, `state` (`ready`/`processing`/`done`/`dismissed`), `account` (or null): an item was added, decided, snoozed, woke up, handed off or given back. Items that create a task also send the `suggestion.*` events |
| `task.changed` | `account`, `database` (ref), `task` (ref, or null when a sync pass changed the database) |
| `write.finished` | `outbox_id`, `account`, `status` (`sent`/`failed`), `task` (ref) |
| `project.changed` | `project` (id), `account` (or null): archived or restored, so what is hidden changed |
| `resync` | none: events were missed, reload what you show |

Idle streams get a keep-alive comment every 15 s. A token revoked while a
stream is open keeps that stream until it reconnects.

## Related

- [Hub](components/hub.md): the service layer behind these routes and tools
- [Deploy runbook](deploy.md): creating tokens on the VPS
- [Glossary](glossary.md): refs, scopes, principals
