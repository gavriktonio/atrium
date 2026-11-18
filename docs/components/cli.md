# Client and CLI

`atrium-client` is the typed Rust client for the hub's `/v1` API, and
`atrium` is the command built on it. The CLI is how agents with a shell
(Claude Code, Codex, T3), scripts and people read and write what Atrium
manages. It is Atrium's version of Code Mode: the agent writes a shell
pipeline instead of making one MCP call per step ([ADR 0012](../adr/0012-connection-layer-and-code-mode.md)).

## At a glance

| | |
|---|---|
| Code | [`crates/client`](../../crates/client/) (`atrium-client`), [`apps/cli`](../../apps/cli/) (`atrium-cli`, binary `atrium`) |
| Track | M4 (API) |
| Decisions | [0010](../adr/0010-api-access-and-mcp.md) tokens and scopes, [0012](../adr/0012-connection-layer-and-code-mode.md) connection layer, API as the contract, [0037](../adr/0037-every-task-has-a-status.md) every task has a status |
| Talks to | the hub's `/v1` API, with a token from an env var |
| Status | Done: every operation through `atrium call`, shortcuts for tasks, projects, the Inbox, search, knowledge writes (`kb`), meetings and events |

## How it fits

```mermaid
flowchart LR
  ops["ops.rs<br/>operation catalog"] --> routes["/v1 routes"]
  ops --> spec["/v1/openapi.json<br/>docs/api/openapi.json"]
  ops -. "_meta atrium/operation" .-> mcp["/mcp tools"]
  client["atrium-client"] --> routes
  edge["edge app"] --> client
  cli["atrium CLI"] --> client
  cli -- "ops, call" --> spec
  agent["agent with a shell"] --> cli
  shellless["agent without a shell"] --> mcp
```

The hub's [operation catalog](hub.md#operation-catalog) lists every
operation. The CLI's shortcuts use typed methods of `atrium-client`.
`atrium ops` and `atrium call` instead read the hub's live OpenAPI
document, so they cover operations the client does not wrap yet.

## Install and configure

```sh
cargo install --locked --path apps/cli  # Mac / PC: puts `atrium` on PATH
export ATRIUM_URL=http://hermes-live:7410  # the default
atrium today
```

The token (a per-client one, see [Connecting clients](../clients.md)) is
taken from the first of:

1. the env var `ATRIUM_TOKEN` (`--token-env NAME` for another one);
2. on macOS, the keychain item `atrium-mcp` (`--keychain-service`);
3. the file `~/.config/atrium/token` (`--token-file`, `ATRIUM_TOKEN_FILE`).

The fallbacks exist for agents whose shells drop env vars named like
secrets (Codex). Inside Codex's default sandbox neither the keychain nor
the network is reachable, so Codex runs `atrium` outside it after you
approve it once.

On the VPS, use the `atrium-x86_64-linux-musl` binary from the release. Output is pretty
JSON on a terminal and one line of JSON otherwise (or with `--compact`).

### Tables for agents that read
`atrium today`, `atrium tasks list` and `atrium tasks review` also take `--format table`: one
tab-separated line per task (`id`, `status`, `priority`, `due`,
`assignees`, `updated`, `title`, `url`, plus `project` when the tasks
span several, `size`, `parent` and `subtasks` (done/all) when any task
has one, and `blocked_by` (the keys of its open blockers) when any task is
blocked by one), then `#` notes, among them that agents should name a task
to the user by its title linked to its `url`, not by its key, for example when more tasks matched than
`--limit` or when `--due-before` left out undated tasks. The JSON is for
`jq` pipelines; the table is for agents that read the list. It is about a
fifth of the tokens: the 170 tasks of one work project are 32.7k tokens as
JSON and 6.6k as a table with Gemma 4's tokenizer, which saves a local
model a minute of prompt processing per chat.

The `id` column holds each task's key (`VOP-42`, [ADR 0015](../adr/0015-task-keys.md))
instead of the 90-character ref. The hub assigns and resolves keys, so
`tasks get` and `tasks update` pass them through unchanged, and so do
Notion page URLs and page ids. A hub that sends no keys gets full refs in
the table. The read-only note names key prefixes (`XRI-…`), so the rows it
covers can be told apart, and cells drop control characters, so a title
cannot rewrite the terminal.

