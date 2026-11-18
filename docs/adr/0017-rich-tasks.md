# 0017: Rich tasks: source statuses, page bodies and every property

Status: Accepted (2026-11-10). Builds on [0001](0001-systems-of-record.md) and [0012](0012-connection-layer-and-code-mode.md).
Amended by [0021](0021-rich-page-bodies.md): the body dialect holds
toggles, callouts, tables, equations, media by URL, underline, colour and
mentions, and the app edits bodies with a block editor. Amended by
[0041](0041-meeting-bodies.md): calendar entries' bodies use the same
code, and an append can go under a heading.

## Context
A task in Atrium had six canonical fields: title, a five-value status,
priority, due date, project and assignees. Everything else in Notion was
out of reach:

- **Statuses.** The personal task database has 8 status options and the
  work databases have their own (`In review`, `Waiting for feedback`, ...).
  Atrium mapped each to `todo`, `in_progress`, `blocked`, `done` or
  `cancelled`, showed only that, and could only write the first option
  mapped to a canonical value. Moving a task to `In review` meant opening
  Notion.
- **Body.** The page body (notes, checklists, links) could be written once,
  as plain paragraphs, when a task was created, and never read or changed.
- **Other properties.** Tags, estimates, sprints, epics, areas and
  dependencies were only visible when listed as `passthrough` in the
  mapping, and could never be written.

## Decision
- **Statuses.** The canonical `status` stays, because filters, reviews and
  "open or done" depend on it. Tasks also carry `status_option`, the
  source's own name for the status. Each database lists its `statuses`
  (name, Notion group, colour, the canonical status it reads as) in
  `projects.list`. Writes take `status_option` (any option, matched
  ignoring case) instead of `status`; giving both is refused.
- **Other properties.** Every property no canonical field is mapped to is
  read into `Task::properties` as a simple JSON value: text, number, bool,
  option names, a date or `{start, end}`, person ids (as for assignees)
  and page ids. `tasks.get` and write results return them; lists leave
  them out, so agent context stays small. The new `databases.get`
  describes each property: type, the field it fills, writability and
  options. `properties` in `tasks.create` and `tasks.update` writes them
  by name. Values round-trip, select values must name an existing option
  (a typo never adds one), and mapped properties are set through their
  field. Computed properties (formula, rollup, created time, unique id)
  and files are read-only. The Atrium key property is hidden.
- **Body.** `tasks.body` reads the page body as Markdown, from Notion each
  time; bodies are not cached. `tasks.update` takes `body`, which replaces
  the body, and `append_body`, which adds to its end.
  - The Markdown is a small strict dialect (`connectors/notion/src/body.rs`)
    that reads back exactly as written: paragraphs, headings 1–3, bulleted,
    numbered and to-do lists nested up to three levels, quotes, code,
    dividers, and bold, italic, strikethrough, inline code and links.
  - A body made only of those blocks is `editable`. Anything else
    (images, tables, toggles, callouts, sub-pages, databases, columns)
    makes it read-only, with a `reason`. It is then rendered by the
    knowledge-base renderer for reading, and `append_body` still works.
    A lossy rewrite would destroy content Atrium cannot show, so it never
    does one.
  - A replace compares old and new block by block. Unchanged blocks are
    kept with their ids, comments, colours and mentions. A changed block of
    the same type is updated in place, and the rest are deleted and
    inserted. Empty spacing paragraphs and the key marker are never
    touched. API version 2025-09-03 can only insert after a block, so new
    blocks at the very top rewrite the body.
  - `body_version` (from `tasks.body`) guards against lost updates. At
    send time the connector refuses with a conflict unless the body is
    still at that version or already as asked. The second case lets a
    retry after a partial write succeed.
  - Creating a task now parses its Markdown body the same way, so a
    capture's `>` quote becomes a quote block.
- **Where the hub learns a database's fields.** Each sync pass stores the
  database's statuses and property descriptions with its sync state
  (`tasks/0004_fields`), so `projects.list` and write checks work without
  asking Notion. Until the first pass they are unknown: the hub then
  skips its checks, and the connector checks when it writes.
- The app's task pane shows the database's statuses, every property with
  an editor for its type, and the body as Markdown to edit or read.

## Consequences
- More of Notion is usable without leaving Atrium, for people and agents
  alike, without making the canonical model per-database.
- Editing a changed block rewrites its text from Markdown, so underline,
  colours and mentions are lost in that block only.
- A body replace is several Notion requests. A partial failure is
  retried, and then refused as a conflict only if someone else edited the
  body in between.
- Reading a body costs Notion requests (one per nested list) and fails
  while Notion is unreachable. The app shows the cached task and says so.
- `passthrough` in mappings is now only needed for `extra` (raw values).
  Every unmapped property is in `properties` anyway.
- New operations: `tasks.body`, `databases.get`. MCP gets `get_task_body`
  and `get_database`; the CLI gets `atrium tasks body`,
  `atrium database`, and `--status-option`, `--set`/`--unset`,
  `--body`/`--body-file` and `--append` on `tasks update`.
