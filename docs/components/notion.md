# Notion connector

Notion is the source of truth for tasks, projects and meetings
([ADR 0001](../adr/0001-systems-of-record.md)). The connector reads and
writes it through a thin typed client for API `2025-09-03`, discovers
projects and their databases, and maps each task database (and each
calendar database, `entity: events`) to the canonical model with a YAML
mapping.

## At a glance

| | |
|---|---|
| Code | [`connectors/notion`](../../connectors/notion/) ([module reference](../../connectors/notion/README.md)) |
| Track | B (M1) |
| Decisions | [0001](../adr/0001-systems-of-record.md) systems of record, [0017](../adr/0017-rich-tasks.md) rich tasks, [0037](../adr/0037-every-task-has-a-status.md) every task has a status |
| Accounts | `personal`, `work` and `pixengine` (the Pix workspace), one integration token each (`token_env`) |
| Status | Discovery, mapping engine, sync and idempotent writes done; AI mapping wizard open |
| Real workspace layout | [Notion structure](../notion-structure.md) |

## How it fits together

```mermaid
flowchart LR
  subgraph notion["Notion workspace"]
    page["top-level project page"] --> sub["sub-pages, toggles, columns"]
    sub --> ds["data sources<br/>(tasks, calendar, projects, other)"]
  end
  client["client.rs<br/>~3 req/s, retries, pagination"]
  disc["discovery.rs<br/>project = top-most page above a database"]
  map["engine.rs: TaskMapper<br/>config/mappings/*.yaml"]
  conn["connector.rs: NotionConnector<br/>TaskSource, TaskSink, ProjectDiscovery"]
  hub["hub: registry, sync, outbox"]
  ds <--> client
  client --> disc --> conn
  client --> map --> conn
  conn <--> hub
```

