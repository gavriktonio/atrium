# 0020: Archived projects live on the hub, hidden unless asked for

Status: Accepted (2026-11-11). Amends [0018](0018-dashboard-redesign.md).

## Context
ADR 0018 kept every project setting in `prefs.json` on each device,
archiving included. A project archived on the Mac still showed on the
phone, and agents saw it in every list, search and calendar: the hub
did not know about archiving. The owner asked for archived projects to
be shared through the hub, and hidden from the API unless explicitly
asked for.

## Decision

### The hub keeps the flag
- The table `projects_archived` (migration `projects/0001_archived`,
  `apps/hub/src/projects.rs`) holds the archived project ids, with when
  and by whom each was archived. Notion is never changed: archiving only
  hides.
- `projects.update` (`PATCH /v1/projects/{project}`, body
  `{"archived": true|false}`) archives or restores a project. Its effect
  is `local`, so there is no outbox entry. It needs `tasks:write` for
  every account the project lives in (its page's and its databases'),
  read-only accounts included, since nothing is written to them. It
  answers the project as `projects.list` shows it and announces
  `project.changed` (`project`, `account`).
- `ProjectInfo` has `archived`.

### Reads hide archived projects by default
- `projects.list` leaves archived projects and their task databases out.
  `tasks.list`, `meetings.list` and `knowledge.search` leave out their
  tasks, entries and pages. `tasks.today`, `form_options.get` and the
  projects offered to the capture model always leave them out.
- Each list takes `include_archived=true` to bring them back. Naming the
  project (`project=`) counts as asking: its tasks, entries and pages
  are returned. So do the reads by ref or id: `tasks.get`,
  `tasks.review`, `databases.get`.
- MCP: `list_projects`, `list_tasks`, `list_meetings` and
  `search_context` take `include_archived`; the new tool
  `update_project` archives and restores. The CLI has
  `atrium projects [--include-archived]`, `atrium projects archive|restore <id>`,
  and `--include-archived` on `tasks list`, `meetings list` and `search`.
- The Google projection and the hub's own diagnostic commands
  (`atrium-hub tasks today|list`) are not filtered.

### The app
- The Projects view asks for `include_archived=true`, so Settings can
  list archived projects and restore them; the screens hide them as
  before. Every other view gets what the hub returns.
- Archive and Restore are queued writes (`Write::UpdateProject`): shown
  at once, kept while offline, with Undo. `project.changed` refreshes
  every view on every device.
- On start, projects still archived in `prefs.json` are queued for the
  hub (on disk, in the write queue) and only then cleared from the file,
  so a quit or an unreachable hub loses nothing. Aliases, icons, colours and groups
  stay on the device (ADR 0018).

## Consequences
- Archiving a project hides it from every agent too. An agent that is
  asked about an archived project by name still gets it.
- A device updated before the hub sends its local archives to a hub
  without `projects.update`; those writes are refused and set aside in
  the app's queue. Deploy the hub first.
- The rest of the project settings still differ between devices until
  the hub stores them.
