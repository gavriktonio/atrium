# Calendars and meetings

Atrium reads every calendar the user cares about into one meeting cache,
writes entries back to where they live, and keeps a copy of the Notion
entries in a Google calendar ([ADR 0016](../adr/0016-calendars-and-google-projection.md)).
Project meetings live in Notion calendar databases, personal appointments
in Google Calendar. The apps show both: a Schedule on Today and a Calendar
view where entries can be created, changed and deleted.

People who never open the app get the same features from two Notion
databases ([ADR 0039](../adr/0039-shared-calendars.md)): **Recurring
events** (a row is a series; Atrium makes its occurrences in the
calendar) and **Calendar connections** (a row sends entries to someone's
Google calendar, two-way if they like, or as a subscribe link).

## At a glance

| | |
|---|---|
| Code | [`connectors/google`](../../connectors/google/) (`atrium-google`), [`connectors/notion/src/engine/events.rs`](../../connectors/notion/src/engine/events.rs), [`series.rs`](../../connectors/notion/src/series.rs), [`recurrence.rs`](../../connectors/notion/src/recurrence.rs) and [`connections.rs`](../../connectors/notion/src/connections.rs) in the Notion connector, [`apps/hub/src/calendar.rs`](../../apps/hub/src/calendar.rs) with [`writes`](../../apps/hub/src/calendar/writes.rs), [`series`](../../apps/hub/src/calendar/series.rs), [`connections`](../../apps/hub/src/calendar/connections.rs) and [`feeds`](../../apps/hub/src/calendar/feeds.rs), [`apps/hub/src/meetings.rs`](../../apps/hub/src/meetings.rs), [`apps/hub/src/service/meetings.rs`](../../apps/hub/src/service/meetings.rs) |
| Track | M5 (meetings) |
| Decisions | [0001](../adr/0001-systems-of-record.md) systems of record, [0016](../adr/0016-calendars-and-google-projection.md) calendars and the Google projection, [0031](../adr/0031-meeting-notes.md) meeting notes, [0042](../adr/0042-meeting-attendees-in-openwhispr.md) meeting attendees in OpenWhispr, [0036](../adr/0036-process-a-note-again.md) processing a note again, [0039](../adr/0039-shared-calendars.md) recurring series and calendar connections, [0041](../adr/0041-meeting-bodies.md) meeting page bodies |
| Operations | `meetings.list`, `meetings.get`, `meetings.body`, `meetings.create`, `meetings.update`, `meetings.delete`, `calendar.status` |
| Status | Reads, writes, projection, CLI, MCP, the app's Calendar and the OpenWhispr meeting notes done; series, connections (Google, two-way, subscribe links) built, to be set up on the VPS |

## How it fits together

```mermaid
flowchart LR
  subgraph sources["Where entries live"]
    nc["Notion calendar databases<br/>(TRL Calendar, ...)"]
    gs["Google calendars under `show`<br/>(e.g. your own)"]
  end
  subgraph control["Notion control databases"]
    rs["Recurring events"]
    cc["Calendar connections"]
  end
  subgraph hub["Hub"]
    sync["calendar.rs: sync<br/>Notion 60 s, Google 5 min"]
    cache[("meeting cache<br/>meetings.rs")]
    svc["service/meetings.rs<br/>scopes, validation"]
    series["series planner<br/>(series_occurrences)"]
    plan["connection planner<br/>(connection_items, hashes)"]
    outbox["outbox + audit log<br/>notion-calendar:&lt;acct&gt;, google:&lt;acct&gt;"]
    feeds["feed listener<br/>/ics/&lt;token&gt;.ics"]
  end
  target["Google calendars Atrium fills<br/>(the projection, people's own)"]
  subs["calendar apps that subscribe"]
  apps["Atrium app, CLI, MCP, agents"]
  nc --> sync
  gs --> sync
  sync --> cache
  rs --> series --> outbox
  cc --> plan
  apps -- "meetings.*" --> svc
  svc --> cache
  svc --> outbox
  outbox --> nc & gs
  cache --> plan --> outbox
  outbox --> target
  target -- "two-way edits" --> plan
  cache --> feeds --> subs
```

