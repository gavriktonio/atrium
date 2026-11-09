---
name: atrium
description: Use Atrium (the `atrium` CLI, or the Atrium MCP tools) for the user's own tasks, deadlines, projects and project context. Trigger when the user mentions a task or to-do, a deadline, "what's on today", adding or updating something in Notion, a project's status or notes, or asks you to remember to do something later.
---

# Atrium

Atrium is the user's personal hub. Notion is where tasks and projects live;
Atrium caches them, writes to Notion through an audited outbox, and searches
project pages. Use it instead of guessing or asking the user to look things
up.

## CLI or MCP

- **You can run shell commands** → use the `atrium` CLI. It prints the
  hub's JSON, so you can filter with `jq` and chain calls: one pipeline
  instead of one tool call per task. Check it works with `atrium today`
  (it needs `ATRIUM_TOKEN`; if that is unset, use the MCP tools).
- **No shell**, or a single quick lookup → the MCP tools (server `atrium`)
  are fine. Each one names its operation in `_meta` (`atrium/operation`).
- Both go through the same hub, with the same token, scopes and rules.

### Finding what the hub can do
- `atrium ops` lists every operation (id, method, path, scope, effect).
- `atrium ops <id>` shows one with its parameters and JSON types. Read it
  before calling an operation you have not used.
- `atrium call <id> key=value ... [--body '<json>']` calls any operation
  by id. Path parameters are filled from the `key=value` pairs, the rest
  become the query.

### Shortcuts
```sh
atrium today                                  # tasks.today: also today's date and time zone
atrium tasks list --project <id> --due-before 2026-11-30 --assignee me
atrium tasks get <ref>
atrium projects                               # database refs, writable, people
atrium tasks create --title "..." --project <id> [--due YYYY-MM-DD --priority high --body-file -]
atrium tasks update <ref> --status done       # or --due ..., --clear-due
atrium suggest --title "..." --body "why"     # a task the user did NOT ask for
atrium search <words> [--project <id>]        # project background
```

Exit codes: 2 means the hub refused (the message is on stderr), 3 that it
is unreachable.

## When to use which operation

| The user... | CLI | MCP tool |
|---|---|---|
| asks what's on today or this week | `atrium today`, `atrium tasks list --due-before ...` | `today`, `list_tasks` |
| wants to find a task | `atrium tasks list --text ...` | `list_tasks` |
| asks you to add a task | `atrium projects` if the target is unclear, then `atrium tasks create` | `list_projects`, `create_task` |
| asks you to change a task | `atrium tasks update <ref>` | `update_task` |
| didn't ask, but you noticed a follow-up, a TODO or an action item | `atrium suggest` | `create_suggestion` |
| wants background on a project | `atrium search` | `search_context` |

- The user asking for a task is the confirmation. Don't ask again unless the
  project or database is genuinely ambiguous.
- Never turn something the user did not ask for into a task. Make it a
  suggestion; the user reviews suggestions in the Atrium app.

## Rules

- Tasks are deadlines, not schedules: set `due` only when there is a real
  date. Dates are `YYYY-MM-DD`; resolve relative dates ("Friday") against the
  date and time zone `today` returns.
- Pass task refs (`<connector>:<account>:<database>:<id>`) and database refs
  back unchanged.
- Some accounts are read-only in the hub's config: `atrium projects` /
  `list_projects` mark their databases `writable: false`, and tasks carry
  `writable`. Writes there are refused: say so and offer a suggestion or a
  task in a writable database instead.
- A write can come back `queued`: the hub will retry it. Tell the user it is
  queued, not that it failed. When retrying a call yourself, reuse its
  `idempotency_key` (`--idempotency-key`) so nothing is written twice.
- Put a link back to where the task came from (`source_link`) when there is
  one: a PR, an issue, a document URL.
- Keep titles short and imperative ("Profile the shader cache on the Quest
  build"). Put detail in `body`.
- Don't paste task lists or search results wholesale; summarise what matters
  for the user's question.
