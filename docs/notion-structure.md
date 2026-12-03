# Notion structure (as introspected)

Answers [open question 2](open-questions.md). This summary was produced on
2026-11-08 with `notion-dev introspect <account>`, using read-only calls
only. Names are generalised, except the two work projects named in the
roadmap context (XR-IT, VOPUS) and PixEngine, and no page content is
included. The Pix workspace was added on 2026-12-03.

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
  "`<project> Task list`" that holds a `Tasks` database. The database is not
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
wish lists. **There are no meeting or calendar databases in the personal
workspace.**

## Work workspace

The integration can see 12 data sources under three top-level pages:
`XR-IT HOME`, `VOPUS HOME` and an `XR-IT DVP Home` for a use case. There
is no projects database. Each project is simply the top-level page, and
its databases sit **anywhere below it**: on sub-pages ("Research
Diaries", "Archive"), and inside toggles and columns.

- **Task databases (3 live):**
  - XR-IT has two: a development-planning database (about 275 rows, 19
    properties) and a small, currently empty `TODOs` database on a UX
    sub-page.
  - VOPUS has a development-planning database (about 170 rows, 14
    properties).
  - The two planning databases come from the same template (epics,
    dependencies, start/due dates, type, tags). They differ in status
    options, emoji priority options on VOPUS, and an XR-IT-only `Area`
    select (a feature area, not a project). VOPUS's people property name
    has a typo (`Assgined to`).
  - All task databases have a `people` assignee, `status`, `select`
    priority and a `Due Date`.
- **Archived boards:** two older task boards (Unity, Unreal) sit on an
  `Archive` sub-page. Discovery leaves them out.
- **Calendars (4):**
  - **TRL Calendar** lives under VOPUS. It has a `Project` multi-select
    (XR-IT | VOPUS), a `Type` (Meeting | Holiday | Deadline), people and a
    date range. **This is where work meetings go, for both projects.**
  - A VOPUS high-level timeline and VOPUS research diaries, both with date
    ranges.
  - A one-off people schedule under the DVP use case.
- **Other:** credentials, rendering tracking and asset requirements.

## Pix workspace (`pixengine`)

A shared game-engine workspace: Atrium's integration sees everything under
its one top-level page, `Home`, which holds a `Databases` sub-page and a
few art reference pages.

- **Tasks** (on `Databases`) is the one task database: `Task name`, a
  `Status` with Opened / In progress / Done groups, an emoji `Priority`,
  `Due`, `Assignee`, sub-tasks (`Parent-task` / `Sub-tasks`), dependencies
  (`Blocked By` / `Is Blocking`) and `Size` (added for Atrium). Its
  `Project` select (Engine, PixelPlanet, Editor) is an area, not an Atrium
  project: it stays a property, pinned in the mapping so the app always
  shows it. Key prefix `PIX`.
- **Epics** and **Sprints** relate to the tasks. Epics looks like a task
  database to discovery but has no mapping, so Atrium ignores it.
- **Pix Calendar** (`Home › Pix Calendar`, made for Atrium) holds
  `Pix Meetings`, the calendar (same columns as TRL Calendar),
  `Pix automated meetings`, its recurring series, and the
  `Pix Calendar connections` database, which sends it to people's Google
  calendars or as subscribe links
  ([shared calendars](deploy.md#shared-calendars)).
- The top page is called `Home`, so `project_names` in the hub config
  names the project **PixEngine** (`pixengine`).
- Only one member is in Notion's user list; the owner of this hub is a
  guest, found through the tasks assigned to them.

## How consistent is it?

- Databases created from the same template are consistent. That covers the
  personal per-project task lists and the two work planning databases.
  Across templates, every property name except `Status` and `Priority` can
  differ (`Task` vs `Name`; `Due Date` vs none; `Assign` / `Assigned to` /
  `Assgined to`). So per-database mapping files are needed, as planned.
  `notion-dev draft-mapping` drafts usable ones for all six task
  databases.
- "Project" means two things: a top-level page (both workspaces) and a
  projects-database row (personal only). Discovery treats the **top-most
  page above a database** as its project. A projects-database row is also
  a project, and a page and a row with the same title are merged. The row
  is used as the project's page, because task relations point at it.
- Meetings: in the work workspace they go to one calendar shared by both
  projects, tagged by a `Project` multi-select. They don't go to separate
  per-project calendars. This also answers open question 3.

## Consequences for the connector

- Discovery climbs from each data source through blocks and sub-pages to
  the top page. It finds projects databases through task relations, leaves
  out archive pages and trackers (orders, email, finance, time tracking,
  wish lists), and trusts Notion status groups over option-name words. All
  of this is configurable in `ClassifyOptions`.
- Follow-up: attach a shared calendar to every project named in its
  `Project` select or multi-select. Today, TRL Calendar is attached only to
  VOPUS, the page it lives under.
- None of the task databases has an Atrium key property, so idempotent
  creates use the page-body marker. Adding a hidden `atrium_id` rich-text
  property to each task database would make retries cheaper.
- The people directory needs each person's Notion user id per workspace.
  The work task databases have real assignees.

## Related

- [Notion connector](components/notion.md): discovery, mappings and sync
- [ADR 0001](adr/0001-systems-of-record.md): Notion as the source of truth