- **Reads never wait for a source.** The background loop syncs Notion
  calendars like task databases (by `last_edited_time`, a full pass every
  hour) and reads each shown Google calendar whole, from two weeks back to
  four months ahead, recurring events expanded.
- **Writes go where the entry lives.** A Notion entry is written to Notion,
  a Google entry to Google, both through the outbox and the audit log. The
  Notion writes use their own queue (`notion-calendar:<account>`), because
  `notion:<account>` is the task queue.
- **Connections send Notion entries out.** The config's projection copies
  them one way into a Google calendar Atrium owns; rows of a Calendar
  connections database do the same for other people's calendars, two-way
  when they ask for it, or as a subscribe link.
- **Series make entries.** A row of a Recurring events database becomes
  real pages in its calendar, some weeks ahead; from there they are
  entries like any other.

If a Notion read fails partway through, the hub keeps changes from the
pages it received and sends `meetings.changed` for them. It removes
entries missing from a full pass only once that pass succeeds. For Google,
the hub waits for every page before updating the cache. An entry saved
during the read survives even if Google's snapshot missed it.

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
| `attendees` | people | Notion users, resolved through the people directory (guests too: the registry reads their names from here) |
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

### Page bodies

A Notion entry is a page, and its body (agenda, notes, the meeting's
summary) is read and written like a task's
([ADR 0041](../adr/0041-meeting-bodies.md), [ADR 0017](../adr/0017-rich-tasks.md)):

- `meetings.body` reads it from Notion, as Notion-flavored Markdown with
  `editable` and a `version`. It is editable when every block is in the
  dialect and the entry is `writable`.
- `meetings.update` takes `append_body`, which adds to any body, and
  `body` with `body_version`, which replaces an editable one. Both go
  through the outbox as part of `meeting.update`.
- With `append_under` (a heading, e.g. `Agenda`) the text goes at the end
  of that section: after its last block, before the next heading of the
  same or a higher level, inside a toggle heading. The heading matches at
  any level, ignoring case and a trailing colon; without one, a `##`
  heading and the text go at the end. When the section already holds the
  text's first block, nothing is added.
- Google entries have no page body: reads and writes are refused (400).
  Occurrences of a recurring series each have their own page.

"Add to the next meeting" is `meetings list` for the next entry, then
`append_body: "- <point>"` under `Agenda`. Work meeting pages start empty
or nearly; the summary later goes under "AI Summary" (below), so the
agenda stays above it.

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

## Recurring series

Notion has no repeating entries, so a **Recurring events** database holds
the series and Atrium makes each occurrence a page in the series' calendar
([ADR 0039](../adr/0039-shared-calendars.md)). The occurrences are ordinary
entries: Notion's views show them, notes go on them, and connections send
them.

| Property | Type | What |
|---|---|---|
| (title) | title | the occurrences' title |
| `When` | date | the first occurrence: its start and end time (the length), or a date (range) for an all-day series |
| `Repeat` | select or text | `Daily`, `Weekdays`, `Weekly`, `Every 2 weeks`, `Monthly`, `Monthly on the weekday` (e.g. the 2nd Tuesday), `Yearly`; "every N weeks" works too |
| `Every` | number | optional: the interval, e.g. 3 for every 3 weeks |
| `On` | multi-select | optional: week days (`Mon`, `Tuesday`, ...) for a daily or weekly series |
| `Until` | date | optional: the last date |
| `Rule` | text | optional: an RFC 5545 `RRULE` (`FREQ=MONTHLY;BYDAY=-1FR`) that replaces the above |
| `Atrium` | text | written by Atrium: the series in words, or what is wrong |
| anything else | any | copied to each occurrence when the calendar has a property with the same name and type (`Type`, `Project`, people, a meeting link) |

- The config names the database and its calendar (`calendars.series`).
  Give the calendar a relation to the Recurring events database (e.g.
  `Series`): each occurrence then links to its series, and the apps show
  it as one (`series` on the entry).
