# Calendars and meetings

Atrium reads every calendar the user cares about into one meeting cache,
writes entries back to where they live, and keeps a copy of the Notion
entries in a Google calendar ([ADR 0016](../adr/0016-calendars-and-google-projection.md)).
Project meetings live in Notion calendar databases, personal appointments
in Google Calendar. The apps show both: a Schedule on Today and a Calendar
view where entries can be created, changed and deleted.

## At a glance

| | |
|---|---|
| Code | [`connectors/google`](../../connectors/google/) (`atrium-google`), [`connectors/notion/src/engine/events.rs`](../../connectors/notion/src/engine/events.rs), [`apps/hub/src/calendar.rs`](../../apps/hub/src/calendar.rs), [`apps/hub/src/meetings.rs`](../../apps/hub/src/meetings.rs), [`apps/hub/src/service/meetings.rs`](../../apps/hub/src/service/meetings.rs) |
| Track | M5 (meetings) |
| Decisions | [0001](../adr/0001-systems-of-record.md) systems of record, [0016](../adr/0016-calendars-and-google-projection.md) calendars and the Google projection, [0031](../adr/0031-meeting-notes.md) meeting notes, [0036](../adr/0036-process-a-note-again.md) processing a note again |
| Operations | `meetings.list`, `meetings.get`, `meetings.create`, `meetings.update`, `meetings.delete`, `calendar.status` |
| Status | Reads, writes, projection, CLI, MCP, the app's Calendar and the OpenWhispr meeting notes done |

## How it fits together

```mermaid
flowchart LR
  subgraph sources["Where entries live"]
    nc["Notion calendar databases<br/>(TRL Calendar, ...)"]
    gs["Google calendars under `show`<br/>(e.g. your own)"]
  end
  subgraph hub["Hub"]
    sync["calendar.rs: sync<br/>Notion 60 s, Google 5 min"]
    cache[("meeting cache<br/>meetings.rs")]
    svc["service/meetings.rs<br/>scopes, validation"]
    plan["projection planner<br/>(projection table, hashes)"]
    outbox["outbox + audit log<br/>notion-calendar:&lt;acct&gt;, google:&lt;acct&gt;"]
  end
  target["Google projection calendar<br/>(e.g. &quot;Atrium&quot;)"]
  apps["Atrium app, CLI, MCP, agents"]
  nc --> sync
  gs --> sync
  sync --> cache
  apps -- "meetings.*" --> svc
  svc --> cache
  svc --> outbox
  outbox --> nc & gs
  cache --> plan --> outbox
  outbox --> target
```

- **Reads never wait for a source.** The background loop syncs Notion
  calendars like task databases (by `last_edited_time`, a full pass every
  hour) and reads each shown Google calendar whole, from two weeks back to
  four months ahead, recurring events expanded.
- **Writes go where the entry lives.** A Notion entry is written to Notion,
  a Google entry to Google, both through the outbox and the audit log. The
  Notion writes use their own queue (`notion-calendar:<account>`), because
  `notion:<account>` is the task queue.
- **The projection is one way.** Notion entries of the configured kinds are
  copied into one Google calendar that Atrium owns. Edits made there are
  overwritten by the next check.

## Notion calendars

A calendar database needs a mapping file, like a task database, marked
`entity: events` ([example](../../config/mappings/example-calendar.yaml)).
Draft one on the hub and review it:

```sh
atrium-hub notion discover work                      # calendars show as [Calendar]
atrium-hub notion draft-mapping work <data_source_id> > /etc/atrium/mappings/work-calendar.yaml
```

| Field | Property types | Notes |
|---|---|---|
| `title` | title | the title property when absent |
| `when` | date (formula and rollup: read-only) | a date, a date range or datetimes; required |
| `end` | date | only when the end is kept in a separate property |
| `kind` | select, status, multi-select | `values` map options to `meeting`, `time_off`, `deadline`, `other`; without them, names like *Meeting* and *Holiday* are recognised |
| `project` | relation, select, multi-select | options match project names; the project page that holds the calendar is used otherwise |
| `attendees` | people | Notion users, resolved through the people directory |
| `location` | rich text, select, URL | |

- **Time zone:** `timezone:` in the mapping (default `hub.timezone`).
  Times are written as local times in that zone with Notion's `time_zone`,
  so TRL Calendar stays on Amsterdam time whoever writes. Times without an
  offset are read in it.
- An entry without an end lasts an hour; a date without an end is one day.
  A page with an empty date is not a calendar entry.
