# 0016: Calendars: read, write and project to Google

Status: Accepted (2026-11-10). Builds on [0007](0007-build-and-deploy.md)
and [0012](0012-connection-layer-and-code-mode.md); amends
[0001](0001-systems-of-record.md) (Google events that live only in Google
become writable). Amended by [0039](0039-shared-calendars.md): the
projection is one connection among many, and two-way connections exist.
Amended by [0041](0041-meeting-bodies.md): Notion entries' page bodies
are read (`meetings.body`) and written through `meetings.update`.

## Context
Meetings and other dated entries live in Notion calendar databases
([ADR 0001](0001-systems-of-record.md)): in the work workspace one shared
`TRL Calendar` tagged by a `Project` multi-select and a `Type` (Meeting,
Holiday, Deadline), plus timelines and diaries with date ranges
([Notion structure](../notion-structure.md)). The personal workspace has
no calendar database; personal appointments are in Google Calendar.
Discovery already classifies calendar databases, but nothing reads them.

The user wants calendar entries in the Atrium apps, Notion's entries in
their personal Google Calendar, and to create, edit and delete entries
from Atrium: in the app, and through agents, which already turn the
user's words into CLI or MCP calls.

Google offers two ways in for a server. OAuth acts as the user and is the
only way to send invitations from a personal Gmail account, but needs a
consent screen and a browser flow. A service account needs neither: the
user shares calendars with its address and the hub signs its own
short-lived tokens. It cannot invite attendees on a personal account. The
user does not need invitations.

## Decision

### Where entries live
- **Project meetings live in Notion** calendar databases; Notion stays
  their source of truth. **Personal appointments live in Google**, in the
  calendars the user lists under `show`. Atrium reads both into one
  meeting cache and writes each back to where it lives.
- **The work Notion account becomes writable** (`writable: true` in the
  hub config), so TRL Calendar can take writes. Tokens still need a write
  scope per account.
- Creating an entry names its calendar, the way creating a task names its
  database. Atrium offers every calendar it can write: mapped Notion
  calendars in writable accounts, and shown Google calendars marked
  `writable: true`.

### Reading
- Calendar databases get a mapping file like task databases, marked
  `entity: events`, with the fields `title`, `when` (a date or range),
  `end` (an optional separate end date), `kind` (`meeting`, `time_off`,
  `deadline`, `other`), `project`, `attendees` and `location`, and a
  `timezone`. `notion draft-mapping` drafts one when discovery classifies
  the data source as a calendar.
- The hub syncs them into a **meeting cache** next to the task cache, by
  `last_edited_time` with an hourly full pass. Rows without a date are not
  calendar entries and are dropped.
- **Shown Google calendars** are read every five minutes (two weeks back
  to four months ahead, recurring events expanded).

### Writing
- New operations: `meetings.create`, `meetings.update` (changed fields
  only; the last write wins) and `meetings.delete`.
- **Every write goes through the outbox and the audit log**: Notion
  writes as `notion-calendar:<account>` (`meeting.create`, `.update`,
  `.delete`; `notion:<account>` is the task queue), Google writes and the
  projection as `google:<account>`.
- Notion creates reuse the task create's idempotency (an `atrium_id`
  property or a body marker). Google creates use an event id derived from
  the idempotency key, so a retry cannot make a duplicate.
- **Delete** moves a Notion page to the trash (it can be restored in
  Notion) and deletes a Google event. The app asks before deleting.