- **8 weeks ahead** (`calendars.horizon_weeks`), extended every pass. Times
  are kept in the calendar's zone, so a 13:30 meeting stays at 13:30 across
  daylight saving.
- **Changing the series** changes every future occurrence, part by part
  (title, time, each copied property). A part someone changed on one
  occurrence keeps the change: if one week was moved to 14:00, a new title
  still reaches it, but a new time does not. Past occurrences never change.
- **Removing an occurrence** (trashing its page) is remembered: it is never
  made again.
- **Dates that leave the series** (another day, an earlier `Until`, the
  series row trashed) lose their future occurrences to Notion's trash,
  unless someone changed them by hand. If more than half of a database's
  series vanish at once, nothing is removed and the hub logs why.
- A row Atrium cannot use (no `When`, an unknown `Repeat`, a bad `Rule`)
  says why in `Atrium` and leaves its occurrences alone.
- Writes go through the outbox (`series.create`, `series.update`,
  `series.drop`, as `series`). A change compares with the page as it is
  when it is sent, so an edit made meanwhile is not overwritten.

## Calendar connections

A row of a **Calendar connections** database sends Notion entries to one
calendar: someone's Google calendar, or a subscribe link for any calendar
app ([ADR 0039](../adr/0039-shared-calendars.md)).

| Property | Type | What |
|---|---|---|
| (title) | title | the connection's name |
| `Person` | people | whom it is for (new events made in a two-way calendar get them as attendee) |
| `Provider` | select | `Google` or `Link` |
| `Calendar` | text | the Google calendar's id (its settings, *Integrate calendar*) |
| `Projects` | multi-select, relation or text | only entries of these projects |
| `People` | people | only entries any of them attends |
| `Kinds` | multi-select | `Meeting` (the default), `Time off`, `Deadline`, `Other` |
| `Access` | select | `Read only` (the default) or `Read and write` (Google only) |
| `Link` | URL | written by Atrium: the subscribe link |
| `Atrium` | text | written by Atrium: what the connection does, or what is wrong (a calendar not shared for changes, or an event Google refused, with its title and Google's reason) |

- **Filters**: an entry goes when it matches every filter that is set,
  and any value within one. The window is 7 days back to 120 ahead; an
  entry already sent that moves further ahead stays as it is until it
  comes back into the window.
- **Its own workspace only**: a connection sends the calendars the config
  lists for its database (`calendars.connections[].calendars`, default
  every calendar of that account), never personal calendars.
- **Google**: make a calendar for it (e.g. "TRL"), share it with the hub's
  service account with *Make changes to events*, and put its id in
  `Calendar`. Atrium plans it like the projection (hashes, deterministic
  ids, the 6-hourly check, the mass-delete guard) and marks its events
  with the row (`atrium_connection`), so two connections never touch each
  other's events. Until the calendar is shared, `Atrium` says so, with the
  address to share it with.
- **Link**: Atrium fills in `Link` (`https://…/ics/<token>.ics`). Any
  calendar app can subscribe to it; it refreshes every 15 minutes or so
  and is read-only. Clearing `Link` gets a new link (the old one stops
  working), and deleting the row revokes it.
- **The feed listener** is the hub's only public port: HTTPS on 443 with
  a Let's Encrypt certificate the hub renews itself (or one from files),
  serving nothing but `GET /ics/<token>.ics`. Tokens are 192 random bits,
  made when the link is written and kept only as hashes. Before TLS,
  connections are limited in number (256), handshake time (10 s) and
  life (60 s); then requests per address (`rate_per_minute`, default 30,
  an IPv6 /64 counting as one), at once, and in time. Anything unknown is
  a plain 404.
- **Removing a row** deletes the events Atrium put in its Google calendar.
  If most rows vanish at once, nothing is deleted until
  `atrium-hub calendar project --allow-deletes`.

### Two-way

```mermaid
sequenceDiagram
  participant P as Their Google calendar
  participant H as Hub (every 5 min)
  participant N as Notion entry
  participant O as Other connections
  H->>P: events changed since the last look
  alt an edit to Atrium's event
    H->>N: title, time, place (outbox, as connection:<row>)
    N-->>O: the next plan sends the change everywhere
  else Atrium's event deleted
    H->>H: excluded: never sent to this calendar again
  else a new event
    H->>N: a new entry in the home calendar (their project, them as attendee)
    H->>P: Atrium's copy written over the same event
  end
```

- Only with `Access: Read and write`, and only for entries the connection
  sends in a writable account; otherwise the edit is overwritten, as in
  one-way.
- **Edits** are compared field by field with what Atrium last sent. When
  Notion and the calendar both changed a field, the later edit wins.
- **Deleting** an event removes it from that calendar only. Notion and
  everyone else keep it.
- **New events** become entries in the connection's home calendar (the
  first calendar the config lists), with the row's project when it names
  exactly one, the person as attendee and the kind Meeting. Repeating
  events made there are not taken (make a series instead), and neither
  are events from before the connection started. The event itself stays
  and Atrium patches it from then on, so its guests and call link are
  kept; it gets no link back to Notion in Google's `source` field, which
  only the person who made the event may set.