`tasks update --expect-title <part of the title>` makes the hub refuse the
change unless the task's title contains that text: an agent updating tasks
picked from a list passes it, so a key copied from the wrong row changes
nothing.

### Statuses, properties and bodies
Every task has a status
([ADR 0037](../adr/0037-every-task-has-a-status.md)): `tasks create`,
`suggest` and `inbox add task` take `--status` or `--status-option`, and
the hub refuses a task without one (exit 2); so is a `tasks update` of a
task that has none, unless it gives one. Each database's status options
are in `atrium projects` (`statuses`), and `tasks update --status-option
"In review"` sets one by name. `atrium tasks
get` shows the database's other properties, `atrium database <ref>` says
which are writable and their options, and `--set Name=value` (JSON when it
parses, text otherwise) and `--unset Name` write them. `atrium tasks body
<key>` reads the page body as Markdown. `--body-file` with the body's
`version` as `--body-version` replaces it, and `--append` adds to its end
([ADR 0017](../adr/0017-rich-tasks.md)):

```sh
atrium tasks body VOP-42 --markdown > body.md     # edit body.md
atrium tasks update VOP-42 --body-file body.md \
  --body-version "$(atrium tasks body VOP-42 | jq -r .version)"
atrium tasks update VOP-42 --append "- [ ] Ask Sam about the build"
atrium tasks update VOP-42 --set Estimate=3 --set 'Tags=["UX","API"]' --unset Sprint
```

Read the version before you edit the file, so a change made in Notion in
the meantime is refused instead of overwritten.

### Sizes and subtasks
Where a database maps them ([ADR 0022](../adr/0022-task-sizes-and-subtasks.md)),
tasks carry a size and Notion's sub-items. `tasks list --size quick`,
`--parent <key>` (its subtasks, in order) and `--top-level` filter by
them; every task shows its `parent`, `subtasks`, `progress` and `next`.

```sh
atrium tasks create --title "Label the boxes" --parent FLAT-7 --size quick
atrium tasks update ATR-12 --parent ATR-9          # make it a subtask
atrium tasks update ATR-12 --no-parent             # and out again
atrium tasks update ATR-9 --subtasks ATR-11,ATR-10,ATR-13   # this order
atrium tasks update ATR-9 --size feature           # --clear-size removes it
```

`--subtasks` replaces the whole list: give every subtask that stays.

### Dependencies
Where a database maps them ([ADR 0028](../adr/0028-task-dependencies.md)),
a task can be blocked by others in its database; it is `blocked` while one
of them is open. `tasks list --blocked` shows the blocked ones, `--ready`
the ones nothing open blocks.

```sh
atrium tasks create --title "Get a developer licence" --project meal-graph --blocked-by TAS-277
atrium tasks create --title "Order a test phone" --project meal-graph --blocks TAS-278   # TAS-278 waits for it
atrium tasks update TAS-278 --add-blocker TAS-280       # --remove-blocker takes one away
atrium tasks update TAS-278 --blocked-by TAS-277,TAS-280   # the whole list
atrium tasks update TAS-278 --no-blockers
```

## Commands

