# 0001: Systems of record

Status: Accepted (2026-11-08). Amended by [0016](0016-calendars-and-google-projection.md):
Google events that live only in Google (personal appointments) are written
there; Notion entries are still projected one way.

- **Notion is the source of truth** for tasks, projects and meetings. Atrium
  caches and indexes, but never owns them.
- Projects are Notion pages. Each project page has child databases for its
  tasks and its calendar/meetings. Atrium discovers projects by crawling
  these pages, so adding a project in Notion adds it to Atrium. There are
  up to 3 task databases today, and the design must allow more.
- Assignees are Notion users, resolved per workspace.
- **Meetings flow one way**: OpenWhispr recording → Notion meeting page →
  Google Calendar (a time block). Google Calendar is a projection, not a
  source.
- **Tasks are deadlines only**, shown in Atrium surfaces and not placed on
  the calendar. Meetings are time blocks.
- Calendar target: the personal Google account only.
