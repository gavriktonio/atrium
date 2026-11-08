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

- **"What's on today / this week?"** → `today`, or `list_tasks` with a due
  range. `today` already filters to the user's own tasks.
- **Find a task** → `list_tasks` with `text`, `project` or `account`.
- **Add a task the user asked for** → `list_projects` first if you don't know
  the target database, then `create_task`. The user asking is the
  confirmation; don't ask again unless the project or database is genuinely
  ambiguous.
- **A task the user did not ask for** (you noticed a follow-up, a TODO in the
  code, an action item in a document) → `create_suggestion`, never
  `create_task`. The user reviews suggestions in the lifehub app.
- **Change a task** (done, new date, priority) → `update_task` with the task's
  ref from `list_tasks` or `today`.
- **Background on a project** (goals, decisions, links, who's involved) →
  `search_context`.

## Rules

- Tasks are deadlines, not schedules: set `due` only when there is a real
  date. Resolve relative dates ("Friday") against today's date in the user's
  time zone.
- The work Notion account is read-only. Writes there are refused; say so and
  offer a suggestion or a personal task instead.
- A write can come back `queued`: the hub will retry it. Tell the user it is
  queued, not that it failed.
- Put a link back to where the task came from (`source_link`) when there is
  one: a PR, an issue, a document URL.
- Keep titles short and imperative ("Profile the shader cache on the Quest
  build"). Put detail in `body`.
- Don't paste task lists or search results wholesale; summarise what matters
  for the user's question.