- **Discovery** climbs from each data source through blocks and sub-pages
  to the top page, which becomes the project. A row of a projects database
  is a project too, merged with a page of the same title. Archive pages and
  trackers are left out ([details](../notion-structure.md#consequences-for-the-connector)).
- **Project names.** A project takes its page's title, and its id is a
  slug of it. `project_names` on an account (`<page id>: <name>`) gives a
  project another name in Atrium, and so another id, without renaming the
  page; the Pix workspace's top page is called Home, so its project is
  named PixEngine this way. Set it before the project is first used: state
  the hub keeps by project id (its repository, archived) does not follow a
  later rename.
- **Mappings** are per data source, because property names differ across
  templates (`Task` vs `Name`, `Assign` vs `Assgined to`). Value maps work
  in both directions, so `priority: high` writes `P1` back. The format is
  in [Architecture](../architecture.md#property-mapping), an example in
  [`config/mappings/example.yaml`](../../config/mappings/example.yaml).
- **Statuses and other properties.** A task keeps its status option's
  own name (`status_option`) next to the canonical status, and every
  property no field is mapped to in `properties`, as a simple value that
  can be written back by name (`engine/props.rs`). `statuses()` and
  `properties_info()` describe them for `projects.list` and
  `databases.get` ([ADR 0017](../adr/0017-rich-tasks.md)). The app shows
  the properties a task has a value for; those listed in the mapping's
  `pinned` show on every task, empty or not. Where the
  status is mapped and writable (`writes_status`), a new page needs one:
  `draft_properties` refuses a draft without `status` or `status_option`
  rather than leave it to Notion's default
  ([ADR 0037](../adr/0037-every-task-has-a-status.md)).
- **Sizes and sub-items.** The optional `size`, `parent` and `subtasks`
  fields map a size select and both sides of the database's own relation
  (Notion's sub-items, `Parent item` / `Sub-items`); a relation to another
  data source is refused. Subtasks read in the relation's order, and
  writing `subtasks` in another order reorders them. That Notion keeps
  the order written is assumed, not verified
  ([ADR 0022](../adr/0022-task-sizes-and-subtasks.md)). `draft-mapping`
  adds the three lines when a database has them.
- Empty property updates without a body edit are refused rather than reported as sent.
  Parent and size clears retain their explicit null through the audited outbox.
- **Dependencies.** The optional `blocked_by` and `blocking` fields map
  both sides of the database's own dependency relation (`Blocked by` /
  `Blocking`, or `Depends on` / `Precursor to`); a relation to another
  data source is refused. Writes set `blocked_by` only; Notion keeps the
  other side ([ADR 0028](../adr/0028-task-dependencies.md)); a new task
  can also set `blocking`, the tasks that wait for it
  ([ADR 0032](../adr/0032-blocked-tasks-in-the-app.md)).
  `draft-mapping` proposes them from those names.
- **Waiting on.** The optional `waiting_on` field names a text property
  for what a task waits for that is not a task (`Waiting On`). It stays
  among the task's properties, read and written by name; the database's
  property list marks it `field: waiting_on` so the app shows it with the
  blockers ([ADR 0032](../adr/0032-blocked-tasks-in-the-app.md)).
  `draft-mapping` proposes it from `Waiting on` or `Waiting for`.
- **Bodies** are read and written as Markdown (`body.rs`); see
  [Page bodies](#page-bodies).
- **Calendars** get `entity: events` mappings with `when`, `kind`,
  `attendees`, `location` and a `timezone`; `EventMapper`
  (`engine/events.rs`) reads and writes them ([calendars](calendar.md#notion-calendars)).
- **Sync** reads by `last_edited_time` with an overlap window. A cursor
  cannot see pages that vanish, so `reconcile` diffs a full pass against
  the ids the hub already has.

## Page bodies

A task's body is editable when every block is one the dialect can hold
([ADR 0021](../adr/0021-rich-page-bodies.md)): paragraphs, headings 1–3,
toggle headings, bulleted, numbered and to-do lists, toggles and callouts
(each with blocks inside, nested up to three levels), quotes, code,
equations, dividers, tables, a table of contents, bookmarks, embeds, and
images, videos, audio, PDFs and files by URL. Text keeps bold, italic,
strikethrough, underline, colour, code, links, inline equations and page,
person and date mentions. Otherwise (an uploaded file, a sub-page, a
database, columns, a synced block, a callout with a custom icon) it is
read-only, with a `reason`, and rendered by `content.rs` for reading.
Appending works on any body.

The dialect is Notion-flavored Markdown, so it reads back exactly as
written:

```markdown
## Plan

<callout icon="💡">
Ask <mention url="user://0123456789abcdef0123456789abcdef">@Ana</mention> by <date start="2026-11-20" />.
</callout>

<toggle>
Details

- [ ] Book the room
- [x] Send the <u>agenda</u>
</toggle>

| Who | What |
| --- | --- |
| Ana | <span color="red">Budget</span> |

$$
E = mc^2
$$

![Floor plan](https://example.com/plan.png)

<bookmark source="https://example.com">The venue</bookmark>
```

```mermaid
flowchart LR
  read["blocks"] --> nodes["nodes<br/>(normalised)"]
  md["new Markdown"] --> parsed["nodes"]
  nodes & parsed --> plan["plan: keep, update in place,<br/>delete, insert after"]
  plan --> notion["PATCH/DELETE /v1/blocks,<br/>PATCH /v1/blocks/{page}/children"]
```

- A replace compares old and new top-level blocks. Unchanged ones are
  kept as they are, with ids, comments and colours. A changed block of
  the same type and children is updated in place (its own colour is
  kept); the rest are deleted and inserted, a table with its rows.
- Empty spacing paragraphs and the `atrium-key:` marker are hidden and
  never touched.
- Notion can only insert after a block, so new blocks at the very top,
  before unchanged ones, rewrite the body.
- With a base version, a replace is refused (`Error::Conflict`) unless the
  body is still at that version or already as asked. A retry after a
  partial write therefore finishes it.
- New pages parse their Markdown body the same way.

## Idempotent creates

The outbox may retry a `create_task`, and Notion has no idempotency key of
its own. The connector stores the key in an `atrium_id` rich-text property
when the data source has one, otherwise as an `atrium-key: <key>` marker
paragraph at the end of the page. A create that may have reached Notion is
never repeated blindly: it ends in `NeedsReconciliation` until the page is
found or an operator settles it. The full rules are in the
[connector README](../../connectors/notion/README.md#idempotent-creates).

## Commands

```sh
cargo run -p atrium-notion --bin notion-dev -- introspect personal       # read-only
cargo run -p atrium-notion --bin notion-dev -- draft-mapping <data_source_id> --account personal
atrium-hub notion draft-mapping work <calendar_data_source_id>          # calendars get an events mapping
atrium-hub notion discover personal                                      # on the hub
```

## Related

- [Notion structure](../notion-structure.md): what the two workspaces look like
- [Hub](hub.md): where the connector's reads and writes run
- [Open questions](../open-questions.md): meetings and the shared work calendar