## The projection

The config's projection is the connection named `config`: one way, set up
in `hub.yaml` rather than in Notion.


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

- **Attendees go to OpenWhispr** before the note is finished: the app
  gives a note being recorded the attendees of the Notion meeting it
  overlaps, by name, so OpenWhispr can tell the speakers apart and name
  them ([Atrium app](edge.md#meeting-attendees-into-openwhispr),
  [ADR 0042](../adr/0042-meeting-attendees-in-openwhispr.md)).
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
  one per next step whoever it is assigned to (tasks assigned to the
  person the note names), each with the passage of the summary it comes
  from (the source's `excerpt`), and completes the note with `inbox.complete`. Pushed and processed, the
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
| `meetings:read[:<account>]` | `meetings.list`, `meetings.get`, `meetings.body`, `calendar.status`, `meetings.changed` events |
| `meetings:write:<account>` | `meetings.create`, `meetings.update` (with page bodies), `meetings.delete` |

Series and connections are not API callers: whoever can edit the two Notion
databases controls them, within the limits above (their own workspace,
calendars shared with the service account, writable accounts). Every write
they cause is audited with the row as actor (`series`, `connection:<row>`).
`calendar.status` lists the connections and series of the accounts a token
may read.

The account is a Notion or a Google account id; when both use the same id
(`personal`), one scope covers both. `writable: false` in the hub config
keeps an account read-only whatever a token says. Existing tokens get the
new scopes with `atrium-hub token grant <name> --scope meetings:read ...`.

## Commands

On the hub ([how to run them](../deploy.md#running-hub-commands-on-the-vps)):

| Command | What |
|---|---|
| `atrium-hub calendar sync` | sync every calendar once, then plan the series and read the connections |
| `atrium-hub calendar status` | calendars, sync state, writability, the projection, connections and series |
| `atrium-hub calendar list [--days 7]` | cached entries |
| `atrium-hub calendar project [--check] [--allow-deletes]` | plan and send every connection |
| `atrium-hub calendar flush` | send queued calendar writes |

Clients: `atrium meetings list|get|body|create|update|delete` and
`atrium calendars` ([Client and CLI](cli.md)), and the MCP tools
`list_meetings`, `get_meeting_body`, `list_calendars`, `create_meeting`, `update_meeting`,
`delete_meeting` ([Connecting clients](../clients.md#mcp-tools)).

## Data it owns

| Migrations | What |
|---|---|
| `meetings/0001_cache` | the meeting cache and each calendar's sync state |
| `meetings/0002_projection` | what was projected, with hashes, and the projection's last check (unused since 0003) |
| `meetings/0003_connections` | what each connection sent (`connection_items`, with the fields last sent and `excluded` entries), each connection's state, and feed tokens; the projection's rows move to `config` |
| `meetings/0004_series` | the occurrences each series made, with the parts Atrium last wrote |

## Related

- [Hub](hub.md): the loops, the outbox and the operation catalog
- [Notion connector](notion.md): discovery and mappings
- [Atrium app](edge.md#the-dashboard): the Calendar view
- [Notion structure](../notion-structure.md): what the work calendars look like