| Command | Operation |
|---|---|
| `atrium today [--format table]` | `tasks.today` |
| `atrium tasks list [--project --account --assignee me --due-before --due-after --include-done --include-archived --text --size --parent <key> --top-level --blocked \| --ready --limit --format table]` | `tasks.list` |
| `atrium tasks review --project <id> [--stale-days --idle-days --done-days --format table]` | `tasks.review` |
| `atrium tasks get <key, ref, Notion URL or page id>` | `tasks.get`, with the other properties |
| `atrium tasks body <key or ref> [--markdown]` | `tasks.body` |
| `atrium tasks create --title ... (--database <ref> \| --project <id>) (--status \| --status-option) [--priority --due --assignee --size --parent <key> --blocked-by <keys> --blocks <keys> --set N=V --body \| --body-file - --source-link --idempotency-key]` | `tasks.create` |
| `atrium tasks update <key or ref> [--title --status \| --status-option --priority --due \| --clear-due --assignee \| --clear-assignees --project <id> --size \| --clear-size --parent <key> \| --no-parent --subtasks <keys> --blocked-by <keys> \| --add-blocker <key> --remove-blocker <key> \| --no-blockers --set N=V --unset N --body \| --body-file - [--body-version] \| --append \| --append-file - --expect-title]` | `tasks.update` |
| `atrium tasks delete <key or ref> [--expect-title --idempotency-key]` | `tasks.delete`: to Notion's trash |
| `atrium projects [--include-archived]` | `projects.list` (with each database's `statuses`; archived projects only when asked) |
| `atrium projects archive\|restore <id>` | `projects.update`: hide a project on every device and from agents, or show it again |
| `atrium projects repo <id> <repo> [--base]` | `projects.update`: the repository its hand-offs run in (`""` clears it) |
| `atrium handoff machines` | `handoff.machines`: machines with the Atrium app and T3, online or not, their models and repositories |
| `atrium handoff start <key> [--machine --model --mode plan\|do\|research --note --repo \| --no-project --wait]` | `tasks.handoff.request`: hand the task off on a machine (default: the one used last) |
| `atrium handoff job <id>` | `handoff.jobs.get` |
| `atrium database <ref>` | `databases.get`: every property, its type, field, writability and options |
| `atrium inbox list [--state ready --kind --source <key> --hide-snoozed --limit --format table]` | `inbox.list` |
| `atrium inbox get <id>` | `inbox.get`: the item, its action, source and hand-off comment |
| `atrium inbox add task --title ... (--status \| --status-option) [--project --database --due --priority --assignee --body --source-link]` | `inbox.add`: a task the user did not ask for |
| `atrium inbox add change <key> [--title --status --priority --due \| --clear-due --assignee --append-body]` | `inbox.add`: a change to one task |
| `atrium inbox add event --title ... --calendar <ref> (--start \| --date) [...]` | `inbox.add`: a calendar entry |
| `atrium inbox add json <file \| ->` | `inbox.add` with anything it takes (an email source, guesses, a meeting note) |
| (each `add`: `--source-key <key> --item-title ... --idempotency-key`) | items with the same source key are grouped |
| (each `add`: `--quote "..."`, with `--source-key note:<id>`) | the passage of the meeting note's summary the item comes from, shown with it |
| `atrium inbox complete <id> [--set field=value ... \| --action-file]` | `inbox.complete`: apply an item handed off to you, with the changes asked for; a meeting note you processed, without changes |
| `atrium inbox return <id> --reason "..."` | `inbox.return`: give it back |
| `atrium inbox accept <id> [--action-file]`, `dismiss <id>`, `snooze <id> [--until]` | `inbox.accept`, `inbox.dismiss`, `inbox.snooze` (the user's; need `inbox:review`) |
| `atrium inbox skipped [--days --limit]` | `inbox.skipped`: the Skipped log |
| `atrium suggest ...`, `atrium suggestions list \| get` (hidden) | the `suggestions.*` aliases |
| `atrium search <words> [--project --include-archived --limit]` | `knowledge.search` without filters, as before |
| `atrium kb search <words> [filters] [--limit --format table]` | `knowledge.search` with filters |
| `atrium kb get <document> [--section <heading> --markdown]` | `knowledge.get`: a document by id, Notion URL or page id; `--markdown` prints only the body |
| `atrium kb list [filters] [--offset --limit --format table]` | `knowledge.list`: documents in path order, paged |
| `atrium kb sources [--format table]` | `knowledge.sources`: id, state, documents, last crawl, purpose |
| `atrium kb refresh [--source <id or name> \| --document <document>]` | `knowledge.refresh` |
| (`kb` filters: `--project --source <id or name>… --under <path or document> --where Name=Value… --parent <document> --top-level --kind page\|row --database <id> --include-archived`) | `--source` and `--where` repeat; table `id`s go back into `kb get`, `--under` and `--parent` |
| `atrium kb new --under <source \| document \| database> --title ... [--body \| --body-file -] [--set Name=Value ... --unset Name] [--idempotency-key]` | `knowledge.create` (safe): a page under a source or document, or a row with properties by name |
| `atrium kb append <document> (--body \| --body-file -) [--idempotency-key]` | `knowledge.append` (safe): Markdown at the end of the body |
| `atrium kb body <document> [--markdown]` | `knowledge.body`: the body for editing, `editable` and its `version` |
| `atrium kb edit <document> --expect-title ... [--title --set --unset \| --body-file - --body-version]` | `knowledge.update` (risky: ask the user first) |
| `atrium kb move <document> --under <page source \| document> --expect-title ...` | `knowledge.move` (risky: ask the user first) |
| `atrium kb delete <document> --expect-title ... [--with-children]` | `knowledge.delete` (destructive: ask every time): to Notion's trash |
| `atrium meetings list [--from --to \| --days N --account --project --kind --calendar --text --include-archived --limit]` | `meetings.list` |
| `atrium meetings get <ref>` | `meetings.get` |
| `atrium meetings create --title ... --calendar <ref> (--start <rfc3339> [--end] \| --date [--end-date]) [--timezone --kind --project --attendee --location --body \| --body-file - --idempotency-key]` | `meetings.create` |
| `atrium meetings update <ref> [--title --start --end --date --end-date --kind --project \| --clear-project --location \| --clear-location --attendee \| --clear-attendees]` | `meetings.update` |
| `atrium meetings delete <ref>` | `meetings.delete` |
| `atrium calendars` | `calendar.status`: calendar refs, writability, fields, the projection |
| `atrium events` | `events.stream`, one JSON line per event |
| `atrium ops [filter]` | every operation: id, method, path, scope, effect |
| `atrium ops <id>` | one operation with its parameters and the types it uses |
| `atrium call <id> key=value ... [--body JSON \| --body-file -]` | any operation |
| `atrium spec` | the whole OpenAPI document |

Exit codes: 0 ok, 1 usage or local error, 2 the hub refused (4xx, with
its message on stderr), 3 the hub is unreachable.

## Examples

```sh
# Push every overdue personal task to Friday, in one go
atrium tasks list --account personal --due-before 2026-11-08 \
  | jq -r '.tasks[] | select(.writable) | .ref' \
  | xargs -I{} atrium tasks update {} --due 2026-11-13

# Discover, then call an operation the shortcuts don't cover
atrium ops inbox
atrium ops inbox.snooze
atrium call inbox.snooze id=0b3f... --body '{"until":"2026-11-17T09:00:00+01:00"}'

# This week's meetings, and a new one in the project's Notion calendar
atrium meetings list --days 7 --kind meeting | jq -r '.meetings[] | "\(.start_date) \(.title)"'
atrium meetings create --title "Design review" --calendar notion:work:<calendar> \
  --start 2026-11-12T14:00:00+01:00 --end 2026-11-12T15:00:00+01:00

# Every accepted decision, then one of them whole
atrium kb list --source Decisions --where Status=Accepted --format table
atrium kb list --source Decisions --where Status=Accepted \
  | jq -r '.documents[].id' | head -1 | xargs atrium kb get --markdown

# A long body from a file, safe to retry
atrium tasks create --title "Write the M5 plan" --project atrium \
  --body-file notes.md --idempotency-key m5-plan
```

## Changing it

- A new hub operation needs no CLI change: `atrium call` reaches it. Add a
  shortcut (and an `atrium-client` method) only when it is used often.
- `atrium kb` lives in `apps/cli/src/kb.rs`: a new subcommand is a variant
  of `KbCommand` and an arm in its `run`.
- Keep output as the hub's JSON. Agents pipe it, so the CLI must not
  reformat or summarise it.

## Related

- [Hub](hub.md#operation-catalog): the operation catalog and the OpenAPI document
- [Connecting clients](../clients.md): tokens, MCP registration, the skill
- [Edge app](edge.md): the other user of `atrium-client`
