---
name: lifehub
description: Use the lifehub MCP tools for the user's own tasks, deadlines, projects and project context. Trigger when the user mentions a task or to-do, a deadline, "what's on today", adding or updating something in Notion, a project's status or notes, or asks you to remember to do something later.
---

# lifehub

lifehub is the user's personal hub. Notion is where tasks and projects live;
lifehub caches them, writes to Notion through an audited outbox, and searches
project pages. Use its MCP tools (server `lifehub`) instead of guessing or
asking the user to look things up.

## When to use which tool

- **"What's on today / this week?"** → `today`, or `list_tasks` with
  `due_on_or_before` (and `assignee: "me"`). `today` already filters to the
  user's own tasks and also returns today's date and time zone.
- **Find a task** → `list_tasks` with `text`, `project` or `account`.
- **Add a task the user asked for** → `list_projects` first if you don't know
  the target, then `create_task` with `database` (a writable database's
  `ref`) or `project` (its default database). The user asking is the
  confirmation; don't ask again unless the project or database is genuinely
  ambiguous.
- **A task the user did not ask for** (you noticed a follow-up, a TODO in the
  code, an action item in a document) → `create_suggestion`, never
  `create_task`. The user reviews suggestions in the lifehub app.
- **Change a task** (done, new date, priority) → `update_task` with the task's
  `ref` from `list_tasks` or `today`, passed unchanged. `clear_due: true`
  removes a due date.
- **Background on a project** (goals, decisions, links, who's involved) →
  `search_context`.

## Rules

- Tasks are deadlines, not schedules: set `due` only when there is a real
  date. Dates are `YYYY-MM-DD`; resolve relative dates ("Friday") against the
  date and time zone `today` returns.
- Some accounts are read-only in the hub's config; `list_projects` marks
  their databases `writable: false`. Writes there are refused: say so and
  offer a suggestion or a task in a writable database instead.
- A write can come back `queued`: the hub will retry it. Tell the user it is
  queued, not that it failed. When retrying a call yourself, reuse its
  `idempotency_key` so nothing is written twice.
- Put a link back to where the task came from (`source_link`) when there is
  one: a PR, an issue, a document URL.
- Keep titles short and imperative ("Profile the shader cache on the Quest
  build"). Put detail in `body`.
- Don't paste task lists or search results wholesale; summarise what matters
  for the user's question.
