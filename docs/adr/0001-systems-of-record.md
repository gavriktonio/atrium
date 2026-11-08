# 0001: Systems of record

Status: Accepted (2026-11-08)

- **Notion is the source of truth** for tasks, projects and meetings. lifehub
  caches and indexes, but never owns them.
- Projects are Notion pages. Each project page has child databases for its
  tasks and its calendar/meetings. lifehub discovers projects by crawling
  these pages, so adding a project in Notion adds it to lifehub. There are
  up to 3 task databases today, and the design must allow more.
- Assignees are Notion users, resolved per workspace.
- **Meetings flow one way**: OpenWhispr recording → Notion meeting page →
  Google Calendar (a time block). Google Calendar is a projection, not a
  source.
- **Tasks are deadlines only**, shown in lifehub surfaces and not placed on
  the calendar. Meetings are time blocks.
- Calendar target: the personal Google account only.
