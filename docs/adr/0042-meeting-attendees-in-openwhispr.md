# 0042: Meeting attendees in OpenWhispr

Status: Accepted (2026-11-24). Amends [0031](0031-meeting-notes.md).

## Context
OpenWhispr names a meeting's speakers better when its note lists the
participants: it expects that many voices when it separates them, names
the other person in a one-to-one by itself, and offers the participants'
names first when a speaker is labelled. It fills the list only from a
Google calendar invite it can see. Work meetings live in Notion (TRL
Calendar) with their attendees as a people property, and their copies in
Google have no attendees (a service account cannot add any), so OpenWhispr's
work notes had no participants (the task "Pass Notion meeting attendees to
OpenWhispr by name", 2026-11-24).

The first idea was a table of people and their email addresses, so calendar
emails resolve to people. Anton chose names instead: no email addresses are
collected or sent. Notion meetings already list their attendees as people,
and OpenWhispr takes a participant with only a name.

Two more facts shaped the decision:
- OpenWhispr runs a local API while it is open (its CLI bridge: a port on
  127.0.0.1 and a bearer token in `~/.openwhispr/cli-bridge.json`), and
  `PATCH /v1/notes/{id}` takes `participants`.
- Some meeting attendees showed as `notion-user:<id>`: guests from other
  organisations, whom Notion's user list leaves out and who are assigned to
  no task, so the hub's people list did not have them.

## Decision
- **The Atrium app on the Mac fills in participants.** Every minute, with
  the OpenWhispr watcher, it reads OpenWhispr's meeting notes from the last
  24 hours (read-only, as before). A note with nobody but the user among
  its participants is matched to the Notion meeting it overlaps, as a
  finished note is (`match_meeting`), and gets that meeting's attendees
  through OpenWhispr's local API. Nothing is written to OpenWhispr's
  database file.
- **Names only**, as `{"displayName": …, "self": false}`: the attendees
  but the user, those the hub knows, by first name (the word before a
  space or `_`), the full name when two attendees share a first name, since
  OpenWhispr's voice profiles go by first names.
- **Once per note, never over OpenWhispr's own list.** A note whose
  participants came from an invite is left alone, and a note filled once
  is remembered (`openwhispr-attendees.json` in the app's data folder), so
  a participant the user removes stays removed. A note that matches no
  meeting, or a meeting without attendees, is tried again on later passes
  while it is recent. Without OpenWhispr running (no bridge file) the app
  does nothing.
- **The setting** is `meeting_notes.attendees` in `edge.yaml`, on by
  default, with a switch in Settings next to the watcher's.
- **The hub's people list stays the who's who.** It is built from Notion as
  before (the registry snapshot in the hub's SQLite); the registry now also
  scans the attendees of every Notion calendar for guests' names, cached
  like task assignees. Guests found only there get an id and a name, so
  every attendee has one, but are not offered as assignees.
- **`people.list`** (`GET /v1/people`, `tasks:read`) lists everyone in the
  accounts the caller may read, with their person id, name and accounts,
  and `me`. It is `atrium people [text]`, the MCP tool `list_people`, and
  `people()` in `atrium-client`; the Discord bot may call it.

## Consequences
- Work notes recorded in a Notion meeting get its attendees within a
  minute, and OpenWhispr's speaker labels pick from them. Notes from the
  24 hours before the app updates are filled on its first pass.
- OpenWhispr's API takes the write as its own UI would, but the live
  speaker cap of a recording already running is not raised (OpenWhispr does
  that only for edits made in its window); its separation after the call
  reads the list.
- The app depends on OpenWhispr's local API, which is unversioned beyond
  `/v1`: a refused write is logged once, as the watcher's errors are.
- No email addresses are stored. Calendar invites from Google still show
  attendees as `email:<address>` when no person matches; mapping those is
  left until it is needed, as is a Notion People database for aliases.
- `crates/core` grows additively: `PeopleResponse` and `PersonInfo`.
