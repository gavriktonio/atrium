---
name: atrium
description: Use the `atrium` CLI for the user's own tasks, deadlines, projects and project context (Atrium, their personal hub over Notion). Trigger when the user mentions a task or to-do, a deadline, "what's on today", adding or updating something in Notion, a project's status or notes, or asks you to remember to do something later.
---

# Atrium

Atrium is the user's personal hub. Notion is where tasks and projects live,
across a `personal` and a `work` account. Atrium caches them, writes to
Notion through an audited outbox, and searches project pages. Reach it with
the `atrium` command in the shell; don't guess, and don't ask the user to
look things up.

`atrium` prints the hub's JSON on stdout, so filter it with `jq` and chain
calls in one pipeline rather than running one command per task. It finds
its token by itself (env var, keychain or file); don't print or echo it.

## Running it

- It talks to the hub over the network (`http://hermes-live:7410`, on the
  tailnet). If your shell runs in a sandbox without network access (Codex
  does by default), run `atrium` outside the sandbox: request escalated
  permissions for it. The user can allow commands starting with `atrium`
  for good.
- If `atrium` is not on PATH, run the copy next to this skill:
  `scripts/atrium` in the skill's folder (Hermes installs it there).
- Exit codes: 0 ok, 1 bad usage or no token, 2 the hub refused (the reason
  is on stderr, e.g. a read-only account or a missing scope), 3 the hub is
  unreachable (sandbox, tailnet down).

## Commands

```sh
atrium today                                   # due today or overdue, plus today's date and time zone
atrium tasks list --project <id> --due-before 2026-11-30 --assignee me [--account work --text ... --include-done --limit N]
atrium tasks get <ref>
atrium projects                                # projects, database refs (writable or not), people
atrium tasks create --title "..." (--project <id> | --database <ref>) [--due YYYY-MM-DD --priority high --assignee <person> --body "..." | --body-file - --source-link URL --idempotency-key K]
atrium tasks update <ref> [--status done --priority low --due YYYY-MM-DD | --clear-due --title "..."]
atrium suggest --title "..." --body "why" [--project <id>]   # a task the user did NOT ask for
atrium search <words> [--project <id>]         # background from project pages
```

Everything else the hub can do:

- `atrium ops` lists every operation (id, method, path, scope, effect).
- `atrium ops <id>` shows one with its parameters and JSON types. Read it
  before calling an operation you have not used.
- `atrium call <id> key=value ... [--body '<json>' | --body-file -]` calls
  any operation. `key=value` fills path parameters first, the rest go into
  the query.

Example, many changes in one go:

```sh
atrium tasks list --account personal --due-before "$(date +%F)" \
  | jq -r '.tasks[] | select(.writable) | .ref' \
  | xargs -I{} atrium tasks update {} --due 2026-11-13
```

## What to do when

| The user... | Do |
|---|---|
| asks what's on today or this week | `atrium today`, or `atrium tasks list --due-before ... --assignee me` |
| wants to find a task | `atrium tasks list --text ...` (add `--project`/`--account`) |
| asks you to add a task | `atrium projects` if the target is unclear, then `atrium tasks create` |
| asks you to change or finish a task | `atrium tasks update <ref>` |
| didn't ask, but you noticed a follow-up, a TODO or an action item | `atrium suggest` |
| wants background on a project | `atrium search` |

- The user asking for a task is the confirmation. Don't ask again unless the
  project or database is genuinely ambiguous.
- Never turn something the user did not ask for into a task. Make it a
  suggestion; the user reviews suggestions in the Atrium app.

## Rules

- Tasks are deadlines, not schedules: set `--due` only when there is a real
  date. Dates are `YYYY-MM-DD`; resolve relative dates ("Friday") against the
  `date` and `timezone` that `atrium today` returns.
- Pass task refs (`<connector>:<account>:<database>:<id>`) and database refs
  back unchanged.
- Some databases are read-only: `atrium projects` marks them
  `writable: false`, and tasks carry `writable`. Writes there are refused
  (exit 2): say so and offer a suggestion or a writable database instead.
- A write can answer `"status": "queued"`: the hub will retry it. Tell the
  user it is queued, not that it failed. When you retry a write yourself,
  pass the same `--idempotency-key` so nothing is written twice.
- Pass `--source-link` when the task came from somewhere: a PR, an issue,
  a document URL.
- Keep titles short and imperative ("Profile the shader cache on the Quest
  build"). Put detail in `--body`.
- Don't paste task lists or search results wholesale; summarise what matters
  for the user's question.
- If `atrium` is not installed but an `atrium` MCP server is connected, its
  tools do the same (`today`, `list_tasks`, `create_task`, ...).
