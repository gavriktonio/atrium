# 0041: Meeting page bodies

Status: Accepted (2026-11-18). Amends [0016](0016-calendars-and-google-projection.md)
and [0017](0017-rich-tasks.md).

## Context
At the weekly catch-up (2026-11-17) the team asked that a message like
"add this to the next meeting" in Discord put the point on the next
meeting's agenda, so topics raised in chat are not lost (TAS-364). The
work Discord bot ([ADR 0040](0040-work-discord-bot.md)) and every other
agent reach meetings through the hub, but `meetings.update` changed only a
calendar entry's title, time, kind, project, attendees and location. The
page body was out of reach, though Notion calendar entries are pages like
tasks, and tasks already read and write theirs (ADR 0017, ADR 0021).

What the work meeting pages look like (TRL Calendar, read-only,
2026-11-18): upcoming meetings are empty or hold a line or two; after a
meeting, the OpenWhispr summary sits under an "AI Summary" heading (h1 or
h2) with Outcome, Choices and Recommendations, Next Steps, Findings and
Open Questions. No page had an Agenda heading yet.

## Decision
- **`meetings.body`** (`GET /v1/meetings/{ref}/body`, `meetings:read`)
  reads a Notion entry's page body, from Notion each time, with the task
  body's code and contract (`markdown`, `editable`, `reason`, `version`,
  `truncated`). `editable` also needs the entry to be `writable`.
- **`meetings.update` takes the body**, as `tasks.update` does: `body`
  (with `body_version`) replaces it when it is editable, `append_body`
  adds to it whatever it holds. It is part of the entry's update
  (`EventPatch::body`), so one outbox entry, `meeting.update` on
  `notion-calendar:<account>`, carries it and the audit log records it,
  under `meetings:write:<account>`.
- **`append_under`** names a heading to add under (new
  `BodyEdit::AppendUnder`): the text goes at the end of that section, after
  its last block and before the next heading of the same or a higher
  level (inside it when it is a toggle heading). The heading matches at
  any level, ignoring case and a trailing colon. A page without it gets a
  `##` heading and the text at the end. A section that already holds the
  text's first block is left as it is, so a retried write, or the same
  point raised twice, does not add it twice. "Add to the next meeting" is
  `append_body: "- <point>", append_under: "Agenda"`: it works on any
  page, needs no read first, and keeps the points in order above the
  summary that comes later.
- **Only Notion entries have a body.** Google events are refused (400)
  for reads and writes: a description is not a page (it can be HTML, and
  is often an invitation's), and mapping one to Markdown and back would
  not be clean. ICS subscribe links are copies, not entries. Occurrences
  of a recurring series are ordinary Notion pages: their bodies work,
  each its own, and the series planner never touches them (ADR 0039).
- **Surfaces:** `atrium meetings body <ref> [--markdown]` and
  `atrium meetings update <ref> --append "..." [--under Agenda]` or
  `--body-file` with `--body-version`; the MCP tool `get_meeting_body`
  and the body fields on `update_meeting`; `meeting_body` in
  `atrium-client`. The skill has an "Adding to a meeting" recipe. The
  Discord bot may `call meetings.body`, and its rules say to add a short
  point under Agenda with who raised it. The app's meeting pane shows a
  Notion entry's page read-only, with a box that adds a point to its
  agenda.

## Consequences
- Agents and the team in Discord can put points on a meeting's agenda,
  and read a meeting's notes and summary, without opening Notion.
- `crates/core` grows additively: `EventPatch::body`,
  `BodyEdit::AppendUnder`, `MeetingBody` and the body fields of
  `UpdateMeetingRequest`. Outbox payloads queued before this read as
  before.
- A plain `append_body` is not checked against what is already there (as
  for tasks), so an outbox retry after Notion accepted it could add it
  twice; `append_under` checks.
- The bot's "Add to meeting" message command, with a menu of upcoming
  meetings, is still to build; it needs nothing more from the hub.