- **What cannot be edited**: events someone else organised (shown
  read-only; no RSVP), Google calendars shared with the service account
  read-only (the sync reads Google's `accessRole`), and fields mapped to
  properties Notion computes (formulas, rollups). Each meeting says
  whether it is `writable`.
- **Repeating Google events** (amended 2026-11-12): one occurrence can be
  changed or deleted; Google keeps the change as an exception to the
  series. The whole series is not edited from Atrium. Such entries say
  `repeats: true`.
- **No invitations**: attendees are Notion people tags. Google events
  created by Atrium carry no attendees.
- After a Notion write the hub updates the cache and runs the projection
  at once, so Google follows within seconds.

### Time zones
- **Each calendar has a time zone**: a Notion calendar's `timezone` in its
  mapping (default `hub.timezone`, Europe/Amsterdam), a Google calendar
  its own. Notion times are written and read in it, so the work calendar
  stays on Amsterdam time.
- **The API speaks absolute timestamps** (RFC 3339 with an offset), and
  the apps show them in the device's local time. All-day entries are
  dates, the same everywhere.
- Google events created or edited from Atrium get the device's time zone
  when the client sends one, otherwise the calendar's. Projected events
  get their Notion calendar's.

### The projection to Google
- **Notion entries are projected one way into one dedicated Google
  calendar** (`projection.calendar`, e.g. one named "Atrium"), never into
  the primary calendar. Atrium owns every event in it.
- Which entries go there is config: `kinds` (default `meeting`), Notion
  `accounts` (default all) and a window (`past_days`, `future_days`).
- A planner compares what should be in Google with what was projected (a
  `projection` table with a hash of each event body) and only queues
  changes; the idempotency key includes the hash. Google event ids are
  derived from the Notion entry's ref, so retries never duplicate.
- A periodic check re-sends owned events that are missing or were edited
  in Google, and deletes owned events whose source is gone. **Edits in
  Google are overwritten**: projected entries are edited in Atrium or
  Notion. Two-way sync can come later.
- Entries that move into the past stop being managed and stay. A pass
  that would delete more than half of the projected events (and more
  than ten) is refused and logged.

### Natural language is the agents' job
- Agents turn the user's words into fields themselves and call
  `meetings.create` through the CLI (`atrium meetings create --title …
  --start …`) or MCP (`create_meeting`). Like tasks, they create meetings
  the user asked for in the conversation. The hub and the CLI take plain
  fields only.
- The app's Calendar view has a New entry form with plain fields.

### Auth, access and the API
- **A Google service account per Google account**: its JSON key comes
  from the env var named by `credentials_env` (raw JSON or base64), and
  the hub signs RS256 JWTs with it (`aws-lc-rs`, already in the build).
  The user shares the projection calendar and writable shown calendars
  with "Make changes to events", read-only ones with "See all event
  details".
- **Calendar items are `meetings`** (reserved by ADR 0012): `list`, `get`,
  `create`, `update` and `delete`, plus `calendar.status` (each
  calendar's sync state, writability and the projection). Refs are
  `<connector>:<account>:<calendar>:<id>` like task refs.
- New scopes **`meetings:read[:<account>]`** and
  **`meetings:write[:<account>]`**, where the account is a Notion or
  Google account id. `atrium-hub token grant` adds scopes to existing
  tokens. `meetings.changed` goes only to tokens that may read that
  account, so older app builds never receive an event they do not know.
- Surfaces: a Schedule on Today, and a Calendar view (agenda, New entry,
  edit and delete) in the Atrium app; `atrium meetings` and `atrium calendars` in the
  CLI; MCP tools `list_meetings`, `list_calendars`, `create_meeting`,
  `update_meeting` and `delete_meeting`.

## Consequences
- A new connector crate, `connectors/google` (`atrium-google`): service
  account auth, a small Calendar v3 client, and the mapping between Google
  and canonical events.
- The Notion connector gains an event mapper that reads and writes, and
  calendar mappings must be written and reviewed on the hub before
  anything shows up.
- `crates/core` grows additively: `Event` fields and `EventKind`, mapping
  fields, the `google` config section, meeting API types and the event.
- Making the work account writable also lets tokens with
  `tasks:write:work` write work tasks.
- Invitations, RSVP, editing a whole series and two-way sync with Google
  stay out. Invitations would need OAuth as the user (a later ADR).
- The service account key is one more secret on the VPS; it can only
  touch the calendars the user shared with it.