- Creates are idempotent like task creates: the key goes into an
  `atrium_id` rich-text property when the database has one, otherwise into
  a marker paragraph ([Notion connector](notion.md#idempotent-creates)).
- Delete moves the page to Notion's trash.

## Google calendars

Google is reached through a **service account**: the hub signs its own
tokens with the account's key, and the account sees only the calendars the
user shared with its address. Setup is in the [deploy runbook](../deploy.md#google-calendar).

```yaml
google:
  - id: personal
    credentials_env: ATRIUM_GOOGLE_PERSONAL_KEY
    writable: true
    show:
      - { calendar: you@gmail.com, name: Personal, writable: true }
    projection:
      calendar: 0123456789abcdef@group.calendar.google.com
      kinds: [meeting, time_off]
```

- **Shown calendars** are listed by their real id (your address), not
  `primary`, which would be the service account's own calendar. With
  `writable: true` (and the account writable) entries can be created,
  changed and deleted there.
- **What Atrium won't edit:** events someone else organises (invitations),
  and anything in a calendar Google shares with the service account
  read-only (*See all event details*): the sync reads Google's
  `accessRole` and shows the calendar read-only, with a warning in the
  journal if the config says `writable: true`. They show with a lock.
- **Repeating events:** one occurrence is changed or deleted on its own
  (`repeats: true` on the entry); the rest of the series stays.
- **No invitations:** a service account cannot invite people on a personal
  account, so attendees are never sent to Google.
- Events created from Atrium keep the device's time zone; their id comes
  from the write's idempotency key, so a retry never makes a second event.

## The projection

```mermaid
sequenceDiagram
  participant L as Calendar loop (60 s, or right after a write)
  participant C as Meeting cache
  participant P as Planner
  participant O as Outbox
  participant G as Projection calendar
  L->>P: project
  P->>C: Notion entries in the window, of the configured kinds
  P->>C: projection rows (what was sent, with hashes)
  P->>O: calendar.upsert for new or changed bodies, calendar.delete for gone entries
  O->>G: PUT (or insert) by a deterministic id; DELETE
  O->>C: rows marked sent
  Note over L,G: every 6 h: list Atrium's events in G; re-send missing or edited ones, delete orphans, retry failures
```

- **Which entries:** `kinds` (default `meeting`; entries without a kind count
  as meetings), Notion `accounts` (default all), and a window of
  `past_days` (7) back to `future_days` (120) ahead.
- **Ids and hashes:** each projected event's id is derived from the Notion
  entry's ref, and its body carries a hash in a private extended property.
  Only changed hashes are queued, and a retried write can never duplicate.
- **Moving into the past** stops management; the event stays in Google.
- **Safety:** a pass that would delete more than half of the projected
  events (and more than ten) is refused and logged, and `calendar.status`
  shows why. Run `atrium-hub calendar project --allow-deletes` once the
  cause is understood.
- **Changing the target calendar** starts over: the old calendar's events
  are left where they are.

## Meeting notes

OpenWhispr's notes reach Notion through the Inbox
([ADR 0031](../adr/0031-meeting-notes.md)):

```mermaid
sequenceDiagram
  participant W as OpenWhispr (read-only)
  participant A as Atrium app (watcher)
  participant H as Hub
  participant N as Notion calendar page
  A->>W: finished notes, every minute
  A->>H: inbox.add (note), again after each edit
  H->>H: match the Notion entry the recording overlaps
  Note over H: the note waits in the Inbox
  H->>N: Push: summary under "AI Summary" (meeting.add_section), or a new entry (meeting.create)
  H-->>A: Process: hand-off to an agent, one item per action, then inbox.complete
```

- **The match:** among the Notion entries the caller may read, the one the
  recording (start plus length, 30 minutes when unknown) overlaps most;
  words shared with the note's title break ties. Google entries never
  match.
- **Push** (`inbox.push_note`) writes to the matched entry, to another
  (`meeting`), or creates one (`create`: a Notion calendar, the title,
  time, project and kind). On an existing page the summary goes right
  below an "AI Summary" heading if the page has one, else at the end under
  a new one. Like any calendar write it goes through the outbox, and a
  page that already holds the summary is left alone. It needs
  `inbox:review` and `meetings:write:<account>`.
- **Process** (`inbox.process_note`, or `inbox.handoff` on a note) records
  the agent's thread; the agent adds items under the note's source key,
  each with the passage of the summary it comes from (the source's
  `excerpt`), and completes the note with `inbox.complete`. Pushed and processed, the
  note is done.
- **Process again** works on any note no agent is processing, a done one
  too ([ADR 0036](../adr/0036-process-a-note-again.md)): a done note is
  ready again while the agent runs, and done again when it completes or
  returns it. The earlier items stay; `made` counts the latest run's. The
  app lists the notes done in the last 14 days in the Inbox's folded Done
  section.

## Access

| Scope | Allows |
|---|---|
| `meetings:read[:<account>]` | `meetings.list`, `meetings.get`, `calendar.status`, `meetings.changed` events |
| `meetings:write:<account>` | `meetings.create`, `meetings.update`, `meetings.delete` |

The account is a Notion or a Google account id; when both use the same id
(`personal`), one scope covers both. `writable: false` in the hub config
keeps an account read-only whatever a token says. Existing tokens get the
new scopes with `atrium-hub token grant <name> --scope meetings:read ...`.

## Commands

On the hub ([how to run them](../deploy.md#running-hub-commands-on-the-vps)):

| Command | What |
|---|---|
| `atrium-hub calendar sync` | sync every calendar once |
| `atrium-hub calendar status` | calendars, sync state, writability, the projection |
| `atrium-hub calendar list [--days 7]` | cached entries |
| `atrium-hub calendar project [--check] [--allow-deletes]` | plan and send the projection |
| `atrium-hub calendar flush` | send queued calendar writes |

Clients: `atrium meetings list|get|create|update|delete` and
`atrium calendars` ([Client and CLI](cli.md)), and the MCP tools
`list_meetings`, `list_calendars`, `create_meeting`, `update_meeting`,
`delete_meeting` ([Connecting clients](../clients.md#mcp-tools)).

## Data it owns

| Migrations | What |
|---|---|
| `meetings/0001_cache` | the meeting cache and each calendar's sync state |
| `meetings/0002_projection` | what was projected, with hashes, and the projection's last check |

## Related

- [Hub](hub.md): the loops, the outbox and the operation catalog
- [Notion connector](notion.md): discovery and mappings
- [Atrium app](edge.md#the-dashboard): the Calendar view
- [Notion structure](../notion-structure.md): what the work calendars look like
