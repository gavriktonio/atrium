# Notion structure (as introspected)

Answers [open question 2](open-questions.md). This summary was produced on
2026-11-08 with `notion-dev introspect personal`, using read-only calls only.
Names are generalised and no page content is included. The work workspace
has not been introspected yet: no work integration token was available.

## Personal workspace

The integration can see 12 data sources. They follow two layouts, and both
are in use at the same time.

### 1. A central task database with a projects database

- A hub page holds one large **task database** (about 200 rows, 30
  properties). Its `Project` relation points at a **projects database** on
  the same page, which has 6 rows.
- The task database also has a self-relation (`Depends On` / `Blocking`).
  It uses AI-workflow fields, a separate *do date* next to the *due date*,
  and urgency next to priority.
- One project row is also a page with its own child databases (two lists
  that are not tasks).
- Status is a Notion `status` property with 8 options across the three
  standard groups. Priority is a `select` with emoji-prefixed `P0`–`P3`
  options.
- There is no `people` property, so tasks have no assignee. This is a
  single-user workspace.

### 2. Project pages with their own task database

- Two projects are top-level pages. Each has a sub-page named
  "<project> Task list" that holds a `Tasks` database. The database is not
  directly on the project page.
- The two task databases come from the same template and have an identical
  schema: title, `status` with 5 options, priority as a `select`
  (Low/Mid/High), an `Assign` people property, and two multi/selects.
  **Neither has a date property**, so these tasks have no deadline.
- The same two projects also exist as rows in the projects database
  (layout 1), with the same title.

### Other databases

The other databases are trackers, not tasks or calendars: orders, email
triage, time tracking (three databases, synced from Toggl), finances and
wish lists. Several of them have a date and a status or checkbox, so the
first heuristics took some of them for tasks or calendars. **There are no
meeting or calendar databases in the personal workspace.**

## How consistent is it?

- Task databases created from the same template are consistent. The
  central database differs in every property name except `Status`
  (`Task` vs `Name`, `Due Date` vs none, select options).
- So per-database mapping files are needed, as planned. `notion-dev
  draft-mapping` drafts usable ones for all three task databases. The only
  thing missing is assignees on the central database, which has no people
  property.
- "Project" means two things: a top-level page and a projects-database row.
  Discovery merges a page and a row with the same title. The row is used as
  the project's page, because the central database's relation points at it.
  The project's own task database comes first and is the default target for
  new tasks.

## Consequences for the connector

- Discovery handles both layouts. It finds projects databases through task
  relations, descends into container sub-pages ("Task list", "Meetings"),
  and leaves out databases whose names match ignore keywords (orders,
  email, finance, time tracking, wish lists). All of this is configurable in
  `ClassifyOptions`.
- Status inference trusts the Notion status *group* over words in the
  option name. "Must be done soon" sits in the To-do group, so it maps to
  `todo`, not `done`.
- None of the task databases has a lifehub key property, so idempotent
  creates use the page-body marker. Adding a hidden `lifehub_id` rich-text
  property to each task database would make retries cheaper (one query
  instead of a body scan).
- Still open: where work meetings go, which needs the work workspace, and
  whether the central database should get a people property.
